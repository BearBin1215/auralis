//! 后台队列镜像：界面被后台策略销毁后，托盘与系统媒体键的上一首/下一首仍然可用。
//!
//! 为什么需要它：上一首/下一首原本由渲染层 `playlist` store 处理，界面销毁后 WebView
//! 连 Vue 一起没了，没人接这两个动作。渲染层把「播放列表 + 当前索引 + 音质档位 + 登录
//! cookie」通过 `queue:sync` 同步到这里，Rust 侧就能自己解出下一首的播放地址并交给音频内核。
//!
//! 状态放在进程级静态变量里（不改 `AppState`）：队列是渲染层的镜像，跟窗口生命周期无关。
//! 界面重建后渲染层会立刻重新同步一次，覆盖旧快照。

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::audio::AudioEngine;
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
}

static QUEUE: OnceLock<Mutex<QueueSnapshot>> = OnceLock::new();

fn queue_state() -> &'static Mutex<QueueSnapshot> {
    QUEUE.get_or_init(|| Mutex::new(QueueSnapshot::default()))
}

/// 渲染层 `queue:sync` 的入口（由 `desktop::lyric::handle_send` 转进来）。
///
/// payload 形状：`{ songs: [...], index: number, level: string, cookie?: string }`。
pub fn handle_sync(payload: &Value) {
    let next = parse_payload(payload);
    let count = next.songs.len();
    let index = next.index;
    let Ok(mut slot) = queue_state().lock() else {
        eprintln!("[queue] 队列锁异常");
        return;
    };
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

    QueueSnapshot {
        songs,
        index,
        level,
        cookie,
    }
}

/// 内核自然播完一首时调用（由 `audio::engine::set_end_hook` 注册）。
///
/// 界面进程还在时什么都不做：渲染层收到 `audio:event` 的 `end` 自己会推进，这里再推就会跳两首。
/// 界面被后台策略销毁（默认 `destroy`）时，WebView 连同 Vue 一起没了，没人接 `end`，
/// 由这里按队列镜像往下播一首，保证托盘状态下能连续播放。
pub fn handle_track_end(app: &AppHandle) {
    if app.get_webview_window(crate::MAIN_LABEL).is_some() {
        return;
    }
    let len = queue_state()
        .lock()
        .map(|slot| slot.songs.len())
        .unwrap_or(0);
    if len == 0 {
        println!("[queue] 界面不在且队列为空，播完即停");
        return;
    }
    if len == 1 {
        println!("[queue] 界面不在，队列只有 1 首，播完即停");
        return;
    }
    println!("[queue] 界面不在，播完自动切下一首");
    play_relative(app, 1);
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

/// 从歌曲对象里取网易云数字 id。
///
/// 只有网易云的歌能用本地 NCM API 解析播放地址；本地音乐（`local://`）与其它音源
/// 需要渲染层的解析链路（扩展音源、本地文件），界面不在时先跳过。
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

/// 后台推进一首：`delta = 1` 下一首，`delta = -1` 上一首。
///
/// 解析播放地址是阻塞 HTTP，放到独立线程里做，避免卡住托盘菜单事件和 SMTC 回调线程。
pub fn play_relative(app: &AppHandle, delta: i32) {
    let snapshot = match queue_state().lock() {
        Ok(slot) => slot.clone(),
        Err(_) => {
            eprintln!("[queue] 队列锁异常");
            return;
        }
    };
    if snapshot.songs.is_empty() {
        println!("[queue] 队列为空，界面不在时跳过切歌");
        return;
    }

    let app = app.clone();
    std::thread::Builder::new()
        .name("amp-queue-next".into())
        .spawn(move || run_relative(app, snapshot, delta))
        .expect("队列切歌线程启动失败");
}

/// 线程体：从当前索引往后找第一首能解析出地址的网易云歌曲并播放。
fn run_relative(app: AppHandle, snapshot: QueueSnapshot, delta: i32) {
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        eprintln!("[queue] 音频内核未初始化，无法切歌");
        return;
    };
    let engine = engine.inner().clone();
    let api_port = app.state::<AppState>().api_port;
    let len = snapshot.songs.len();
    let level = if snapshot.level.is_empty() {
        "higher".to_string()
    } else {
        snapshot.level.clone()
    };

    for step in 1..=MAX_ATTEMPTS.min(len) {
        let candidate = advance(snapshot.index, len, delta.saturating_mul(step as i32));
        let song = &snapshot.songs[candidate];
        let Some(id) = netease_id(song) else {
            println!(
                "[queue] 第 {candidate} 首不是网易云可解析歌曲（source={:?}），跳过",
                song.get("source")
            );
            continue;
        };

        match resolve_song_url(api_port, id, &level, snapshot.cookie.as_deref()) {
            Ok(url) => match engine.play(&url, 0.0) {
                Ok(_) => {
                    commit(app.clone(), candidate, song.clone());
                    println!(
                        "[queue] 后台切歌成功 index={candidate} id={id} name={}",
                        song.get("name").and_then(Value::as_str).unwrap_or("")
                    );
                    return;
                }
                Err(err) => eprintln!("[queue] 内核播放失败 id={id}: {err}"),
            },
            Err(err) => eprintln!("[queue] 解析播放地址失败 id={id}: {err}"),
        }
    }
    println!("[queue] 尝试 {MAX_ATTEMPTS} 首都没能播放，放弃本次切歌");
}

/// 切歌成功后更新队列索引与对外状态，并刷新托盘菜单。
fn commit(app: AppHandle, index: usize, song: Value) {
    if let Ok(mut slot) = queue_state().lock() {
        slot.index = index;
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
