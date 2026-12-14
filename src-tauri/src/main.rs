#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod access;
mod api_server;
mod audio;
mod bootstrap;
mod desktop;
mod ext;
mod ipc_util;
mod media;
mod session;
mod source;
mod webview_ext;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use audio::AudioEngine;
use serde_json::{json, Value};
use tauri::{Manager, State};

/// 主窗口 label，重创/查找都靠它。
pub(crate) const MAIN_LABEL: &str = "main";

/// 进程级状态：配置的内存镜像 + 落盘路径 + 桌面外壳用到的运行时状态。
///
/// 页面通过 settings_update 提交设置差量，其余原生状态由对应模块更新。
pub(crate) struct AppState {
    pub config: Mutex<Value>,
    pub config_path: PathBuf,
    /// 未实现通道只提示一次，避免刷屏。
    pub seen_unknown: Mutex<HashSet<String>>,
    /// 当前曲目供桌面歌词、托盘及渲染层接管使用。
    pub now_playing: Mutex<Option<Value>>,
    /// 托盘使用的播放状态。
    pub playing: Mutex<bool>,
    /// 是否正在退出：退出时不再拦截窗口关闭。
    pub quitting: AtomicBool,
    /// 是否处于迷你播放条模式。
    pub mini_mode: AtomicBool,
    /// 进入迷你模式前的窗口状态。
    pub pre_mini: Mutex<Option<desktop::window::WindowState>>,
    /// 窗口状态落盘节流。
    pub last_window_save: Mutex<Instant>,
    pub app_data_dir: String,
}

impl AppState {
    pub fn try_mutate_config(&self, mutate: impl FnOnce(&mut Value)) -> Result<Value, String> {
        let mut config = self.config.lock().map_err(|_| "配置锁异常")?;
        let mut next = config.clone();
        mutate(&mut next);
        bootstrap::write_atomic(&self.config_path, &next)?;
        *config = next;
        Ok(config.clone())
    }
    pub fn config_copy(&self) -> Value {
        self.config.lock().map(|c| c.clone()).unwrap_or(Value::Null)
    }

    /// 改内存里的配置并立刻写盘。
    pub fn mutate_config(&self, mutate: impl FnOnce(&mut Value)) {
        if let Err(error) = self.try_mutate_config(mutate) {
            eprintln!("[config] 保存失败: {error}");
        }
    }

    pub fn set_quitting(&self) {
        self.quitting.store(true, Ordering::SeqCst);
    }
}

enum ConfigJob {
    Save(tauri::AppHandle, &'static str, Value),
    Flush(mpsc::Sender<()>),
}

static CONFIG_JOBS: OnceLock<mpsc::Sender<ConfigJob>> = OnceLock::new();

/// 窗口事件只提交配置字段，写盘在同一工作队列中按顺序执行。
pub(crate) fn save_native_config(app: &tauri::AppHandle, key: &'static str, value: Value) {
    let sender = CONFIG_JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("auralis-config".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        ConfigJob::Save(app, key, value) => app
                            .state::<AppState>()
                            .mutate_config(|config| config[key] = value),
                        ConfigJob::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .expect("配置线程启动失败");
        tx
    });
    let job = ConfigJob::Save(app.clone(), key, value);
    if sender.send(job).is_err() {
        eprintln!("[config] 配置线程已退出");
    }
}

fn flush_native_config() {
    let Some(sender) = CONFIG_JOBS.get() else {
        return;
    };
    let (done, saved) = mpsc::channel();
    if sender.send(ConfigJob::Flush(done)).is_err()
        || saved.recv_timeout(Duration::from_secs(2)).is_err()
    {
        eprintln!("[config] 退出前未能确认配置队列已处理完毕");
    }
}

fn value_at<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .filter(|s| !s.is_empty())
        .try_fold(root, |cur, key| cur.get(key))
}

fn patch_settings(config: &mut Value, patch: Value) {
    if let Some(fields) = patch.as_object() {
        if !config["set"].is_object() {
            config["set"] = json!({});
        }
        for (key, value) in fields {
            config["set"][key] = value.clone();
        }
    }
}

fn update_settings(
    app: &tauri::AppHandle,
    state: &AppState,
    value: Value,
) -> Result<Value, String> {
    media::permissions::validate_settings(app, &value)?;
    let config = state.try_mutate_config(|config| patch_settings(config, value))?;
    let settings = config.get("set").cloned().unwrap_or_else(|| json!({}));
    ipc_util::emit_all(app, "settings:changed", settings.clone());
    Ok(settings)
}

