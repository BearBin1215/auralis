//! 后台队列镜像：界面被后台策略销毁后，托盘与系统媒体键的上一首/下一首仍然可用。
//!
//! 为什么需要它：上一首/下一首原本由渲染层 `playlist` store 处理，界面销毁后 WebView
//! 连 Vue 一起没了，没人接这两个动作。渲染层把「播放列表 + 当前索引 + 音质档位 + 登录
//! cookie」通过 `queue:sync` 同步到这里，Rust 侧就能自己解出下一首的播放地址并交给音频内核。
//!
//! 状态放在进程级静态变量里（不改 `AppState`）：队列是渲染层的镜像，跟窗口生命周期无关。
//! 界面重建后渲染层会立刻重新同步一次，覆盖旧快照。
//!
//! 「渲染层不在」有两种：默认 `destroy` 策略下 WebView 被销毁；`suspend` 策略下窗口
//! 保留但 WebView 被 TrySuspend 挂起（JS 冻结，收不到 `end`）。后者不能只看窗口是否存在，
//! 统一用 `webview_ext::renderer_available` 判断。

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::audio::source::{classify_source, SourceSpec};
use crate::audio::AudioEngine;
use crate::webview_ext;
use crate::{desktop, AppState};

/// 单次切歌最多试几首（列表里可能有版权/需要解析音源的歌，取不到地址就跳过继续下一首）。
const MAX_ATTEMPTS: usize = 5;

/// 解析播放地址的超时。本地 API 正常几十毫秒，给足余量但不至于卡住后台线程。
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(8);

/// 队列快照：字段与渲染层 `queue:sync` 的 payload 一一对应。
#[derive(Debug, Clone, Default)]
struct QueueSnapshot {
    /// 上游歌曲对象（裁剪掉歌词/封面色等大字段后原样保留 id/name/ar/al/source）。
    songs: Vec<Value>,
    /// 当前播放到第几首。
    index: usize,
    /// 音质档位字符串（standard/higher/exhigh/lossless/...），与渲染层 `set.musicQuality` 一致。
    level: String,
    /// 网易云 cookie（`localStorage.token`），没登录时为 None。
    cookie: Option<String>,
    /// 播放模式（0 列表循环 / 1 单曲循环 / 2 随机 / 3 心动），与 `playlist.playMode` 一致。
    mode: u8,
    /// 是否正在播私人 FM（`playerCore.isFmPlaying`）：队列只有 1 首，播完要再取一首。
    is_fm: bool,
    /// 渲染层启用的外挂音源名单（`set.enabledMusicSources`）。
    ///
    /// `None` 表示老快照没有这个字段，按默认平台兜底；`Some([])` 表示用户全关了，
    /// 后台不再尝试外挂解析。
    sources: Option<Vec<String>>,
}

/// 后台播完一首后要做什么。
///
/// 抽成纯函数是为了能单测：真实分支里混着 HTTP 取地址和音频内核调用，不好覆盖。
/// 优先级与渲染层 `MusicHook.ts` 里 `audioService.on('end')` 完全一致：
/// 先看单曲循环，再看私人 FM，最后才按列表推进。
#[derive(Debug, Clone, PartialEq, Eq)]
enum NextAction {
    /// 队列为空，没有可播的。
    Stop,
    /// 重播当前曲（单曲循环；队列只剩一首时也这样，等价于列表循环）。
    Replay,
    /// 顺序推进一首（列表循环 / 随机 / 心动；末首回绕到列表头）。
    Step,
    /// 私人 FM：再向本地 API 要一首。
    FetchFm,
}

/// 只看模式、索引、队列长度和 FM 标志，决定播完做什么。
///
/// 与渲染层 `playlist.ts::_nextPlay` + `MusicHook.ts` 的 end 分支保持一致：
/// - 顺序播放（mode 0）播到最后一首就停，不回绕；
/// - 随机（mode 2）时列表已经被渲染层洗过牌，后台只需要顺着往后走；
/// - 心动（mode 3）同样按列表推进。
fn next_action(mode: u8, index: usize, len: usize, is_fm: bool) -> NextAction {
    if len == 0 {
        return NextAction::Stop;
    }
    // 渲染层的顺序是先判单曲循环、再判 FM；两者同时为真时按单曲循环重播。
    if mode == 1 {
        return NextAction::Replay;
    }
    if is_fm {
        return NextAction::FetchFm;
    }
    if mode == 0 && index >= len - 1 {
        // 与渲染层 `if (playMode === 0 && index >= len - 1) 停止播放` 对齐。
        return NextAction::Stop;
    }
    if len == 1 {
        // 随机/心动模式下只有一首：回绕等于重播，托盘才不会一首一停。
        return NextAction::Replay;
    }
    NextAction::Step
}

