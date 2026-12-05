//! 后台收藏（托盘菜单 / 全局快捷键）。
//!
//! 收藏状态在渲染层（`favorite-store` 的 localStorage）里，还要调网易云 `/like`。
//! 界面被销毁/挂起后，`dispatch_action` 原来直接跳过这个动作，托盘「收藏」和快捷键
//! 都像没反应一样。
//!
//! 这里维护一份镜像：渲染层通过 `favorite:sync` 同步 `{ids, cookie}`；界面不在时
//! 由 Rust 翻转当前歌曲的收藏、调本地 API `/like`，并把变更登记到
//! `background-favorites.json`。界面重建/下次启动时用 `favorite:take-changes`
//! 取回这些变更，合并进渲染层收藏列表，避免被旧的 localStorage 覆盖。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::AppState;

/// `/like` 请求的超时（本地 API，正常几十毫秒）。
const API_TIMEOUT: Duration = Duration::from_secs(8);
/// 待合并变更的落盘文件名（放在应用数据目录）。
const PENDING_FILE: &str = "background-favorites.json";

#[derive(Default)]
struct FavoriteState {
    ids: HashSet<String>,
    cookie: Option<String>,
}

static STATE: OnceLock<Mutex<FavoriteState>> = OnceLock::new();
/// 待合并变更文件的读写锁：toggle 与「界面重建后取走」可能并发。
static FILE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn slot() -> &'static Mutex<FavoriteState> {
    STATE.get_or_init(|| Mutex::new(FavoriteState::default()))
}

fn file_lock() -> &'static Mutex<()> {
    FILE_LOCK.get_or_init(|| Mutex::new(()))
}

/// 渲染层 `favorite:sync` 的入口。
///
/// payload：`{ ids: Array<string|number>, cookie?: string }`。
pub fn handle_sync(payload: &Value) {
    let ids: HashSet<String> = payload
        .get("ids")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| match item {
                    Value::String(text) => Some(text.clone()),
                    Value::Number(number) => Some(number.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let cookie = payload
        .get("cookie")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string);
    if let Ok(mut state) = slot().lock() {
        state.ids = ids;
        state.cookie = cookie;
    }
}

/// 界面不在时翻转当前歌曲的收藏。
///
/// 只处理网易云数字 id：本地音乐的 id 是路径 hash、B 站是 `bvid--cid`，都没有
/// 可用的 `/like` 语义，跳过并留一行日志。
pub fn toggle(app: &AppHandle) {
    let state = app.state::<AppState>();
    let Some(song) = state.now_playing.lock().ok().and_then(|slot| slot.clone()) else {
        println!("[favorite] 当前没有歌曲，跳过收藏动作");
        return;
    };
    let source = song
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("netease");
    let Some(id) = numeric_id(&song) else {
        println!("[favorite] 当前歌曲没有网易云数字 id（source={source}），跳过收藏动作");
        return;
    };
    if source != "netease" {
        println!("[favorite] 当前歌曲来自 {source}，后台收藏只支持网易云曲目");
        return;
    }

    let (favorited, cookie) = {
        let Ok(mut state) = slot().lock() else {
            eprintln!("[favorite] 状态锁异常");
            return;
        };
        let favorited = if state.ids.remove(&id) {
            false
        } else {
            state.ids.insert(id.clone());
            true
        };
        (favorited, state.cookie.clone())
    };

    persist_change(app, &id, favorited);
    let name = song
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("当前歌曲");
    crate::ext::system::notify(
        app,
        if favorited {
            "已收藏"
        } else {
            "已取消收藏"
        },
        name,
    );
    println!(
        "[favorite] 界面不在，已{}《{name}》（id={id}）",
        if favorited { "收藏" } else { "取消收藏" }
    );

    if let Some(cookie) = cookie {
        let api_port = state.api_port;
        let spawned = std::thread::Builder::new()
            .name("amp-favorite-like".into())
            .spawn(move || call_like(api_port, &id, favorited, &cookie));
        if let Err(err) = spawned {
            eprintln!("[favorite] 收藏请求线程启动失败: {err}");
        }
    } else {
        println!("[favorite] 没有登录态，只记本地收藏，不调网易云接口");
    }
}

/// 取走界面不在期间产生的收藏变更；渲染层重建/启动时合并进本地列表。
pub fn take_changes(app: &AppHandle) -> Value {
    let Some(path) = pending_path(app) else {
        return json!([]);
    };
    let _held = file_lock().lock().ok();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if !text.trim().is_empty() {
        let _ = std::fs::remove_file(&path);
    }
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]))
}