#[tauri::command]
async fn settings_update(app: tauri::AppHandle, patch: Value) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        update_settings(&app, &app.state::<AppState>(), patch)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn renderer_snapshot(app: &tauri::AppHandle, state: &AppState) -> Value {
    json!({
        "audio": app.state::<std::sync::Arc<AudioEngine>>().status(),
        "nowPlaying": state.now_playing.lock().ok().and_then(|song| song.clone()),
        "queue": desktop::queue::snapshot(app),
        "sleepTimer": desktop::sleep_timer::snapshot(),
        "set": state.config_copy().get("set").cloned().unwrap_or_else(|| json!({})),
    })
}

/// 排障开关：AURALIS_DEBUG_IPC=1 时开放 debug-* 通道。
fn debug_ipc_enabled() -> bool {
    cfg!(debug_assertions)
        && std::env::var("AURALIS_DEBUG_IPC")
            .map(|v| v == "1")
            .unwrap_or(false)
}

/* ------------------------------------------------------------------ */
/* 外链：shim 的 window.open 与主窗口导航拦截共用                        */
/* ------------------------------------------------------------------ */

/// 外链校验：只放行 http/https，且必须带主机名。
///
/// 为什么卡这么死：`file:`、`javascript:`、`ms-settings:` 这类协议交给系统后
/// 会落到「默认处理器/命令执行入口」，等于把任意本地程序启动权暴露给页面。
/// 长度也设上限，避免把超长内容塞进命令行参数。
pub(crate) fn validate_external_url(raw: &str) -> Result<tauri::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("外链地址为空".to_string());
    }
    if trimmed.len() > 2048 {
        return Err("外链地址过长".to_string());
    }
    let url = tauri::Url::parse(trimmed).map_err(|err| format!("外链地址无法解析: {err}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("不支持的协议: {other}")),
    }
    if url.host_str().map(str::is_empty).unwrap_or(true) {
        return Err("外链缺少主机名".to_string());
    }
    Ok(url)
}

/// 用系统默认浏览器打开链接。
///
/// Windows 上沿用 `ext/update.rs` 打开下载页的做法（rundll32 的
/// FileProtocolHandler），不额外给 Cargo.toml 加 shell 插件；参数是独立 argv，
/// 不经过 shell，URL 里的 `&` 不会被当成命令分隔符。
pub(crate) fn open_external_url(raw: &str) -> Result<(), String> {
    let url = validate_external_url(raw)?;
    let target = url.as_str().to_string();

    // 参数分开传，避免把 URL 拼进一个字符串后被 shell 或引号规则误解。
    #[cfg(windows)]
    let spawned = std::process::Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(&target)
        .spawn();
    #[cfg(not(windows))]
    let spawned = std::process::Command::new("xdg-open").arg(&target).spawn();

    spawned
        .map(|_| ())
        .map_err(|err| format!("启动系统浏览器失败: {err}"))
}

/* ------------------------------------------------------------------ */
/* 搜索建议：代理本地 NCM API 的 /search/suggest                        */
/* ------------------------------------------------------------------ */

/// 代理本地 NCM API 的 `/search/suggest`。
///
/// 形状对齐：上游 Electron preload 的 `getSearchSuggestions` 返回酷狗形状
/// `{ data: [{ keyword }] }`，渲染层（`src/renderer/api/search.ts`）读的是
/// `responseData.data` 数组里的 `keyword` 字段；网易云原生响应是
/// `{ result: { allMatch: [{ keyword }] } }`，所以这里重新包一层 `data`。
/// 网络失败返回 Err，让渲染层 `try { await ... } catch` 的兜底真正生效。
fn search_suggestions(app: &tauri::AppHandle, keywords: &str) -> Result<Value, String> {
    let keyword = keywords.trim();
    if keyword.is_empty() {
        return Ok(json!({ "data": [] }));
    }

    let body = api_server::request_blocking(
        app,
        "/search/suggest",
        json!({"keywords": keyword, "type": "web"}),
    )?;

    Ok(json!({ "data": extract_suggestions(&body) }))
}

/// 从 `/search/suggest` 响应里取出关键词列表。
///
/// 正常是 `result.allMatch[].keyword`；少数版本/类型只给
/// `result.songs|artists|albums[].name`，两种都兼容。最终统一成
/// `[{ keyword }]`、去重并截前 10 个，与渲染层的读取方式一致。
fn extract_suggestions(body: &Value) -> Vec<Value> {
    let result = body.get("result").unwrap_or(&Value::Null);
    let mut keywords: Vec<String> = Vec::new();

    if let Some(items) = result.get("allMatch").and_then(Value::as_array) {
        for item in items {
            if let Some(keyword) = item.get("keyword").and_then(Value::as_str) {
                push_unique(&mut keywords, keyword);
            }
        }
    }
    if keywords.is_empty() {
        for key in ["songs", "artists", "albums"] {
            if let Some(items) = result.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        push_unique(&mut keywords, name);
                    }
                }
            }
        }
    }

    keywords
        .into_iter()
        .take(10)
        .map(|keyword| json!({ "keyword": keyword }))
        .collect()
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    let value = value.trim();
    if value.is_empty() || list.iter().any(|item| item == value) {
        return;
    }
    list.push(value.to_string());
}