static QUEUE: OnceLock<Mutex<QueueSnapshot>> = OnceLock::new();

fn queue_state() -> &'static Mutex<QueueSnapshot> {
    QUEUE.get_or_init(|| Mutex::new(QueueSnapshot::default()))
}

/// 渲染层 `queue:sync` 的入口。主窗口通过 `ipc_invoke` 调用，旧版 send 调用由
/// `desktop::lyric::handle_send` 转发。
///
/// payload 形状：`{ songs: [...], index: number, level: string, cookie?: string,
/// mode?: number, isFm?: boolean }`。缺 `songs` 时按索引做轻量更新，沿用已有列表。
pub fn handle_sync(payload: &Value) {
    let mut next = parse_payload(payload);
    let Ok(mut slot) = queue_state().lock() else {
        eprintln!("[queue] 队列锁异常");
        return;
    };
    if payload.get("songs").is_none() {
        next.songs = std::mem::take(&mut slot.songs);
        next.index = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        next.index = next.index.min(next.songs.len().saturating_sub(1));
    }
    let count = next.songs.len();
    let index = next.index;
    *slot = next;
    // 同步只在队列/索引变化时发生（渲染层有防抖），留一行日志便于排查后台切歌。
    if count > 0 {
        println!("[queue] 已同步队列 {count} 首，当前索引 {index}");
    }
}

/// 解析渲染层 payload；歌曲数组为空也算合法（清空队列）。
fn parse_payload(payload: &Value) -> QueueSnapshot {
    let songs: Vec<Value> = payload
        .get("songs")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|item| item.is_object())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let index = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    let index = if songs.is_empty() {
        0
    } else {
        index.min(songs.len() - 1)
    };
    let level = payload
        .get("level")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cookie = payload
        .get("cookie")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string);
    // 老版本快照没有这两个字段：按「列表循环 + 非 FM」兜底，升级瞬间后台播完也不会卡住。
    let mode = match payload.get("mode").and_then(Value::as_u64) {
        Some(value) if value <= 3 => value as u8,
        // 未知模式（含老快照的缺省）一律按列表循环处理，宁可多播也不要停在原地。
        _ => 0,
    };
    let is_fm = payload
        .get("isFm")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // 外挂音源开关：没这个字段（旧快照）和空数组含义不同，必须区分。
    let sources = payload
        .get("sources")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<String>>()
        });

    QueueSnapshot {
        songs,
        index,
        level,
        cookie,
        mode,
        is_fm,
        sources,
    }
}

/// 内核自然播完一首时调用（由 `audio::engine::set_end_hook` 注册）。
///
/// 回调运行在音频线程上，不能在这里等 pause/play 的回复，所以只把动作投递到后台队列线程。
/// 真正的判断在 [`run_end`]：渲染层能用时直接返回（它收到 `audio:event` 的 `end`
/// 会自己推进，这里再推就会跳两首）。渲染层不可用分两种：默认 `destroy` 策略下
/// WebView 被销毁；`suspend` 策略下窗口还在，但 JS 被 TrySuspend 冻结（收不到 end，
/// 也不会接托盘动作）。是否接管由 [`webview_ext::renderer_available`] 决定。
pub fn handle_track_end(app: &AppHandle) {
    enqueue(app, QueueAction::End);
}

fn run_end(app: &AppHandle, snapshot: &QueueSnapshot, generation: u64, job_id: u64) {
    let Ok(commit_guard) = super::playback::lock() else {
        return;
    };
    if generation != super::playback::generation() || webview_ext::renderer_available(app) {
        return;
    }
    // 「播放列表结束」定时：放到最后一首就停，不再回绕。
    if super::sleep_timer::blocks_playlist_end(
        app,
        snapshot.index,
        snapshot.songs.len(),
        snapshot.mode,
        snapshot.is_fm,
    ) {
        finish_job(job_id);
        return;
    }
    let (action, log) = match next_action(
        snapshot.mode,
        snapshot.index,
        snapshot.songs.len(),
        snapshot.is_fm,
    ) {
        NextAction::Stop => {
            mark_stopped(app, "队列已结束，播完即停");
            finish_job(job_id);
            return;
        }
        NextAction::Replay => (
            QueueAction::Replay,
            "渲染层不可用，重播当前曲（单曲循环或单曲队列）",
        ),
        NextAction::Step => (QueueAction::Relative(1), "渲染层不可用，播完顺序切下一首"),
        NextAction::FetchFm => (QueueAction::Fm, "渲染层不可用，私人 FM 继续取下一首"),
    };
    drop(commit_guard);
    println!("[queue] {log}");
    run_action(app, snapshot, action, generation, job_id);
}

