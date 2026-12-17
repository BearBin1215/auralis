//! 原生播放队列：界面被后台策略销毁后，托盘与系统媒体键的上一首/下一首仍然可用。
//!
//! 前台按钮、桌面控制与自然播完共用串行调度，生命周期独立于 WebView。
//! 页面同步列表与播放模式，原生直接读取音质/音源设置；切歌后页面读取原生快照。

use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::audio::source::{classify_source, SourceSpec};
use crate::audio::AudioEngine;

use crate::{desktop, AppState};

/// 单次切歌最多试几首（列表里可能有版权/需要解析音源的歌，取不到地址就跳过继续下一首）。
const MAX_ATTEMPTS: usize = 5;
const SAVED_QUEUE_KEY: &str = "playbackQueue";

/// 队列快照：字段与渲染层 `queue:sync` 的 payload 一一对应。
#[derive(Debug, Clone, Default)]
struct QueueSnapshot {
    /// 上游歌曲对象（裁剪掉歌词/封面色等大字段后原样保留 id/name/ar/al/source）。
    songs: Vec<Value>,
    /// 当前播放到第几首。
    index: usize,
    /// 播放模式（0 顺序播放 / 1 单曲循环 / 2 随机 / 3 心动），与 `playlist.playMode` 一致。
    mode: u8,
    /// 是否正在播私人 FM（`playerCore.isFmPlaying`）：队列只有 1 首，播完要再取一首。
    is_fm: bool,
    /// 系统打开文件后，等待页面接管新曲目，拒绝旧页面尚未完成的队列同步。
    awaiting_open_sync: bool,
    /// 已从磁盘恢复或接收过队列，空列表也应覆盖旧页面状态。
    initialized: bool,
}

/// 后台播完一首后要做什么。
///
/// 抽成纯函数是为了能单测：真实分支里混着 HTTP 取地址和音频内核调用，不好覆盖。
/// 优先级沿用上游播放模式：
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
/// 沿用上游播放模式：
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

/// 在创建主窗口前恢复队列；音频仍由页面按自动播放设置初始化。
pub fn restore(app: &AppHandle) {
    let config = app.state::<AppState>().config_copy();
    if let Ok(mut slot) = queue_state().lock() {
        *slot = load_saved_queue(&config);
    }
}

fn load_saved_queue(config: &Value) -> QueueSnapshot {
    config
        .get(SAVED_QUEUE_KEY)
        .filter(|saved| saved.get("songs").is_some_and(Value::is_array))
        .map(parse_payload)
        .unwrap_or_default()
}

fn saved_queue(queue: &QueueSnapshot) -> Value {
    let songs: Vec<Value> = queue
        .songs
        .iter()
        .map(|song| {
            let mut song = song.clone();
            let local_url = local_play_url(&song);
            if let Some(fields) = song.as_object_mut() {
                for key in [
                    "lyric",
                    "song",
                    "backgroundColor",
                    "primaryColor",
                    "expiredAt",
                ] {
                    fields.remove(key);
                }
                // 在线地址在冷启动时重新解析，本地文件地址需要保留。
                if local_url.is_none() {
                    fields.remove("playMusicUrl");
                }
            }
            song
        })
        .collect();
    json!({
        "songs": songs, "index": queue.index, "mode": queue.mode, "isFm": queue.is_fm,
    })
}

/// 调用时持有队列锁，保证后台切歌和页面同步按同一顺序写盘。
fn persist_queue(state: &AppState, queue: &QueueSnapshot) -> Result<(), String> {
    let saved = saved_queue(queue);
    if state.config_copy().get(SAVED_QUEUE_KEY) != Some(&saved) {
        state.try_mutate_config(|config| config[SAVED_QUEUE_KEY] = saved)?;
    }
    Ok(())
}

fn persist_played_queue(app: &AppHandle, queue: &QueueSnapshot) {
    if let Err(error) = persist_queue(&app.state::<AppState>(), queue) {
        eprintln!("[queue] 保存播放队列失败: {error}");
    }
}