/// 把设置里的 WebView2 开关翻译成浏览器进程参数。
///
/// 必须在创建任何窗口之前调用：WebView2 只认进程启动时的环境变量，运行时改不了，
/// 所以界面上的「禁用 GPU 加速」是「写配置 + 重启生效」的语义。
fn apply_webview_flags(config: &Value) {
    let gpu_enabled = config
        .pointer("/set/enableGpuAcceleration")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if gpu_enabled {
        return;
    }
    let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
    if existing.contains("--disable-gpu") {
        return;
    }
    // 保留外部已传的参数（排障时可能带着 --remote-debugging-port）。
    let merged = if existing.trim().is_empty() {
        "--disable-gpu".to_string()
    } else {
        format!("{existing} --disable-gpu")
    };
    std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", merged);
    println!("[webview] 已按配置禁用 GPU 加速");
}

/// `ipc_send` 兜底通道的作业队列。
///
/// 为什么不在原地处理：这些通道里有建窗口（登录窗）、原生文件夹对话框、删文件等操作。
/// Tauri 的 `run_on_main_thread` 在界面线程上调用时会**直接嵌套执行**，嵌套里再建窗口
/// 会把 WebView2 的消息泵卡死（实测整个界面挂住、invoke 永不返回）。所以统一丢给一条
/// 专用线程按到达顺序处理，既不占界面线程，也保住同类通道之间的先后关系。
type SendJob = (tauri::AppHandle, String, Value);

static SEND_JOBS: OnceLock<mpsc::Sender<SendJob>> = OnceLock::new();

fn send_jobs() -> &'static mpsc::Sender<SendJob> {
    SEND_JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SendJob>();
        std::thread::Builder::new()
            .name("auralis-ipc-send".into())
            .spawn(move || {
                while let Ok((app, channel, args)) = rx.recv() {
                    let state = app.state::<AppState>();
                    let handled = desktop::handle_send(&app, &channel, &args)
                        || desktop::lyric::handle_send(&app, &channel, &args)
                        || media::handle_send(&app, state.inner(), &channel, &args)
                        || ext::handle_send(&app, state.inner(), &channel, &args)
                        || source::handle_send(&app, state.inner(), &channel, &args);
                    if !handled {
                        log_unknown(&state, "send", &channel);
                    }
                }
            })
            .expect("ipc_send 工作线程启动失败");
        tx
    })
}

fn log_unknown(state: &AppState, kind: &str, channel: &str) {
    let mut seen = match state.seen_unknown.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let key = format!("{kind}:{channel}");
    if seen.insert(key) {
        println!("[ipc] 未实现（仅提示一次） {kind} {channel}");
    }
}

/// 枚举系统字体（注册表里的显示名，够字体选择器用）。
fn system_fonts() -> Vec<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;

    let paths = [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
        ),
    ];

    let mut names = std::collections::BTreeSet::new();
    for (root, path) in paths {
        if let Ok(key) = RegKey::predef(root).open_subkey_with_flags(path, KEY_READ) {
            for name in key.enum_keys().flatten() {
                let cleaned = clean_font_name(&name);
                if !cleaned.is_empty() {
                    names.insert(cleaned);
                }
            }
        }
    }
    names.into_iter().collect()
}

/// 去掉注册表字体名里的样式后缀与竖排标记。
fn clean_font_name(raw: &str) -> String {
    let name = raw.trim_start_matches('@');
    let base = name.split(" (").next().unwrap_or(name);
    base.trim().to_string()
}

/// 取本机对外 IPv4（远程控制页要展示给手机访问）。
fn local_ip_addresses() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("223.5.5.5:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                if let std::net::IpAddr::V4(v4) = addr.ip() {
                    if !v4.is_loopback() {
                        out.push(v4.to_string());
                    }
                }
            }
        }
    }
    out
}

fn disk_cache_config(config: &Value) -> Value {
    json!({
        "enabled": config.pointer("/set/enableDiskCache").cloned().unwrap_or(json!(true)),
        "directory": config.pointer("/set/diskCacheDir").cloned().unwrap_or(json!("")),
        "maxSizeMB": config.pointer("/set/diskCacheMaxSizeMB").cloned().unwrap_or(json!(4096)),
        "cleanupPolicy": config.pointer("/set/diskCacheCleanupPolicy").cloned().unwrap_or(json!("lru")),
    })
}

