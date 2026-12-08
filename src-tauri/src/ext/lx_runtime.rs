//! 原生脚本执行器：界面关闭后复用相同的 LX 协议和 HTTP 实现。
use rquickjs::{function::Func, Context, Function, Runtime};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn script_error(_error: rquickjs::Error) -> String {
    "音源脚本执行失败或超过资源限制".into()
}

struct ScriptRuntime {
    context: Context,
    runtime: Runtime,
    deadline: std::sync::Arc<std::sync::Mutex<Instant>>,
}

impl ScriptRuntime {
    fn idle_tick(&self) -> Result<(), String> {
        *self.deadline.lock().map_err(|_| "脚本计时器异常")? =
            Instant::now() + Duration::from_secs(25);
        self.context
            .with(|ctx| ctx.eval::<(), _>("__tick()"))
            .map_err(script_error)?;
        while self
            .runtime
            .execute_pending_job()
            .map_err(|_| "脚本异步任务失败")?
        {
            if Instant::now() >= *self.deadline.lock().map_err(|_| "脚本计时器异常")? {
                return Err("脚本执行超时".into());
            }
        }
        Ok(())
    }
    fn new(script: &str) -> Result<Self, String> {
        let runtime = Runtime::new().map_err(script_error)?;
        runtime.set_memory_limit(48 * 1024 * 1024);
        runtime.set_max_stack_size(512 * 1024);
        let deadline = std::sync::Arc::new(std::sync::Mutex::new(
            Instant::now() + Duration::from_secs(25),
        ));
        let interrupt_deadline = deadline.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            interrupt_deadline
                .lock()
                .map_or(true, |limit| Instant::now() >= *limit)
        })));
        let context = Context::full(&runtime).map_err(script_error)?;
        let http_deadline = deadline.clone();
        context.with(|ctx| -> Result<(), String> {
            ctx.globals().set("__crypto", Func::from(|operation: String, args: String| {
                match super::lx_crypto::execute(&operation, &args) {
                    Ok(value) => format!("{{\"value\":{value}}}"),
                    Err(error) => json!({"error":error}).to_string(),
                }
            })).map_err(script_error)?;
            ctx.globals().set("__http", Func::from(move |url: String, options: String| {
                let remaining = http_deadline.lock().map(|limit| limit.saturating_duration_since(Instant::now()).as_millis() as u64).unwrap_or(0);
                if remaining < 500 { return json!({"error":"音源脚本解析超时"}).to_string(); }
                let mut options: Value = serde_json::from_str(&options).unwrap_or_else(|_| json!({}));
                if !options.is_object() { options = json!({}); }
                let timeout = options.get("timeout").and_then(Value::as_u64).unwrap_or(30_000).min(remaining);
                options["timeout"] = json!(timeout);
                match super::http_proxy::perform(&url, &options) {
                    Ok(response) => json!({"response":response}).to_string(),
                    Err(error) => json!({"error":error}).to_string(),
                }
            })).map_err(script_error)?;
            ctx.eval::<(), _>(include_str!("../../assets/lx_runtime.js")).map_err(script_error)?;
            ctx.globals().set("__scriptText", script).map_err(script_error)?;
            ctx.eval::<(), _>(r"lx.currentScriptInfo = {rawScript: __scriptText}; for (const key of ['name','description','version','author','homepage']) { const match = (__scriptText.match(/^\/\*+[\s\S]*?\*\//)?.[0] || '').match(new RegExp('@' + key + '\\s+(.+?)(?:\\r?\\n|\\*\\/)')); if (match) lx.currentScriptInfo[key] = match[1].replace(/\*\/$/, '').trim(); } delete globalThis.__scriptText;").map_err(script_error)?;
            // 独立词法作用域允许脚本声明 lx 等局部变量。
            ctx.eval::<(), _>(format!("{{\n{script}\n}}" )).map_err(script_error)
        })?;
        let instance = Self {
            context,
            runtime,
            deadline,
        };
        instance.wait_for("__sources !== null")?;
        Ok(instance)
    }

    fn wait_for(&self, expression: &str) -> Result<(), String> {
        loop {
            while self
                .runtime
                .execute_pending_job()
                .map_err(|_| "音源脚本异步任务失败")?
            {
                if Instant::now() >= *self.deadline.lock().map_err(|_| "脚本计时器异常")? {
                    return Err("音源脚本执行超时".into());
                }
            }
            if self
                .context
                .with(|ctx| ctx.eval::<bool, _>(expression))
                .map_err(script_error)?
            {
                return Ok(());
            }
            if Instant::now() >= *self.deadline.lock().map_err(|_| "脚本计时器异常")? {
                return Err("音源脚本执行超时".into());
            }
            self.context
                .with(|ctx| ctx.eval::<(), _>("__tick()"))
                .map_err(script_error)?;
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn call(&self, payload: Option<Value>) -> Result<Value, String> {
        *self.deadline.lock().map_err(|_| "脚本计时器异常")? =
            Instant::now() + Duration::from_secs(25);
        if let Some(payload) = payload {
            self.context.with(|ctx| -> Result<(), String> {
                let parse: Function = ctx.eval("JSON.parse").map_err(script_error)?;
                let value: rquickjs::Value = parse.call((payload.to_string(),)).map_err(script_error)?;
                ctx.globals().set("__payload", value).map_err(script_error)?;
                ctx.eval::<(), _>("__tick(); globalThis.__done = false; globalThis.__failed = false; Promise.resolve().then(() => __handler(__payload)).then(value => { globalThis.__result = JSON.stringify(value ?? null); __done = true; }, () => { __failed = true; __done = true; });").map_err(script_error)
            })?;
            self.wait_for("__done")?;
            if self
                .context
                .with(|ctx| ctx.eval::<bool, _>("__failed"))
                .map_err(script_error)?
            {
                return Err("音源脚本解析失败".into());
            }
        } else {
            self.context
                .with(|ctx| ctx.eval::<(), _>("globalThis.__result = JSON.stringify(__sources)"))
                .map_err(script_error)?;
        }
        let text = self
            .context
            .with(|ctx| ctx.eval::<String, _>("__result"))
            .map_err(script_error)?;
        self.runtime.run_gc();
        serde_json::from_str(&text).map_err(|_| "脚本返回结果无效".into())
    }
}

struct Request {
    script: String,
    payload: Option<Value>,
    reply: std::sync::mpsc::SyncSender<Result<Value, String>>,
}

/// QuickJS 始终留在同一工作线程；前台初始化和后台解析共用脚本上下文。
/// 仅保留最近使用的脚本，切换脚本或执行失败时释放上下文。
pub fn execute(script: &str, payload: Option<Value>) -> Result<Value, String> {
    static WORKER: std::sync::OnceLock<std::sync::mpsc::SyncSender<Request>> =
        std::sync::OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Request>(16);
        std::thread::Builder::new()
            .name("auralis-lx".into())
            .spawn(move || {
                let mut active: Option<(String, ScriptRuntime)> = None;
                loop {
                    let request = match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(request) => request,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            if let Some((_, runtime)) = &active {
                                if runtime.idle_tick().is_err() {
                                    active = None;
                                }
                            }
                            continue;
                        }
                    };
                    let result = (|| {
                        if active
                            .as_ref()
                            .map_or(true, |(script, _)| script != &request.script)
                        {
                            active = None;
                            active = Some((
                                request.script.clone(),
                                ScriptRuntime::new(&request.script)?,
                            ));
                        }
                        active
                            .as_ref()
                            .ok_or("音源脚本未初始化")?
                            .1
                            .call(request.payload)
                    })();
                    if result.is_err() {
                        active = None;
                    }
                    let _ = request.reply.send(result);
                }
            })
            .expect("音源线程启动失败");
        tx
    });
    let (reply, receiver) = std::sync::mpsc::sync_channel(1);
    worker
        .try_send(Request {
            script: script.into(),
            payload,
            reply,
        })
        .map_err(|_| "音源执行请求过多")?;
    receiver.recv().map_err(|_| "音源执行线程已退出")?
}

