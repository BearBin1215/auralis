//! 后台切歌的听歌历史补记。
//!
//! 听歌历史由渲染层 `playHistory.addMusic` 写入 localStorage；界面销毁后后台由 Rust
//! 推进队列，这条链路不在，导致「后台连播的歌在历史里凭空消失」，热力图/收听统计
//! 也少算。这里把后台切到的歌按顺序暂存成一个小文件，界面重建或下次启动时由
//! `background-history:take` 取走并合并进渲染层历史。

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::AppState;

/// 暂存文件（应用数据目录）；只保留最近这么多条，避免无限增长。
const FILE_NAME: &str = "background-plays.json";
const MAX_ENTRIES: usize = 200;

static IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
/// 上一次记下的歌曲 id：单曲循环重播同一首时不重复记（与渲染层行为一致）。
static LAST_ID: OnceLock<Mutex<String>> = OnceLock::new();

fn io_lock() -> &'static Mutex<()> {
    IO_LOCK.get_or_init(|| Mutex::new(()))
}

fn last_id() -> &'static Mutex<String> {
    LAST_ID.get_or_init(|| Mutex::new(String::new()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

fn store_path(app: &AppHandle) -> Option<PathBuf> {
    let state = app.try_state::<AppState>()?;
    let dir = std::path::Path::new(&state.app_data_dir);
    if dir.as_os_str().is_empty() {
        return None;
    }
    Some(dir.join(FILE_NAME))
}

/// 后台成功切到一首新歌时调用（由 queue 的 commit 调用）。
pub fn record(app: &AppHandle, song: &Value) {
    let Some(id) = song.get("id").map(|value| match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }) else {
        return;
    };
    if id.is_empty() {
        return;
    }
    {
        let Ok(mut last) = last_id().lock() else {
            return;
        };
        if *last == id {
            return;
        }
        *last = id;
    }

    let Some(path) = store_path(app) else {
        return;
    };
    let _held = io_lock().lock().ok();
    let mut entries: Vec<Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let mut entry = song.clone();
    if let Some(object) = entry.as_object_mut() {
        object.insert("backgroundPlayedAt".into(), json!(now_ms()));
    }
    entries.push(entry);
    if entries.len() > MAX_ENTRIES {
        let drain = entries.len() - MAX_ENTRIES;
        entries.drain(0..drain);
    }
    if let Err(err) = crate::bootstrap::write_atomic(&path, &Value::Array(entries)) {
        eprintln!("[history] 后台播放记录落盘失败: {err}");
    }
}

/// 取走后台期间的播放记录（界面重建/启动时调用），文件随即清空。
///
/// 返回按播放顺序排列的歌曲数组；渲染层逐条 `addMusic`（它会 unshift，最终最新的在前）。
pub fn take(app: &AppHandle) -> Value {
    let Some(path) = store_path(app) else {
        return json!([]);
    };
    let _held = io_lock().lock().ok();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if !text.trim().is_empty() {
        let _ = std::fs::remove_file(&path);
    }
    let entries: Vec<Value> = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let songs: Vec<Value> = entries
        .into_iter()
        .map(|mut item| {
            if let Some(object) = item.as_object_mut() {
                object.remove("backgroundPlayedAt");
            }
            item
        })
        .collect();
    Value::Array(songs)
}