fn apply_disk_cache_config(state: &AppState, next: &Value) {
    state.mutate_config(|config| {
        if let Some(set) = config.get_mut("set").and_then(Value::as_object_mut) {
            if let Some(v) = next.get("enabled") {
                set.insert("enableDiskCache".into(), v.clone());
            }
            if let Some(v) = next.get("directory") {
                set.insert("diskCacheDir".into(), v.clone());
            }
            if let Some(v) = next.get("maxSizeMB") {
                set.insert("diskCacheMaxSizeMB".into(), v.clone());
            }
            if let Some(v) = next.get("cleanupPolicy") {
                set.insert("diskCacheCleanupPolicy".into(), v.clone());
            }
        }
    });
}

#[tauri::command]
async fn ipc_send(
    window: tauri::WebviewWindow,
    channel: String,
    args: Option<Value>,
) -> Result<(), String> {
    access::check(window.label(), &channel, true)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        ipc_send_blocking(window, app.state::<AppState>(), channel, args)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn ipc_send_blocking(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    channel: String,
    args: Option<Value>,
) -> Result<(), String> {
    let args = args.unwrap_or(Value::Null);
    match channel.as_str() {
        "minimize-window" => {
            let _ = window.minimize();
        }
        "maximize-window" => toggle_maximize(&window),
        // 上游 Windows 语义：close = 退出（托盘常驻走 mini-tray）。
        "close-window" => {
            state.set_quitting();
            window.app_handle().exit(0);
        }
        "quit-app" => {
            state.set_quitting();
            window.app_handle().exit(0);
        }
        "mini-tray" => {
            desktop::window::hide_to_tray(&window.app_handle().clone());
        }
        "restore-window" => {
            let app = window.app_handle().clone();
            desktop::window::exit_mini_mode(&app);
        }
        "mini-window" => {
            desktop::window::enter_mini_mode(&window.app_handle().clone());
        }
        "resize-window" => {
            let arr = args.as_array().cloned().unwrap_or_default();
            let width = arr.first().and_then(Value::as_f64).unwrap_or(1200.0);
            let height = arr.get(1).and_then(Value::as_f64).unwrap_or(780.0);
            desktop::window::resize_window(&window.app_handle().clone(), width, height);
        }
        "resize-mini-window" => {
            let show_playlist = args
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_bool)
                .unwrap_or(false);
            desktop::window::resize_mini_window(&window.app_handle().clone(), show_playlist);
        }
        "update-current-song" => {
            let song = args.as_array().and_then(|a| a.first()).cloned();
            if let Ok(mut slot) = state.now_playing.lock() {
                *slot = song;
            }
            desktop::lyric::on_song_changed(window.app_handle());
            desktop::tray::refresh(&window.app_handle().clone());
        }
        "disable-shortcuts" => desktop::shortcuts::disable(),
        "enable-shortcuts" => desktop::shortcuts::enable(&window.app_handle().clone()),
        // 排障用：AURALIS_DEBUG_IPC=1 时开放，没有桌面操控授权也能验证「界面不在时的媒体键行为」。
        "debug-dispatch" => {
            if debug_ipc_enabled() {
                if let Some(action) = ipc_util::str_at(&args, 0) {
                    println!("[debug] dispatch {action}");
                    desktop::dispatch_action(&window.app_handle().clone(), action);
                }
            } else {
                println!("[debug] debug-dispatch 未开放（需要 AURALIS_DEBUG_IPC=1）");
            }
        }
        // 其余通道交给各功能域自己认领（后台镜像 / 歌词 / 下载与曲库 / 扩展能力）。
        other => {
            let job = (window.app_handle().clone(), other.to_string(), args.clone());
            if send_jobs().send(job).is_err() {
                eprintln!("[ipc] send 队列已关闭，丢弃通道 {other}");
            }
        }
    }
    Ok(())
}