#[tauri::command]
pub async fn lx_execute(script: String, payload: Option<Value>) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || execute(&script, payload))
        .await
        .map_err(|e| e.to_string())?
}

pub fn resolve(settings: &Value, song: &Value, quality: &str) -> Option<String> {
    let id = settings.get("activeLxMusicApiId")?;
    let script = settings
        .get("lxMusicScripts")?
        .as_array()?
        .iter()
        .find(|script| script.get("id") == Some(id))?
        .get("script")?
        .as_str()?;
    let sources = execute(script, None).ok()?;
    let sources = sources.get("sources")?.as_object()?;
    let source = ["wy", "kw", "mg", "kg", "tx"].into_iter().find(|source| {
        sources.get(*source).is_some_and(|config| {
            config
                .get("actions")
                .and_then(Value::as_array)
                .is_some_and(|actions| actions.iter().any(|action| action == "musicUrl"))
        })
    })?;
    let preferred = match quality {
        "standard" => "128k",
        "lossless" | "jyeffect" | "sky" | "dolby" => "flac",
        "hires" | "jymaster" => "flac24bit",
        _ => "320k",
    };
    let qualities = sources[source].get("qualitys")?.as_array()?;
    let quality = if qualities.iter().any(|q| q == preferred) {
        preferred
    } else {
        ["flac24bit", "flac", "320k", "128k"]
            .into_iter()
            .find(|q| qualities.iter().any(|v| v == q))
            .unwrap_or(preferred)
    };
    let artists = song
        .get("ar")
        .or_else(|| song.get("artists"))
        .and_then(Value::as_array)
        .map(|artists| {
            artists
                .iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("、")
        })
        .unwrap_or_default();
    let album = song
        .get("al")
        .or_else(|| song.get("album"))
        .cloned()
        .unwrap_or(Value::Null);
    let duration = song
        .get("dt")
        .or_else(|| song.get("duration"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        / 1000;
    let value = execute(script, Some(json!({"source": source, "action": "musicUrl", "info": {"type": quality, "musicInfo": {"songmid": song.get("id"), "name": song.get("name"), "singer": artists, "album": album.get("name"), "albumId": album.get("id"), "source": "wy", "interval": format!("{:02}:{:02}", duration / 60, duration % 60), "img": song.get("picUrl").or_else(|| album.get("picUrl"))}}}))).ok()?;
    value
        .as_str()
        .or_else(|| value.get("url").and_then(Value::as_str))
        .or_else(|| value.get("data").and_then(Value::as_str))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_timers_continue_between_requests() {
        let runtime = ScriptRuntime::new("let ready = false; setTimeout(() => ready = true, 2); lx.send('inited', {sources:{}}); lx.on('request', () => ready);").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        runtime.idle_tick().unwrap();
        assert_eq!(runtime.call(Some(json!({}))).unwrap(), true);
    }

    #[test]
    fn preserves_script_state_between_native_calls_and_reports_crypto_errors() {
        let script = "/* @name Native test */ const lx = globalThis.lx; let count = 0; lx.send('inited', {sources:{wy:{actions:['musicUrl'],qualitys:['320k']}}}); lx.on('request', () => { let caught = false; try { lx.utils.crypto.aesEncrypt('x', 'cbc', 'bad', 'bad'); } catch { caught = true; } return {count: ++count, caught, name:lx.currentScriptInfo.name}; });";
        let runtime = ScriptRuntime::new(script).unwrap();
        assert_eq!(
            runtime.call(Some(json!({}))).unwrap(),
            json!({"count":1, "caught":true,"name":"Native test"})
        );
        assert_eq!(runtime.call(Some(json!({}))).unwrap()["count"], 2);
    }

    #[test]
    fn runs_lx_protocol_without_browser_or_native_ipc() {
        let script = "lx.send('inited', {sources:{wy:{actions:['musicUrl'],qualitys:['320k']}}}); lx.on('request', async request => { if (typeof window !== 'undefined' || typeof __TAURI_INTERNALS__ !== 'undefined') throw Error(); await new Promise(resolve => setTimeout(resolve, 2)); return 'https://audio.test/' + request.info.musicInfo.songmid + '/' + lx.utils.crypto.md5('abc'); });";
        assert!(execute(script, None).unwrap()["sources"]["wy"].is_object());
        let value = execute(script, Some(json!({"info":{"musicInfo":{"songmid":42}}}))).unwrap();
        assert_eq!(
            value,
            "https://audio.test/42/900150983cd24fb0d6963f7d28e17f72"
        );
    }
}