/// 把一条变更登记进待合并文件（同 id 只留最后一次）。
fn persist_change(app: &AppHandle, id: &str, favorited: bool) {
    let Some(path) = pending_path(app) else {
        return;
    };
    let _held = file_lock().lock().ok();
    let mut changes: Vec<Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    changes.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
    changes.push(json!({ "id": id, "favorite": favorited }));
    if let Err(err) = crate::bootstrap::write_atomic(&path, &Value::Array(changes)) {
        eprintln!("[favorite] 变更落盘失败: {err}");
    }
}

fn pending_path(app: &AppHandle) -> Option<PathBuf> {
    let state = app.try_state::<AppState>()?;
    let dir = Path::new(&state.app_data_dir);
    if dir.as_os_str().is_empty() {
        return None;
    }
    Some(dir.join(PENDING_FILE))
}

fn numeric_id(song: &Value) -> Option<String> {
    match song.get("id")? {
        Value::Number(number) => number.as_u64().map(|value| value.to_string()),
        Value::String(text) if text.parse::<u64>().is_ok() => Some(text.clone()),
        _ => None,
    }
}

/// 调本地 API `/like?id=..&like=..&cookie=..`；失败只记日志，不打扰播放。
fn call_like(api_port: u16, id: &str, favorited: bool, cookie: &str) {
    if api_port == 0 {
        println!("[favorite] 本地 API 本次未启用，跳过云端同步");
        return;
    }
    let url = format!(
        "http://127.0.0.1:{api_port}/like?id={id}&like={favorited}&cookie={}",
        urlencoding::encode(cookie)
    );
    let client = match reqwest::blocking::Client::builder()
        .timeout(API_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            eprintln!("[favorite] 创建 HTTP 客户端失败: {err}");
            return;
        }
    };
    match client.get(&url).send() {
        Ok(response) => {
            let status = response.status();
            let body: Value = response.json().unwrap_or(Value::Null);
            let code = body.get("code").and_then(Value::as_i64).unwrap_or(0);
            if status.is_success() && code == 200 {
                println!("[favorite] 云端收藏状态已同步 id={id} favorite={favorited}");
            } else {
                eprintln!("[favorite] 云端收藏同步失败 id={id}（HTTP {status}, code={code}）");
            }
        }
        Err(err) => {
            // reqwest 的错误文本会带完整 URL（含 cookie），落日志前抹掉 query。
            eprintln!(
                "[favorite] 收藏请求失败: {}",
                redact_url_secrets(&err.to_string())
            );
        }
    }
}

/// 把字符串里 URL query 部分抹掉再进日志（cookie 在 query 里）。
fn redact_url_secrets(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('?') {
        result.push_str(&rest[..pos + 1]);
        rest = &rest[pos + 1..];
        let end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']' | '}'))
            .unwrap_or(rest.len());
        result.push_str("<redacted>");
        rest = &rest[end..];
    }
    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_id_accepts_number_and_numeric_string() {
        assert_eq!(numeric_id(&json!({ "id": 123 })), Some("123".to_string()));
        assert_eq!(numeric_id(&json!({ "id": "456" })), Some("456".to_string()));
        assert_eq!(numeric_id(&json!({ "id": "a986bcd2" })), None);
        assert_eq!(numeric_id(&json!({ "id": "bvid--123" })), None);
        assert_eq!(numeric_id(&json!({})), None);
    }

    /// 收藏请求失败时，错误文本里的 query（含 cookie）不能进日志。
    #[test]
    fn redact_strips_query_from_error_text() {
        let raw = "error sending request for url (http://127.0.0.1:30498/like?id=1&like=true&cookie=MUSIC_U%3Dabc): timed out";
        let redacted = redact_url_secrets(raw);
        assert!(!redacted.contains("MUSIC_U"), "cookie 没被抹掉: {redacted}");
        assert!(redacted.contains("<redacted>"));
        assert!(redacted.contains("timed out"));
    }
}