#[tauri::command]
async fn ipc_invoke(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    channel: String,
    args: Option<Value>,
) -> Result<Value, String> {
    access::check(window.label(), &channel, false)?;
    let args = args.unwrap_or(Value::Null);
    let value = match channel.as_str() {
        "renderer:state" | "renderer:ready" => {
            if window.label() != MAIN_LABEL {
                return Err("只有主窗口可以接管播放".into());
            }
            let app = window.app_handle().clone();
            let ready = channel == "renderer:ready";
            let revision = ipc_util::at(&args, 0)
                .and_then(Value::as_u64)
                .unwrap_or(u64::MAX);
            tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
                let _commit = desktop::playback::lock()?;
                let state = app.state::<AppState>();
                let mut snapshot = if ready {
                    // 内核快照已前进（切歌或播完）时 revision 对不上，让渲染层重新读取后再接管。
                    if !app
                        .state::<std::sync::Arc<AudioEngine>>()
                        .claim_renderer(revision)?
                    {
                        return Ok(json!({ "ready": false }));
                    }
                    json!({ "ready": true, "sleepTimer": desktop::sleep_timer::snapshot() })
                } else {
                    webview_ext::set_renderer_ready(false);
                    renderer_snapshot(&app, &state)
                };
                // 收藏与历史变更随播放快照交给渲染层。
                snapshot["favorites"] = desktop::favorite::take_changes(&app);
                snapshot["history"] = desktop::play_history::take(&app);
                Ok(snapshot)
            })
            .await
            .map_err(|error| error.to_string())??
        }
        "queue:step" => {
            desktop::queue::play_relative(
                window.app_handle(),
                ipc_util::at(&args, 0)
                    .and_then(Value::as_i64)
                    .unwrap_or(1)
                    .clamp(-1, 1) as i32,
            );
            Value::Null
        }
        "queue:sync" => {
            let app = window.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                desktop::queue::handle_sync(&app, ipc_util::at(&args, 0).unwrap_or(&Value::Null))
            })
            .await
            .map_err(|error| error.to_string())??;
            Value::Null
        }
        "queue:state" => desktop::queue::snapshot(window.app_handle()),
        // 界面重建时取回后台期间的收藏与听歌历史变更，取走后原生侧清空；两者都读文件。
        "favorite:take-changes" => {
            let app = window.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || desktop::favorite::take_changes(&app))
                .await
                .map_err(|error| error.to_string())?
        }
        "background-history:take" => {
            let app = window.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || desktop::play_history::take(&app))
                .await
                .map_err(|error| error.to_string())?
        }
        "sleep-timer:sync" => {
            desktop::sleep_timer::handle_sync(
                window.app_handle(),
                ipc_util::at(&args, 0).unwrap_or(&Value::Null),
            );
            desktop::sleep_timer::snapshot()
        }
        "sleep-timer:track-changed" => {
            let app = window.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                desktop::sleep_timer::on_background_track_changed(&app)
            })
            .await
            .map_err(|error| error.to_string())?;
            desktop::sleep_timer::snapshot()
        }
        "sleep-timer:stop" => {
            let app = window.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                desktop::sleep_timer::stop_playback(&app, "定时关闭已触发，已暂停播放")
            })
            .await
            .map_err(|error| error.to_string())?;
            desktop::sleep_timer::snapshot()
        }
        "is-window-maximized" => json!(window.is_maximized().unwrap_or(false)),
        "is-fullscreen" => json!(window.is_fullscreen().unwrap_or(false)),
        "toggle-fullscreen" => {
            let next = !window.is_fullscreen().unwrap_or(false);
            let _ = window.set_fullscreen(next);
            json!(next)
        }
        "get-store-value" => {
            let key = args
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("");
            let config = state
                .config
                .lock()
                .map(|c| c.clone())
                .unwrap_or(Value::Null);
            value_at(&config, key).cloned().unwrap_or(Value::Null)
        }
        "shortcuts:get-config" => {
            let config = state.config_copy();
            config
                .get("shortcuts")
                .cloned()
                .unwrap_or_else(|| json!({}))
        }
        "shortcuts:validate" => {
            let payload = args
                .as_array()
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            desktop::shortcuts::validate(&payload)
        }
        "shortcuts:save" => {
            let payload = args
                .as_array()
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            desktop::shortcuts::save(&window.app_handle().clone(), payload)
        }
        "get-window-state" => {
            let config = state.config_copy();
            config.get("windowState").cloned().unwrap_or(Value::Null)
        }
        "reset-window-state" => {
            state.mutate_config(|config| {
                if let Some(object) = config.as_object_mut() {
                    object.remove("windowState");
                }
            });
            Value::Null
        }
        "get-system-fonts" => json!(system_fonts()),
        "get-local-ip-addresses" => json!(local_ip_addresses()),
        "get-content-zoom" => {
            let config = state
                .config
                .lock()
                .map(|c| c.clone())
                .unwrap_or(Value::Null);
            config
                .pointer("/set/contentZoomFactor")
                .cloned()
                .unwrap_or(json!(1))
        }
        "get-disk-cache-config" => {
            let config = state
                .config
                .lock()
                .map(|c| c.clone())
                .unwrap_or(Value::Null);
            disk_cache_config(&config)
        }
        "set-disk-cache-config" => {
            if let Some(directory) = ipc_util::at(&args, 0)
                .and_then(|value| value.get("directory"))
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                media::permissions::ensure(window.app_handle(), std::path::Path::new(directory))?;
            }
            if let Some(next) = args.as_array().and_then(|a| a.first()).cloned() {
                let app = window.app_handle().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    apply_disk_cache_config(&app.state::<AppState>(), &next);
                })
                .await
                .map_err(|error| error.to_string())?;
            }
            Value::Null
        }
        // 排障用：读渲染层推上来的当前歌曲（验证队列接管后托盘/媒体卡片信息是否跟着换）。
        "debug-now-playing" => {
            let song = state.now_playing.lock().ok().and_then(|slot| slot.clone());
            let playing = state.playing.lock().map(|p| *p).unwrap_or(false);
            json!({ "nowPlaying": song, "playing": playing })
        }
        // 排障用：模拟「后台输出设备变化」，验证重建输出流能续播、不会打断播放。
        "debug-restart-output" => {
            if !debug_ipc_enabled() {
                json!({ "ok": false, "error": "需要 AURALIS_DEBUG_IPC=1" })
            } else if let Some(engine) = window.try_state::<std::sync::Arc<AudioEngine>>() {
                let engine = engine.inner().clone();
                tauri::async_runtime::spawn_blocking(move || match engine.restart_output() {
                    Ok(()) => json!({ "ok": true }),
                    Err(err) => json!({ "ok": false, "error": err }),
                })
                .await
                .unwrap_or_else(|err| json!({ "ok": false, "error": err.to_string() }))
            } else {
                json!({ "ok": false, "error": "音频内核未初始化" })
            }
        }
        // shim 包装后的 window.open 走这里：只允许 http/https，用系统浏览器打开。
        "open-external" => {
            let url = args
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            match open_external_url(&url) {
                Ok(()) => json!(true),
                Err(err) => {
                    // 不打印完整 URL（可能带 query 里的登录参数），只留原因。
                    eprintln!("[ipc] open-external 被拒或失败: {err}");
                    return Err(err);
                }
            }
        }
        // 搜索建议：本地 API 的 /search/suggest 有网络等待，丢进阻塞线程池。
        "get-search-suggestions" => {
            let keywords = args
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let app = window.app_handle().clone();
            match tauri::async_runtime::spawn_blocking(move || search_suggestions(&app, &keywords))
                .await
            {
                Ok(Ok(value)) => value,
                Ok(Err(err)) => {
                    eprintln!("[ipc] get-search-suggestions 失败: {err}");
                    // 网络失败要把错误交回渲染层，让搜索框的 catch 返回空建议。
                    return Err(err);
                }
                Err(err) => {
                    let message = format!("搜索建议任务失败: {err}");
                    eprintln!("[ipc] {message}");
                    return Err(message);
                }
            }
        }
        // 其余通道交给各功能域自己认领（歌词 / 下载与曲库 / 扩展能力 / 外挂音源）。
        // 这些通道里可能有秒级的网络等待（外挂音源最多 3 个平台 × 8 秒预算）、
        // 整目录扫描与磁盘清理，所以丢到阻塞线程池，别占着界面线程。
        other => {
            let app = window.app_handle().clone();
            let channel = other.to_string();
            let args = args.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let state = app.state::<AppState>();
                desktop::lyric::handle_invoke(&app, state.inner(), &channel, &args)
                    .or_else(|| media::handle_invoke(&app, state.inner(), &channel, &args))
                    .or_else(|| ext::handle_invoke(&app, state.inner(), &channel, &args))
                    .or_else(|| source::handle_invoke(&app, state.inner(), &channel, &args))
                    .ok_or_else(|| {
                        log_unknown(&state, "invoke", &channel);
                        format!("未实现的通道: {channel}")
                    })
            })
            .await
            .map_err(|error| error.to_string())??
        }
    };
    Ok(value)
}