/// 相对当前索引移动 `delta` 首（循环，越界绕回列表头/尾）。
fn advance(index: usize, len: usize, delta: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let len_i = len as i64;
    let next = (index as i64 + delta as i64).rem_euclid(len_i);
    next as usize
}

/// 从歌曲对象里取供网易云接口使用的数字 ID。
fn netease_id(song: &Value) -> Option<u64> {
    if let Some(source) = song.get("source").and_then(Value::as_str) {
        if source != "netease" {
            return None;
        }
    }
    match song.get("id") {
        Some(Value::Number(number)) => number.as_u64(),
        Some(Value::String(text)) => text.parse::<u64>().ok(),
        _ => None,
    }
}

/// 后台解析一首歌的播放地址。
///
/// 顺序与渲染层 `getSongUrl` 的兜底链路对齐：
/// 1. 本地文件直接交给内核；
/// 2. 网易云曲目走本地 API 重新取址（优先，签名链接有时效）；
/// 3. 官方取不到时用快照里未过期的在线地址（自定义 API / 已解析的外挂直链、缓存地址）；
/// 4. 还没有就按启用的外挂平台再找一遍（酷我 / 咪咕 / 酷狗）。
fn resolve_queue_song_url(
    song: &Value,
    api_port: u16,
    level: &str,
    cookie: Option<&str>,
    sources: Option<&[String]>,
) -> Result<String, String> {
    if let Some(url) = local_play_url(song) {
        return Ok(url);
    }

    // 网易云曲目优先重新取址：签名链接有时效，镜像里的旧地址可能已经失效；
    // 官方取不到（版权/下架）时再退回镜像地址与外挂解析（自定义 API 的地址在这里）。
    let last_error = if let Some(id) = netease_id(song) {
        match resolve_song_url(api_port, id, level, cookie) {
            Ok(url) => return Ok(url),
            Err(err) => {
                eprintln!("[queue] 网易云取址失败 id={id}: {err}，尝试镜像地址/外挂音源");
                err
            }
        }
    } else {
        "没有本地文件地址或网易云 ID".to_string()
    };

    if let Some(url) = reusable_play_url(song) {
        return Ok(url);
    }
    if let Some(url) = crate::source::resolve_for_song(song, sources) {
        return Ok(url);
    }
    Err(last_error)
}

/// 本地文件地址（`local://` / `file://`）。
fn local_play_url(song: &Value) -> Option<String> {
    let url = song.get("playMusicUrl")?.as_str()?.trim();
    let is_local_url = url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("local") || scheme.eq_ignore_ascii_case("file")
    });
    if is_local_url && matches!(classify_source(url), Ok(SourceSpec::Local { .. })) {
        return Some(url.to_owned());
    }
    None
}

/// 快照里还没过期的在线地址。
///
/// 渲染层只在 `expiredAt` 还没到时才把地址同步过来（自定义 API / 外挂直链 / 缓存地址
/// 都可能出现在这里）；过期后必须重新解析，避免拿一条签名失效的链接去播放。
fn reusable_play_url(song: &Value) -> Option<String> {
    let url = song.get("playMusicUrl")?.as_str()?.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    let expired_at = song.get("expiredAt").and_then(Value::as_i64)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0);
    (expired_at > now).then(|| url.to_string())
}

/// 后台动作顺序执行，后一个动作从前一个已提交的索引继续推进。
#[derive(Clone, Copy)]
enum QueueAction {
    Relative(i32),
    Replay,
    Fm,
    End,
}

static JOBS: OnceLock<std::sync::mpsc::Sender<(AppHandle, QueueAction, u64, u64)>> =
    OnceLock::new();
#[derive(Default)]
struct PendingJobs {
    next_id: u64,
    jobs: std::collections::HashMap<u64, (u64, QueueAction)>,
}
static PENDING: OnceLock<Mutex<PendingJobs>> = OnceLock::new();
fn pending() -> &'static Mutex<PendingJobs> {
    PENDING.get_or_init(|| Mutex::new(PendingJobs::default()))
}
fn finish_job(id: u64) {
    if let Ok(mut jobs) = pending().lock() {
        jobs.jobs.remove(&id);
    }
}