/// 主窗口通过 `queue:sync` 同步队列。
///
/// payload 形状：`{ songs: [...], index: number, level: string,
/// mode?: number, isFm?: boolean }`。缺 `songs` 时按索引做轻量更新，沿用已有列表。
pub fn handle_sync(app: &AppHandle, payload: &Value) -> Result<(), String> {
    let mut slot = queue_state().lock().map_err(|_| "队列锁异常")?;
    apply_sync(&mut slot, payload);
    persist_queue(&app.state::<AppState>(), &slot)
}

fn apply_sync(slot: &mut QueueSnapshot, payload: &Value) {
    let current_id = slot
        .songs
        .get(slot.index)
        .and_then(|song| song.get("id"))
        .cloned();
    if slot.awaiting_open_sync && payload.get("currentSongId") != current_id.as_ref() {
        return;
    }
    let mut next = parse_payload(payload);
    if payload.get("songs").is_none() {
        next.songs = std::mem::take(&mut slot.songs);
        next.index = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        next.index = next.index.min(next.songs.len().saturating_sub(1));
    }
    if let Some(current) = payload.get("currentSongId") {
        if current_id.as_ref() != Some(current) {
            if let Some(id) = current_id.as_ref() {
                if let Some(index) = next
                    .songs
                    .iter()
                    .position(|song| song.get("id") == Some(id))
                {
                    next.index = index;
                }
            }
        }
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
    // 缺省为顺序播放；未知模式不进入循环/随机分支。
    let mode = match payload.get("mode").and_then(Value::as_u64) {
        Some(value) if value <= 3 => value as u8,
        _ => 0,
    };
    let is_fm = payload
        .get("isFm")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    QueueSnapshot {
        songs,
        index,
        mode,
        is_fm,
        awaiting_open_sync: false,
        initialized: true,
    }
}

/// 内核自然播完一首时调用（由 `audio::engine::set_end_hook` 注册）。
///
/// 回调运行在音频线程上，不能在这里等 pause/play 的回复，所以只把动作投递到后台队列线程。
/// 前台、销毁和挂起模式统一在原生线程推进，页面只接收完成后的快照。
pub fn handle_track_end(app: &AppHandle, revision: u64) {
    enqueue(app, QueueAction::End(revision));
}

fn run_end(app: &AppHandle, snapshot: &QueueSnapshot, generation: u64, revision: u64) {
    let Ok(commit_guard) = super::playback::lock() else {
        return;
    };
    if generation != super::playback::generation() {
        return;
    }
    if app
        .state::<Arc<AudioEngine>>()
        .status()
        .get("revision")
        .and_then(Value::as_u64)
        != Some(revision)
    {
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
            return;
        }
        NextAction::Replay => (QueueAction::Replay, "重播当前曲（单曲循环或单曲队列）"),
        NextAction::Step => (QueueAction::Relative(1), "播完顺序切下一首"),
        NextAction::FetchFm => (QueueAction::Fm, "私人 FM 继续取下一首"),
    };
    drop(commit_guard);
    println!("[queue] {log}");
    run_action(app, snapshot, action, generation);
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

/// 点播与队列切歌共用取址：本地/已下载 → 自定义 API → 指定音源 → 官方 → 有效旧地址 → 全局备用音源。
fn resolve_queue_song_url(song: &Value, app: &AppHandle, level: &str) -> Result<String, String> {
    if let Some(url) = local_play_url(song) {
        return Ok(url);
    }
    if let Some(id) = netease_id(song) {
        if let Some(path) = crate::media::download::downloaded_path(app, &json!([id])).as_str() {
            return Ok(format!("local:///{path}"));
        }
    }
    let config = app.state::<AppState>().config_copy();
    let settings = &config["set"];
    let per_song = song.get("enabledSources").and_then(Value::as_array);
    let names = |list: &Vec<Value>| {
        list.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let configured = settings
        .get("enabledMusicSources")
        .and_then(Value::as_array)
        .map(names)
        .unwrap_or_default();
    let global = configured.as_slice();
    let per_song_sources = per_song.map(names);
    let selected = per_song_sources.as_deref().unwrap_or(global);
    if global
        .iter()
        .chain(selected)
        .any(|source| source == "custom")
    {
        if let Some(url) = super::resolver::custom(settings, song, level) {
            return Ok(url);
        }
    }
    if per_song.is_some() {
        if let Some(url) = super::resolver::resolve_extensions(settings, song, level, selected) {
            return Ok(url);
        }
    }
    let last_error = if let Some(id) = netease_id(song) {
        match resolve_song_url(app, id, level) {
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
    if per_song.is_none() {
        if let Some(url) = super::resolver::resolve_extensions(settings, song, level, selected) {
            return Ok(url);
        }
    }
    Err(last_error)
}

pub fn note_played(app: &AppHandle, song: &Value) {
    if let Ok(mut queue) = queue_state().lock() {
        queue.initialized = true;
        queue.awaiting_open_sync = false;
        if let Some(index) = queue
            .songs
            .iter()
            .position(|entry| entry.get("id") == song.get("id"))
        {
            queue.index = index;
            queue.songs[index] = song.clone();
        } else {
            queue.songs = vec![song.clone()];
            queue.index = 0;
        }
        persist_played_queue(app, &queue);
    }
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
    End(u64),
}

static JOBS: OnceLock<std::sync::mpsc::Sender<(AppHandle, QueueAction, u64)>> = OnceLock::new();

fn enqueue(app: &AppHandle, action: QueueAction) {
    let jobs = JOBS.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(AppHandle, QueueAction, u64)>();
        std::thread::Builder::new()
            .name("auralis-queue".into())
            .spawn(move || {
                while let Ok((app, action, generation)) = rx.recv() {
                    if generation == super::playback::generation() {
                        let snapshot = queue_state()
                            .lock()
                            .map(|slot| slot.clone())
                            .unwrap_or_default();
                        run_action(&app, &snapshot, action, generation);
                    }
                }
            })
            .expect("原生队列线程启动失败");
        tx
    });
    if jobs
        .send((app.clone(), action, super::playback::generation()))
        .is_err()
    {
        eprintln!("[queue] 原生队列线程已退出");
    }
}

pub fn play_relative(app: &AppHandle, delta: i32) {
    enqueue(app, QueueAction::Relative(delta));
}

/// 从系统打开文件时替换队列并立即播放；提交前失败则保留原队列。
pub fn open_songs(app: &AppHandle, songs: Vec<Value>, generation: u64) -> Result<(), String> {
    let first = songs.first().ok_or("没有可打开的音频文件")?;
    let url = local_play_url(first).ok_or("音频文件地址无效")?;
    let _commit = super::playback::lock()?;
    if generation != super::playback::generation() {
        return Ok(());
    }
    app.state::<Arc<AudioEngine>>().play(&url, 0.0)?;
    let song = first.clone();
    {
        let mut slot = queue_state().lock().map_err(|_| "队列锁异常")?;
        *slot = QueueSnapshot {
            songs,
            awaiting_open_sync: true,
            initialized: true,
            ..QueueSnapshot::default()
        };
    }
    commit(app.clone(), 0, song, true);
    Ok(())
}

#[tauri::command]
pub async fn resolve_track(
    app: AppHandle,
    song: Value,
    level: Option<String>,
    sources: Option<Vec<String>>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let config = app.state::<AppState>().config_copy();
        let level = level
            .or_else(|| {
                config
                    .pointer("/set/musicQuality")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "higher".into());
        // 显式音源用于手动重解析：只尝试选中的扩展源，不能返回旧地址或官方地址。
        let url = if let Some(sources) = sources {
            let settings = &config["set"];
            sources
                .iter()
                .any(|source| source == "custom")
                .then(|| super::resolver::custom(settings, &song, &level))
                .flatten()
                .or_else(|| super::resolver::resolve_extensions(settings, &song, &level, &sources))
                .ok_or("指定音源未返回播放地址")?
        } else {
            resolve_queue_song_url(&song, &app, &level)?
        };
        Ok(json!({"url": url}))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 解析在锁外完成；播放提交与点播、停止和定时暂停共用一把锁。
fn play_resolved(
    app: &AppHandle,
    url: &str,
    candidate: (usize, Value),
    generation: u64,
    counts_as_track_change: bool,
    fm: bool,
) -> Result<(), String> {
    let (index, song) = candidate;
    let _commit = super::playback::lock()?;
    if generation != super::playback::generation() {
        return Ok(());
    }
    let engine = app
        .try_state::<Arc<AudioEngine>>()
        .ok_or("音频内核未初始化")?;
    engine.play(url, 0.0)?;
    if fm {
        replace_queue_with_single(&song);
    }
    let mut song = song;
    song["playMusicUrl"] = json!(url);
    commit(app.clone(), index, song, counts_as_track_change);
    Ok(())
}

fn run_action(app: &AppHandle, snapshot: &QueueSnapshot, action: QueueAction, generation: u64) {
    if let QueueAction::End(revision) = action {
        run_end(app, snapshot, generation, revision);
        return;
    }

    let config = app.state::<AppState>().config_copy();
    let level = config
        .pointer("/set/musicQuality")
        .and_then(Value::as_str)
        .unwrap_or("higher");
    if matches!(action, QueueAction::Fm)
        || (snapshot.is_fm && matches!(action, QueueAction::Relative(delta) if delta > 0))
    {
        let result = fetch_personal_fm(app)
            .and_then(|raw| normalize_fm_song(&raw).ok_or("私人 FM 返回的歌曲无效".into()))
            .and_then(|song| {
                let url = resolve_queue_song_url(&song, app, level)?;
                play_resolved(app, &url, (0, song), generation, true, true)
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
        if generation != super::playback::generation() {
            return;
        }
        if super::sleep_timer::blocks_playlist_end(
            app,
            snapshot.index,
            len,
            snapshot.mode,
            snapshot.is_fm,
        ) {
            return;
        }
        if snapshot.mode == 0 && snapshot.index >= len - 1 && !snapshot.is_fm {
            app.state::<Arc<AudioEngine>>().pause().ok();
            mark_stopped(app, "顺序播放已到末首");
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
        let result = resolve_queue_song_url(song, app, level).and_then(|url| {
            play_resolved(
                app,
                &url,
                (candidate, song.clone()),
                generation,
                !matches!(action, QueueAction::Replay) || candidate != snapshot.index,
                false,
            )
        });
        match result {
            Ok(_) => return,
            Err(error) => eprintln!("[queue] 后台切歌失败 index={candidate}: {error}"),
        }
    }
    if generation == super::playback::generation() {
        let status = app.state::<Arc<AudioEngine>>().status();
        if status.get("playing").and_then(Value::as_bool) != Some(true) {
            mark_stopped(app, "队列没有可播放的歌曲");
        }
    }
}

/// 通过原生会话取私人 FM 下一首：`GET /personal_fm`。
///
/// 路由确认：`ncm-api-rs` 把 `personal_fm` 列为特殊路由（build.rs 的 SPECIAL_ROUTES），
/// 注册路径是带下划线的 `/personal_fm`，不是 `/personal/fm`；上游对应 weapi 的
/// `/api/v1/radio/get`。返回结构：`{ code: 200, data: [歌曲对象...] }`，取 `data[0]`。
fn fetch_personal_fm(app: &AppHandle) -> Result<Value, String> {
    if crate::session::cookie(app).is_none() {
        return Err("未登录，私人 FM 需要登录态".into());
    }
    let body = crate::api_server::request_blocking(app, "/personal_fm", json!({}))?;
    // 业务错误也可能使用 HTTP 200（例如未登录时 code=301）。
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 200 {
        return Err(format!(
            "接口返回 code={code}: {}",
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
/// 只改 songs/index；mode/is_fm 必须保留，is_fm 留着 true，
/// 下一次播完才会继续取 FM。
fn replace_queue_with_single(song: &Value) {
    if let Ok(mut slot) = queue_state().lock() {
        slot.songs = vec![song.clone()];
        slot.index = 0;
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
        if let Some(entry) = slot.songs.get_mut(index) {
            *entry = song.clone();
        }
        persist_played_queue(&app, &slot);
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
    super::lyric::on_song_changed(&app);
    crate::ipc_util::emit_to(&app, crate::MAIN_LABEL, "queue:changed", snapshot(&app));
}

/// 通过原生会话取播放地址：`GET /song/url/v1?id=<id>&level=<level>`。
///
/// 用的是 `api_server` 已经覆盖过的那个路由（它会把 level 换算成 v0 接口的 br），
/// 与渲染层 `getMusicUrl` 走的是同一条链路。
fn resolve_song_url(app: &AppHandle, id: u64, level: &str) -> Result<String, String> {
    let body = crate::api_server::request_blocking(
        app,
        "/song/url/v1",
        json!({"id": id, "level": level}),
    )?;

    if body
        .pointer("/data/0/freeTrialInfo")
        .is_some_and(|value| !value.is_null())
    {
        return Err("官方接口只返回试听地址".into());
    }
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

/// 仅返回队列长度，不克隆歌曲列表；供远程状态等只需要数量的调用方使用。
pub fn length() -> usize {
    queue_state()
        .lock()
        .map(|slot| slot.songs.len())
        .unwrap_or(0)
}

/// 当前队列 + 内核播放状态的快照。
///
/// 两个用途：
/// 1. 窗口重建时由 `main.rs` 注入到初始化脚本的 `__AURALIS_BOOTSTRAP__.queue` 里，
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
            "initialized": slot.initialized,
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
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    #[test]
    fn persisted_background_queue_restores_latest_track_and_mode() {
        let path =
            std::env::temp_dir().join(format!("auralis-queue-restart-{}.json", std::process::id()));
        let state = AppState {
            config: Mutex::new(json!({"set": {"autoPlay": false}})),
            config_path: path.clone(),
            seen_unknown: Mutex::default(),
            now_playing: Mutex::default(),
            playing: Mutex::new(false),
            quitting: AtomicBool::new(false),
            mini_mode: AtomicBool::new(false),
            pre_mini: Mutex::default(),
            last_window_save: Mutex::new(Instant::now()),
            app_data_dir: String::new(),
        };
        let mut queue = parse_payload(&json!({
            "songs": [
                {"id": "a", "name": "A", "playMusicUrl": "local:///C:/Music/a.wav"},
                {"id": "b", "name": "B", "playMusicUrl": "https://example.com/b",
                 "expiredAt": 9999999999999u64, "lyric": {"large": true}, "enabledSources": ["custom"]}
            ], "index": 0, "mode": 2
        }));
        persist_queue(&state, &queue).unwrap();
        queue.index = advance(queue.index, queue.songs.len(), 1);
        persist_queue(&state, &queue).unwrap();
        // 页面仍停留在 A 时到达的轻量同步不能将磁盘上的 B 改回 A。
        apply_sync(
            &mut queue,
            &json!({"index": 0, "currentSongId": "a", "mode": 2}),
        );
        persist_queue(&state, &queue).unwrap();
        let read_saved =
            || -> Value { serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap() };
        let saved = read_saved();
        let restored = load_saved_queue(&saved);
        assert!(restored.initialized);
        assert!(!restored.awaiting_open_sync);
        assert_eq!(restored.songs[restored.index]["id"], "b");
        assert_eq!(restored.mode, 2);
        assert_eq!(restored.songs.len(), 2);
        assert_eq!(
            local_play_url(&restored.songs[0]).as_deref(),
            Some("local:///C:/Music/a.wav")
        );
        assert!(restored.songs[1].get("playMusicUrl").is_none());
        assert!(restored.songs[1].get("lyric").is_none());
        assert_eq!(restored.songs[1]["enabledSources"], json!(["custom"]));
        assert_eq!(saved["set"]["autoPlay"], false);

        let fm = parse_payload(&json!({"songs": [{"id": "fm-next"}], "isFm": true}));
        persist_queue(&state, &fm).unwrap();
        let restored = load_saved_queue(&read_saved());
        assert!(restored.is_fm);
        assert_eq!(restored.songs[0]["id"], "fm-next");

        persist_queue(&state, &parse_payload(&json!({"songs": []}))).unwrap();
        let restored = load_saved_queue(&read_saved());
        assert!(restored.initialized);
        assert!(restored.songs.is_empty());
        assert!(!load_saved_queue(&json!({})).initialized);
        assert!(!load_saved_queue(&json!({"playbackQueue": {"songs": null}})).initialized);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn external_open_queue_survives_old_renderer_sync_until_new_song_is_adopted() {
        let mut queue = QueueSnapshot {
            songs: vec![json!({"id":"opened"})],
            awaiting_open_sync: true,
            ..QueueSnapshot::default()
        };
        apply_sync(
            &mut queue,
            &json!({"songs":[{"id":"old"}],"currentSongId":"old"}),
        );
        assert_eq!(queue.songs[0]["id"], "opened");
        apply_sync(
            &mut queue,
            &json!({"songs":[{"id":"opened"}],"currentSongId":"opened"}),
        );
        assert!(!queue.awaiting_open_sync);
        apply_sync(
            &mut queue,
            &json!({"songs":[{"id":"next"}],"currentSongId":"next"}),
        );
        assert_eq!(queue.songs[0]["id"], "next");
    }

    #[test]
    fn lightweight_sync_cannot_rewind_native_index_after_a_skip() {
        let mut snapshot = parse_payload(&json!({"songs":[{"id":"a"},{"id":"b"}],"index":1}));
        apply_sync(
            &mut snapshot,
            &json!({"index":0,"currentSongId":"a","mode":2}),
        );
        assert_eq!(snapshot.index, 1);
        assert_eq!(snapshot.mode, 2);
        assert_eq!(snapshot.songs.len(), 2);
    }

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
        });
        let snapshot = parse_payload(&payload);
        assert_eq!(snapshot.songs.len(), 2);
        assert_eq!(snapshot.index, 1);
    }

    #[test]
    fn parse_payload_drops_bad_songs() {
        let payload = json!({
            "songs": [{ "id": 1 }, "bad", 42],
            "index": 0,
            "level": "",
        });
        let snapshot = parse_payload(&payload);
        assert_eq!(snapshot.songs.len(), 1);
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
    fn local_play_url_accepts_file_protocols_only() {
        let local_url = r"local:///C:\Music\现场 录音.wav";
        let file_url = "file:///C:/Music/a%20b.flac";
        let snapshot = parse_payload(&json!({
            "songs": [
                { "id": "a986bcd2", "source": "netease", "playMusicUrl": local_url },
                { "id": "12345678", "source": "netease", "playMusicUrl": file_url },
                { "id": "a986bcde", "source": "netease", "playMusicUrl": "https://example.com/expired" }
            ]
        }));
        assert_eq!(
            local_play_url(&snapshot.songs[0]).as_deref(),
            Some(local_url)
        );
        assert_eq!(
            local_play_url(&snapshot.songs[1]).as_deref(),
            Some(file_url)
        );
        assert!(local_play_url(&snapshot.songs[2]).is_none());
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