/// 排障用：查系统里当前媒体会话，确认 SMTC 是否上屏。
#[tauri::command]
fn smtc_debug() -> Value {
    desktop::smtc::debug_current_session()
}

#[tauri::command]
fn shim_ready(payload: Option<Value>) {
    println!("[shim] ready {payload:?}");
}

/// 渲染层自检：Vue 挂载情况与首屏规模，用来在无截图环境下确认界面确实渲染了。
#[tauri::command]
fn ui_probe(probe: Option<Value>) {
    println!("[ui] probe {probe:?}");
}

#[tauri::command]
fn ui_error(err: Option<Value>) {
    println!("[ui] error {err:?}");
}

fn toggle_maximize(window: &tauri::WebviewWindow) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    } else {
        let _ = window.maximize();
    }
}

fn build_init_script(app: &tauri::AppHandle, state: &AppState) -> String {
    let config = state.config_copy();
    let now_playing = state.now_playing.lock().ok().and_then(|slot| slot.clone());
    let playing = state.playing.lock().map(|p| *p).unwrap_or(false);
    let audio = app
        .try_state::<std::sync::Arc<AudioEngine>>()
        .map(|engine| engine.status())
        .unwrap_or(Value::Null);

    let bootstrap = json!({
        "set": config.get("set").cloned().unwrap_or_else(|| json!({})),
        "shortcuts": config.get("shortcuts").cloned().unwrap_or_else(|| json!({})),
        "version": app.package_info().version.to_string(),
        "platform": std::env::consts::OS,
        "authenticated": session::cookie(app).is_some(),
        "isDev": cfg!(debug_assertions),
        "appDataDir": state.app_data_dir,
        // 窗口被销毁重建时，渲染层据此接上仍在播放的内核状态。
        "audio": audio,
        "nowPlaying": now_playing,
        "playing": playing,
        // 后台切歌发生在渲染层不在的时候，重建时以 Rust 的队列与索引为准。
        "queue": desktop::queue::snapshot(app),
    });

    format!(
        "window.__AURALIS_BOOTSTRAP__ = {};",
        serde_json::to_string(&bootstrap).unwrap_or_else(|_| "{}".into())
    )
}