/// 调用方需持有播放提交锁：取出尚未提交的动作，并让此前的网络请求随 generation 失效。
pub fn take_pending_actions() -> Value {
    let generation = super::playback::generation();
    let Ok(jobs) = pending().lock() else {
        return json!([]);
    };
    let mut actions = jobs
        .jobs
        .iter()
        .filter(|(_, (request_generation, _))| *request_generation == generation)
        .map(|(id, (_, action))| {
            (
                *id,
                match action {
                    QueueAction::Relative(delta) => json!({"kind": "relative", "delta": delta}),
                    _ => json!({"kind": "end"}),
                },
            )
        })
        .collect::<Vec<_>>();
    actions.sort_by_key(|(id, _)| *id);
    super::playback::invalidate();
    json!(actions
        .into_iter()
        .map(|(_, action)| action)
        .collect::<Vec<_>>())
}

fn enqueue(app: &AppHandle, action: QueueAction) {
    let jobs = JOBS.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(AppHandle, QueueAction, u64, u64)>();
        std::thread::Builder::new()
            .name("amp-queue".into())
            .spawn(move || {
                while let Ok((app, action, generation, id)) = rx.recv() {
                    if generation == super::playback::generation() {
                        let snapshot = queue_state()
                            .lock()
                            .map(|slot| slot.clone())
                            .unwrap_or_default();
                        run_action(&app, &snapshot, action, generation, id);
                    }
                    finish_job(id);
                }
            })
            .expect("后台队列线程启动失败");
        tx
    });
    let id = match pending().lock() {
        Ok(mut pending) => {
            let generation = super::playback::generation();
            pending.next_id = pending.next_id.wrapping_add(1);
            let id = pending.next_id;
            pending.jobs.insert(id, (generation, action));
            (id, generation)
        }
        Err(_) => return,
    };
    let (id, generation) = id;
    if jobs.send((app.clone(), action, generation, id)).is_err() {
        finish_job(id);
        eprintln!("[queue] 后台队列线程已退出");
    }
}

pub fn play_relative(app: &AppHandle, delta: i32) {
    enqueue(app, QueueAction::Relative(delta));
}

/// 解析在锁外完成，播放与元数据提交在同一把锁内；前台接管后旧请求随之失效。
fn play_resolved(
    app: &AppHandle,
    url: &str,
    index: usize,
    song: Value,
    generation: u64,
    counts_as_track_change: bool,
    fm: bool,
    job_id: u64,
) -> Result<(), String> {
    let _commit = super::playback::lock()?;
    if generation != super::playback::generation() || webview_ext::renderer_available(app) {
        return Ok(());
    }
    let engine = app
        .try_state::<Arc<AudioEngine>>()
        .ok_or("音频内核未初始化")?;
    engine.play(url, 0.0)?;
    if fm {
        replace_queue_with_single(&song);
    }
    commit(app.clone(), index, song, counts_as_track_change);
    finish_job(job_id);
    Ok(())
}

fn run_action(
    app: &AppHandle,
    snapshot: &QueueSnapshot,
    action: QueueAction,
    generation: u64,
    job_id: u64,
) {
    if matches!(action, QueueAction::End) {
        run_end(app, snapshot, generation, job_id);
        return;
    }
    let api_port = app.state::<AppState>().api_port;
    let level = level_or_default(&snapshot.level);
    if matches!(action, QueueAction::Fm) {
        let result = fetch_personal_fm(api_port, snapshot.cookie.as_deref())
            .and_then(|raw| normalize_fm_song(&raw).ok_or("私人 FM 返回的歌曲无效".into()))
            .and_then(|song| {
                let url = resolve_queue_song_url(
                    &song,
                    api_port,
                    &level,
                    snapshot.cookie.as_deref(),
                    snapshot.sources.as_deref(),
                )?;
                play_resolved(app, &url, 0, song, generation, true, true, job_id)
            });
        if let Err(error) = result {
            eprintln!("[queue] 私人 FM 切歌失败: {error}");
        }
        return;
    }
    let len = snapshot.songs.len();
    if len == 0 {
        return;
    }
    let delta = match action {
        QueueAction::Relative(delta) => delta,
        _ => 1,
    };
    if matches!(action, QueueAction::Relative(_)) && delta > 0 {
        let Ok(_commit) = super::playback::lock() else {
            return;
        };
        if generation != super::playback::generation() || webview_ext::renderer_available(app) {
            return;
        }
        if super::sleep_timer::blocks_playlist_end(
            app,
            snapshot.index,
            len,
            snapshot.mode,
            snapshot.is_fm,
        ) {
            finish_job(job_id);
            return;
        }
    }
    let mut candidates = Vec::new();
    if matches!(action, QueueAction::Replay) {
        candidates.push(snapshot.index.min(len - 1));
    }
    candidates.extend(
        (1..=MAX_ATTEMPTS.min(len))
            .map(|step| advance(snapshot.index, len, delta.saturating_mul(step as i32))),
    );
    for candidate in candidates {
        if generation != super::playback::generation() {
            return;
        }
        let song = &snapshot.songs[candidate];
        let result = resolve_queue_song_url(
            song,
            api_port,
            &level,
            snapshot.cookie.as_deref(),
            snapshot.sources.as_deref(),
        )
        .and_then(|url| {
            play_resolved(
                app,
                &url,
                candidate,
                song.clone(),
                generation,
                !matches!(action, QueueAction::Replay) || candidate != snapshot.index,
                false,
                job_id,
            )
        });
        match result {
            Ok(_) => return,
            Err(error) => eprintln!("[queue] 后台切歌失败 index={candidate}: {error}"),
        }
    }
}