fn main() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            desktop::open_files::another_instance(app, argv, cwd);
        }))
        .invoke_handler(tauri::generate_handler![
            ipc_send,
            ipc_invoke,
            settings_update,
            api_server::ncm_request,
            session::session_set,
            session::session_status,
            session::session_validate,
            ext::lx_runtime::lx_execute,
            desktop::queue::resolve_track,
            shim_ready,
            ui_probe,
            ui_error,
            audio::engine::audio_probe,
            audio::engine::audio_play,
            audio::engine::audio_pause,
            audio::engine::audio_resume,
            audio::engine::audio_stop,
            audio::engine::audio_seek,
            audio::engine::audio_set_volume,
            audio::engine::audio_set_rate,
            audio::engine::audio_set_eq,
            audio::engine::audio_devices,
            audio::engine::audio_set_device,
            audio::engine::audio_status,
            smtc_debug
        ]);

    #[cfg(feature = "e2e")]
    let builder = builder.plugin(tauri_plugin_wdio_webdriver::init());

    let app = builder
        .setup(|app| {
            let handle = app.handle().clone();
            let (config, config_path) = bootstrap::load(&handle)?;
            let app_data_dir = handle
                .path()
                .app_data_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            app.manage(media::permissions::DirectoryGrants::load(&handle, &config)?);

            apply_webview_flags(&config);
            api_server::init(&handle);
            app.manage(session::Session::load(&handle)?);

            app.manage(AppState {
                config: Mutex::new(config),
                config_path: config_path.clone(),
                seen_unknown: Mutex::new(HashSet::new()),
                now_playing: Mutex::new(None),
                playing: Mutex::new(false),
                quitting: AtomicBool::new(false),
                mini_mode: AtomicBool::new(false),
                pre_mini: Mutex::new(None),
                last_window_save: Mutex::new(Instant::now() - Duration::from_secs(1)),
                app_data_dir,
            });

            desktop::queue::restore(&handle);
            desktop::lyric::init(&handle);

            // 原生播放内核：独立音频线程，窗口隐藏/销毁都不影响播放。
            let audio_engine = std::sync::Arc::new(AudioEngine::start(handle.clone()));
            app.manage(audio_engine.clone());

            // 自然播完统一由原生队列推进，页面生命周期不影响调度。
            let end_hook_handle = handle.clone();
            audio::engine::set_end_hook(move |revision| {
                desktop::queue::handle_track_end(&end_hook_handle, revision);
            });

            // 后台睡眠定时：界面销毁/挂起后到点暂停内核（渲染层通过 sleep-timer:sync 同步）。
            desktop::sleep_timer::init(&handle);

            // 系统媒体控制（SMTC）线程，窗口创建后由 window 模块绑定 HWND。
            desktop::smtc::init(&handle, audio_engine.clone());

            // 托盘、全局快捷键、主窗口。
            if let Err(err) = desktop::tray::init(&handle) {
                eprintln!("[tray] 初始化失败: {err}");
            }
            desktop::lyric::restore(&handle);
            desktop::shortcuts::init(&handle);
            // 初始化下载、曲库目录、扩展与更新状态。
            media::init(&handle);
            ext::init(&handle);
            source::init(&handle);
            desktop::open_files::startup(&handle);
            desktop::window::create_main_window(&handle)?;

            println!("[auralis] config={}", config_path.display());

            // 排障用：AURALIS_SMTC_DEBUG=1 时定期打印系统媒体会话，确认 SMTC 是否上屏。
            if std::env::var("AURALIS_SMTC_DEBUG")
                .map(|v| v == "1")
                .unwrap_or(false)
            {
                let handle = handle.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(5));
                    if handle.get_webview_window(MAIN_LABEL).is_none() {
                        println!("[smtc-debug] 界面已销毁");
                    }
                    println!("[smtc-debug] {:?}", desktop::smtc::debug_current_session());
                });
            }

            // 排障用自检：AURALIS_AUDIO_SELFTEST=1 时自动走一遍真实播放链路。
            if std::env::var("AURALIS_AUDIO_SELFTEST")
                .map(|v| v == "1")
                .unwrap_or(false)
            {
                let engine = audio_engine.clone();
                let selftest_handle = handle.clone();
                std::thread::spawn(move || audio::selftest::run(engine, selftest_handle));
            }

            // 性能实验用：AURALIS_PERF_HIDE_SECS=5 启动 5 秒后隐藏窗口；
            // 再加 AURALIS_PERF_SUSPEND=1 会在隐藏后调用 WebView2 的 TrySuspend。
            if let Ok(secs) = std::env::var("AURALIS_PERF_HIDE_SECS") {
                if let Ok(secs) = secs.parse::<u64>() {
                    let handle = handle.clone();
                    let suspend = std::env::var("AURALIS_PERF_SUSPEND")
                        .map(|v| v == "1")
                        .unwrap_or(false);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(secs));
                        desktop::window::hide_to_tray(&handle);
                        println!("[perf] 已隐藏窗口（{secs}s 后）");
                        if suspend {
                            std::thread::sleep(Duration::from_millis(1200));
                            if let Some(win) = handle.get_webview_window(MAIN_LABEL) {
                                let ok = webview_ext::try_suspend(&win);
                                println!("[perf] try_suspend 已发起={ok}");
                            }
                        }
                    });
                }
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build Auralis");

    app.run(|handle, event| match event {
        tauri::RunEvent::ExitRequested { api, code, .. } => {
            let state = handle.state::<AppState>();
            // 关闭主窗口后，托盘与播放内核仍需运行。
            if code.is_none() && !state.quitting.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
        tauri::RunEvent::Exit => flush_native_config(),
        _ => {}
    });
}

#[cfg(test)]
mod sync_tests {
    use super::*;

    #[test]
    fn settings_patch_preserves_native_fields_and_supports_explicit_clear() {
        let mut config = json!({"set": {"localMusicDirs": ["D:/Music"], "language": "en", "activeLxMusicApiId": "x"}});
        patch_settings(
            &mut config,
            json!({"language": "zh-CN", "activeLxMusicApiId": null}),
        );
        assert_eq!(config["set"]["localMusicDirs"], json!(["D:/Music"]));
        assert!(config["set"]["activeLxMusicApiId"].is_null());
    }

    fn config_state(path: &std::path::Path, config: Value) -> AppState {
        AppState {
            config: Mutex::new(config),
            config_path: path.to_owned(),
            seen_unknown: Mutex::default(),
            now_playing: Mutex::default(),
            playing: Mutex::new(false),
            quitting: AtomicBool::new(false),
            mini_mode: AtomicBool::new(false),
            pre_mini: Mutex::default(),
            last_window_save: Mutex::new(Instant::now()),
            app_data_dir: String::new(),
        }
    }

    #[test]
    fn exit_flush_preserves_the_last_queued_lyric_switch() {
        let path =
            std::env::temp_dir().join(format!("auralis-lyric-exit-{}.json", std::process::id()));
        let app = tauri::Builder::default()
            .any_thread()
            .manage(config_state(&path, json!({})))
            .build(tauri::generate_context!())
            .unwrap();
        for open in [true, false, true, false] {
            save_native_config(app.handle(), "lyricWindowOpen", json!(open));
        }
        flush_native_config();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let _ = std::fs::remove_file(path);
        assert_eq!(saved["lyricWindowOpen"], false);
    }

    #[test]
    fn concurrent_config_changes_persist_latest_memory_state() {
        let path =
            std::env::temp_dir().join(format!("auralis-config-order-{}.json", std::process::id()));
        let state = std::sync::Arc::new(config_state(&path, json!({"counter": 0})));
        let writers: Vec<_> = (0..8)
            .map(|_| {
                let state = state.clone();
                std::thread::spawn(move || {
                    for _ in 0..8 {
                        state.mutate_config(|config| {
                            config["counter"] = json!(config["counter"].as_u64().unwrap() + 1)
                        });
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let _ = std::fs::remove_file(path);
        assert_eq!(saved, state.config_copy());
        assert_eq!(saved["counter"], 64);
    }
}