/// 调本地 NCM API 取私人 FM 下一首：`GET /personal_fm?cookie=...`。
///
/// 路由确认：`ncm-api-rs` 把 `personal_fm` 列为特殊路由（build.rs 的 SPECIAL_ROUTES），
/// 注册路径是带下划线的 `/personal_fm`，不是 `/personal/fm`；上游对应 weapi 的
/// `/api/v1/radio/get`。返回结构：`{ code: 200, data: [歌曲对象...] }`，取 `data[0]`。
fn fetch_personal_fm(api_port: u16, cookie: Option<&str>) -> Result<Value, String> {
    let Some(cookie) = cookie else {
        return Err("未登录（队列快照里没有 cookie），私人 FM 需要登录态".to_string());
    };
    let url = format!(
        "http://127.0.0.1:{api_port}/personal_fm?cookie={}",
        urlencoding::encode(cookie)
    );

    let client = reqwest::blocking::Client::builder()
        .timeout(RESOLVE_TIMEOUT)
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败: {err}"))?;
    let response = client.get(&url).send().map_err(|err| {
        format!(
            "请求本地 API 失败: {}",
            redact_url_secrets(&err.to_string())
        )
    })?;
    let status = response.status();
    let body: Value = response
        .json()
        .map_err(|err| format!("解析本地 API 响应失败（HTTP {status}）: {err}"))?;

    // 业务错误可能也包在 200 里（例如未登录时 body 里 code=301），所以先看 code 再看 HTTP 状态。
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 200 {
        return Err(format!(
            "接口返回 code={code}（HTTP {status}）: {}",
            truncate(&body.to_string(), 200)
        ));
    }
    body.pointer("/data/0").cloned().ok_or_else(|| {
        format!(
            "接口没有返回歌曲（data 为空）: {}",
            truncate(&body.to_string(), 200)
        )
    })
}

/// 把 FM 接口返回的原始歌曲对象整理成渲染层/托盘认识的形状。
///
/// 为什么不直接用原始对象：FM 接口的字段名和歌单接口不完全一样（`ar`/`artists`、
/// `al`/`album` 两套都出现过），而托盘标题、SMTC 和渲染层恢复都读 `name/ar/al/picUrl`，
/// 这里统一成一套，顺便补上 `source: netease`。
fn normalize_fm_song(raw: &Value) -> Option<Value> {
    let id = raw.get("id")?;
    if !id.is_number() && !id.is_string() {
        return None;
    }
    // 两套字段名都兜底；都缺说明不是一首可播的歌，交给调用方按失败处理。
    let ar = raw
        .get("ar")
        .or_else(|| raw.get("artists"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let al = raw
        .get("al")
        .or_else(|| raw.get("album"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let pic = raw
        .get("picUrl")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| al.get("picUrl").cloned())
        .unwrap_or(Value::Null);

    Some(json!({
        "id": id.clone(),
        "name": raw.get("name").cloned().unwrap_or_else(|| json!("")),
        "picUrl": pic,
        "ar": ar,
        "al": al,
        "dt": raw.get("dt").cloned().unwrap_or_else(|| json!(0)),
        "source": "netease",
        // 渲染层有些地方读 `song` 子对象（歌词/详情），保留原始对象免得恢复后信息缺失。
        "song": raw.clone(),
    }))
}

/// 把队列快照替换成单曲（私人 FM）。
///
/// 只改 songs/index：level/cookie 还要继续用，mode/is_fm 必须保留 —— is_fm 留着 true，
/// 下一次播完才会继续取 FM。
fn replace_queue_with_single(song: &Value) {
    if let Ok(mut slot) = queue_state().lock() {
        slot.songs = vec![song.clone()];
        slot.index = 0;
    }
}

/// 音质档位兜底：老快照/异常 payload 可能没有 level，按 `higher` 解析。
fn level_or_default(level: &str) -> String {
    if level.is_empty() {
        "higher".to_string()
    } else {
        level.to_string()
    }
}

/// 没有可播内容时把状态收干净：`playing=false` + 刷新托盘。
///
/// 为什么必须做：托盘菜单的「播放/暂停」文案读的是 playing；FM 失败后若一直显示
/// 「暂停」但内核没声，用户点了也没反应，看起来就是卡死。
fn mark_stopped(app: &AppHandle, reason: &str) {
    eprintln!("[queue] {reason}");
    let state = app.state::<AppState>();
    if let Ok(mut playing) = state.playing.lock() {
        *playing = false;
    }
    desktop::tray::refresh(app);
}

/// 切歌成功后更新队列索引与对外状态，并刷新托盘菜单。
///
/// `counts_as_track_change`：单曲循环的重播不算「换了一首」（渲染层的
/// `handleSongChange` 也只在 `_nextPlay` 里调用），否则「播放 N 首后关闭」会被重播
/// 提前消耗掉。
fn commit(app: AppHandle, index: usize, song: Value, counts_as_track_change: bool) {
    if let Ok(mut slot) = queue_state().lock() {
        slot.index = index;
    }
    if counts_as_track_change {
        // 后台切到的歌补记进听歌历史（界面重建/下次启动时合并）。
        super::play_history::record(&app, &song);
    }
    let state = app.state::<AppState>();
    if let Ok(mut slot) = state.now_playing.lock() {
        *slot = Some(song);
    }
    if let Ok(mut playing) = state.playing.lock() {
        *playing = true;
    }
    // SMTC 线程每 400ms 轮询 now_playing，会自己把新歌带到系统媒体卡片上。
    desktop::tray::refresh(&app);
    if counts_as_track_change {
        // 「按歌曲数」定时：后台每次切歌递减，减到 0 暂停（与渲染层语义一致）。
        super::sleep_timer::on_background_track_changed(&app);
    }
}

/// 调本地 NCM API 解播放地址：`GET /song/url/v1?id=<id>&level=<level>[&cookie=...]`。
///
/// 用的是 `api_server` 已经覆盖过的那个路由（它会把 level 换算成 v0 接口的 br），
/// 与渲染层 `getMusicUrl` 走的是同一条链路。
fn resolve_song_url(
    api_port: u16,
    id: u64,
    level: &str,
    cookie: Option<&str>,
) -> Result<String, String> {
    let mut url = format!("http://127.0.0.1:{api_port}/song/url/v1?id={id}&level={level}");
    if let Some(cookie) = cookie {
        url.push_str("&cookie=");
        url.push_str(&urlencoding::encode(cookie));
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(RESOLVE_TIMEOUT)
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败: {err}"))?;
    let response = client.get(&url).send().map_err(|err| {
        format!(
            "请求本地 API 失败: {}",
            redact_url_secrets(&err.to_string())
        )
    })?;
    let body: Value = response
        .json()
        .map_err(|err| format!("解析本地 API 响应失败: {err}"))?;

    body.pointer("/data/0/url")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            let summary = serde_json::to_string(&body).unwrap_or_default();
            format!("接口没有返回播放地址: {}", truncate(&summary, 200))
        })
}

/// 日志里截断长 JSON，避免刷屏。
fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect::<String>() + "..."
}

/// 把字符串里 URL query 部分抹掉再进日志。
///
/// 后台解析播放地址时 cookie 是以 `&cookie=...` 拼进本地 API URL 的，而 reqwest 的错误
/// Display 会带上完整 URL —— 直接打印就等于把 `MUSIC_U` 写进日志/控制台。
fn redact_url_secrets(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('?') {
        result.push_str(&rest[..pos + 1]);
        rest = &rest[pos + 1..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '}'))
            .unwrap_or(rest.len());
        result.push_str("<redacted>");
        rest = &rest[end..];
    }
    result.push_str(rest);
    result
}

/// 当前队列 + 内核播放状态的快照。
///
/// 两个用途：
/// 1. 窗口重建时由 `main.rs` 注入到初始化脚本的 `__AMP_BOOTSTRAP__.queue` 里，
///    渲染层据此判断「Rust 侧已经切到哪首歌」，避免用 localStorage 旧歌覆盖内核；
/// 2. `queue:state` invoke 通道，用于排障与渲染层主动查询。
pub fn snapshot(app: &AppHandle) -> Value {
    let state = app.state::<AppState>();
    let now_playing = state.now_playing.lock().ok().and_then(|slot| slot.clone());
    let playing = state.playing.lock().map(|p| *p).unwrap_or(false);
    match queue_state().lock() {
        Ok(slot) => json!({
            "songs": &slot.songs,
            "index": slot.index,
            "mode": slot.mode,
            "isFm": slot.is_fm,
            "playing": playing,
            "nowPlaying": now_playing,
        }),
        Err(_) => json!({
            "songs": [],
            "index": 0,
            "playing": playing,
            "nowPlaying": now_playing,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advance_wraps_both_directions() {
        assert_eq!(advance(0, 3, 1), 1);
        assert_eq!(advance(2, 3, 1), 0);
        assert_eq!(advance(0, 3, -1), 2);
        assert_eq!(advance(1, 1, 1), 0);
        assert_eq!(advance(0, 0, 1), 0);
    }

    #[test]
    fn parse_payload_keeps_fields_and_clamps_index() {
        let payload = json!({
            "songs": [{ "id": 1, "name": "a" }, { "id": 2, "name": "b" }],
            "index": 9,
            "level": "lossless",
            "cookie": "MUSIC_U=xx",
        });
        let snapshot = parse_payload(&payload);
        assert_eq!(snapshot.songs.len(), 2);
        assert_eq!(snapshot.index, 1);
        assert_eq!(snapshot.level, "lossless");
        assert_eq!(snapshot.cookie.as_deref(), Some("MUSIC_U=xx"));
    }

    #[test]
    fn parse_payload_drops_empty_cookie_and_bad_songs() {
        let payload = json!({
            "songs": [{ "id": 1 }, "bad", 42],
            "index": 0,
            "level": "",
            "cookie": "   ",
        });
        let snapshot = parse_payload(&payload);
        assert_eq!(snapshot.songs.len(), 1);
        assert_eq!(snapshot.level, "");
        assert!(snapshot.cookie.is_none());
    }

    #[test]
    fn netease_id_accepts_number_and_numeric_string() {
        assert_eq!(netease_id(&json!({ "id": 123 })), Some(123));
        assert_eq!(netease_id(&json!({ "id": "456" })), Some(456));
        assert_eq!(
            netease_id(&json!({ "id": 1, "source": "netease" })),
            Some(1)
        );
        assert_eq!(netease_id(&json!({ "id": "local://a.mp3" })), None);
        assert_eq!(netease_id(&json!({ "id": 1, "source": "kuwo" })), None);
        assert_eq!(netease_id(&json!({ "id": null })), None);
    }

    #[test]
    fn background_queue_resolves_local_files_before_netease_ids() {
        let local_url = r"local:///C:\Music\现场 录音.wav";
        let file_url = "file:///C:/Music/a%20b.flac";
        let snapshot = parse_payload(&json!({
            "songs": [
                { "id": "a986bcd2", "source": "netease", "playMusicUrl": local_url },
                { "id": "12345678", "source": "netease", "playMusicUrl": file_url },
                { "id": "a986bcde", "source": "netease", "playMusicUrl": "https://example.com/expired" }
            ]
        }));
        let resolve =
            |index: usize| resolve_queue_song_url(&snapshot.songs[index], 0, "higher", None, None);
        assert_eq!(resolve(0).unwrap(), local_url);
        assert_eq!(resolve(1).unwrap(), file_url);
        assert!(resolve(2).is_err());
    }

    /// 后台播完的判定表：覆盖单曲循环、私人 FM、顺序播放末首停止、
    /// 随机/心动顺序推进、单曲队列与空队列，语义与渲染层 MusicHook / nextPlay 一致。
    #[test]
    fn next_action_matches_renderer_end_semantics() {
        // 单曲循环优先于一切（渲染层先判 mode==1，再判 FM）。
        assert_eq!(next_action(1, 0, 5, false), NextAction::Replay);
        assert_eq!(next_action(1, 0, 5, true), NextAction::Replay);
        // 私人 FM 优先于列表模式：队列只有 1 首也要继续取歌，不能重播同一首。
        assert_eq!(next_action(0, 0, 5, true), NextAction::FetchFm);
        assert_eq!(next_action(2, 3, 5, true), NextAction::FetchFm);
        // 顺序播放（0）：中间推进，最后一首停止（与渲染层 nextPlay 一致）。
        assert_eq!(next_action(0, 0, 3, false), NextAction::Step);
        assert_eq!(next_action(0, 1, 3, false), NextAction::Step);
        assert_eq!(next_action(0, 2, 3, false), NextAction::Stop);
        // 随机（2）与心动（3）：列表已由渲染层洗牌/排序，后台顺着往后走，末首回绕。
        assert_eq!(next_action(2, 2, 3, false), NextAction::Step);
        assert_eq!(next_action(3, 2, 3, false), NextAction::Step);
        // 单曲队列：随机/心动按列表循环重播；顺序播放只有一首时按「末首」停止。
        assert_eq!(next_action(2, 0, 1, false), NextAction::Replay);
        assert_eq!(next_action(3, 0, 1, false), NextAction::Replay);
        assert_eq!(next_action(0, 0, 1, false), NextAction::Stop);
        // 空队列：停。
        assert_eq!(next_action(0, 0, 0, false), NextAction::Stop);
        assert_eq!(next_action(0, 0, 0, true), NextAction::Stop);
    }

    /// queue:sync 新增字段：老快照缺字段要按 mode=0、isFm=false 兜底，脏模式值不能带进决策。
    /// 顺带覆盖 FM 原始歌曲的字段归一化（ar/al 与 artists/album 两套写法）。
    #[test]
    fn parse_payload_falls_back_on_mode_and_fm_fields() {
        let old = json!({ "songs": [{ "id": 1 }], "index": 0, "level": "higher" });
        let snapshot = parse_payload(&old);
        assert_eq!(snapshot.mode, 0);
        assert!(!snapshot.is_fm);

        let payload = json!({ "songs": [{ "id": 1 }], "index": 0, "mode": 3, "isFm": true });
        let snapshot = parse_payload(&payload);
        assert_eq!(snapshot.mode, 3);
        assert!(snapshot.is_fm);

        // 未知模式按列表循环兜底，不能让一个脏值把后台连播卡住。
        let payload = json!({ "songs": [{ "id": 1 }], "mode": 9 });
        assert_eq!(parse_payload(&payload).mode, 0);

        // FM 原始对象两种字段名都要认；picUrl 能从 album 里兜底取到。
        let raw = json!({
            "id": 42,
            "name": "fm",
            "artists": [{ "name": "a" }],
            "album": { "name": "b", "picUrl": "https://p" },
            "dt": 1000
        });
        let song = normalize_fm_song(&raw).expect("应能整理出歌曲");
        assert_eq!(netease_id(&song), Some(42));
        assert_eq!(
            song.pointer("/ar/0/name").and_then(Value::as_str),
            Some("a")
        );
        assert_eq!(song.pointer("/al/name").and_then(Value::as_str), Some("b"));
        assert_eq!(
            song.get("picUrl").and_then(Value::as_str),
            Some("https://p")
        );
        assert_eq!(song.get("source").and_then(Value::as_str), Some("netease"));

        let raw = json!({ "id": "43", "ar": [{ "name": "c" }], "al": { "name": "d" } });
        let song = normalize_fm_song(&raw).expect("应能整理出歌曲");
        assert_eq!(
            song.pointer("/ar/0/name").and_then(Value::as_str),
            Some("c")
        );
        assert!(normalize_fm_song(&json!({ "name": "no id" })).is_none());
    }

    /// cookie 拼在 URL query 里时，错误信息进日志前必须把 query 抹掉。
    #[test]
    fn redact_url_secrets_strips_query() {
        let raw = "error sending request for url (http://127.0.0.1:30489/song/url/v1?id=1&cookie=MUSIC_U%3Dabc): timed out";
        let redacted = redact_url_secrets(raw);
        assert!(!redacted.contains("MUSIC_U"), "cookie 没被抹掉: {redacted}");
        assert!(redacted.contains("<redacted>"));
        assert!(redacted.contains("timed out"));
    }

    /// 镜像地址只在未过期时可用：过期/没有过期时间/非 http(s) 都要回落到重新解析。
    #[test]
    fn reusable_play_url_requires_unexpired_http_link() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间异常")
            .as_millis() as i64;

        let fresh = json!({ "playMusicUrl": "https://cdn/x.mp3", "expiredAt": now + 60_000 });
        assert_eq!(
            reusable_play_url(&fresh).as_deref(),
            Some("https://cdn/x.mp3")
        );

        let expired = json!({ "playMusicUrl": "https://cdn/x.mp3", "expiredAt": now - 1 });
        assert!(reusable_play_url(&expired).is_none());

        let no_expiry = json!({ "playMusicUrl": "https://cdn/x.mp3" });
        assert!(reusable_play_url(&no_expiry).is_none());

        let local = json!({ "playMusicUrl": "local:///C:/a.mp3", "expiredAt": now + 1 });
        assert!(reusable_play_url(&local).is_none());
    }
}
