//! 下载、本地曲库与磁盘缓存（M6）。
//!
//! 通道处理入口固定在 [`handle_send`] / [`handle_invoke`]，由 `main.rs` 的
//! `ipc_send` / `ipc_invoke` 兜底分支调用；子模块按功能拆分，只在本目录内新增文件。
//!
//! 分工：
//! - [`paths`]：下载目录 / 缓存目录解析、文件名清洗、打开目录、选目录；
//! - [`download`]：下载队列、流式下载、进度事件、歌词与封面落盘、已下载列表；
//! - [`local`]：本地曲库扫描与元数据解析（walkdir + lofty）；
//! - [`cache`]：磁盘缓存（音频命中/写盘、统计、LRU/FIFO 清理）与歌词缓存。
//!
//! 这里另外放了几个读配置的小工具：`AppState` 的配置锁只做「取一份快照」，
//! 各功能域拿到快照之后自己慢慢用，避免在下载线程里长时间持有锁。

use std::path::PathBuf;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::AppState;

pub mod cache;
pub mod download;
pub mod local;
pub mod paths;

/// 启动时初始化：拉起下载线程池、建好缓存目录。
pub fn init(app: &AppHandle) {
    download::init(app);
    cache::init(app);
}

/// 处理 `ipcRenderer.send` 类通道；返回 `true` 表示已处理。
pub fn handle_send(app: &AppHandle, state: &AppState, channel: &str, args: &Value) -> bool {
    match channel {
        "download-music" => download::handle_download_music(app, state, args),
        "open-directory" => {
            if let Some(path) = crate::ipc_util::str_at(args, 0).filter(|path| !path.is_empty()) {
                // 渲染层传来的路径不可信：只允许打开下载目录 / 缓存目录 / 应用数据目录里的路径。
                let config = config_snapshot(app);
                let roots = paths::allowed_roots(app, &config);
                match paths::ensure_within_roots(std::path::Path::new(path), &roots) {
                    // 校验通过后仍把原始字符串交给 explorer：它不认 `\\?\` 前缀。
                    Ok(_) => paths::open_path(std::path::Path::new(path)),
                    Err(err) => eprintln!("[media] 拒绝打开目录 {path}: {err}"),
                }
            }
            true
        }
        "clear-audio-cache" => cache::clear_audio_cache(app),
        "clear-downloads-history" => download::clear_history(app),
        _ => false,
    }
}

/// 记住用户选择扫描的本地曲库目录，写进 `set.localMusicDirs` 并落盘。
///
/// 文件类通道现在只认「允许的根目录」，本地曲库必须在里面，否则：
/// `check-file-exists` 对曲库文件返回 false → 渲染层把整个曲库当失效清空。
/// 目录由用户在系统选择框里挑出来，等于已授权；这里只做去重与持久化。
fn remember_library_dir(state: &AppState, dir: Option<&str>) {
    let Some(dir) = dir.map(str::trim).filter(|dir| !dir.is_empty()) else {
        return;
    };
    let changed = {
        let Ok(mut slot) = state.config.lock() else {
            return;
        };
        let Some(set) = slot.get_mut("set").and_then(Value::as_object_mut) else {
            return;
        };
        let entry = set
            .entry("localMusicDirs".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(list) = entry.as_array_mut() else {
            return;
        };
        if list.iter().any(|item| item.as_str() == Some(dir)) {
            false
        } else {
            list.push(Value::String(dir.to_string()));
            true
        }
    };
    if !changed {
        return;
    }
    let snapshot = state.config.lock().map(|config| config.clone()).ok();
    if let Some(snapshot) = snapshot {
        if let Err(err) = crate::bootstrap::write_atomic(&state.config_path, &snapshot) {
            eprintln!("[media] 记录曲库目录失败: {err}");
        }
    }
}

/// 处理 `ipcRenderer.invoke` 类通道；返回 `Some` 表示已处理。
pub fn handle_invoke(
    app: &AppHandle,
    state: &AppState,
    channel: &str,
    args: &Value,
) -> Option<Value> {
    let value = match channel {
        "get-downloads-path" => download::downloads_path(app, state),
        "get-downloading-tasks" => download::tasks_snapshot(),
        "get-downloaded-path" => download::downloaded_path(app, args),
        "get-downloaded-ids" => download::downloaded_ids(app),
        "get-downloaded-music" => download::downloaded_list(app),
        "delete-downloaded-music" => download::delete_downloaded(app, args),
        "clear-downloaded-music" => download::clear_downloaded(app),
        "check-file-exists" => {
            let exists = crate::ipc_util::str_at(args, 0)
                .map(|path| {
                    // 只回答「允许目录内是否存在」，目录外一律 false（不报错、不 panic）。
                    // 这里不写日志：本地曲库清理会逐条调用，拒绝时打日志会把日志刷满。
                    let config = config_snapshot(app);
                    let roots = paths::allowed_roots(app, &config);
                    match paths::ensure_within_roots(std::path::Path::new(path), &roots) {
                        Ok(resolved) => resolved.exists(),
                        Err(_) => false,
                    }
                })
                .unwrap_or(false);
            Value::Bool(exists)
        }
        "select-directory" => paths::select_directory(),
        "scan-local-music" => {
            remember_library_dir(state, crate::ipc_util::str_at(args, 0));
            local::scan(args, false)
        }
        "scan-local-music-with-stats" => {
            remember_library_dir(state, crate::ipc_util::str_at(args, 0));
            local::scan(args, true)
        }
        "parse-local-music-metadata" => local::parse_metadata(args),
        "save-lyric-file" => download::save_lyric_file(app, args),
        "cache-lyric" => cache::cache_lyric(app, args),
        "get-cached-lyric" => cache::get_cached_lyric(app, args),
        // 音频缓存命中状态与 songId 登记都在这个通道里做；返回的地址仍是原在线地址。
        "resolve-cached-music-url" => cache::resolve_cached_music_url(app, args),
        "get-disk-cache-stats" => cache::stats(app),
        "clear-disk-cache" => cache::clear_disk_cache(app, args),
        "clear-lyrics-cache" => cache::clear_lyrics_cache(app),
        "switch-disk-cache-directory" => cache::switch_directory(app, state, args),
        _ => return None,
    };
    Some(value)
}

/// 应用数据目录下本功能域自己的子目录（下载记录、缓存索引都放这里）。
///
/// 不去写 `config.json`：下载记录里带歌词对象，写进主配置会让每次读配置都变重，
/// 也让 `set-store-value` 的写盘和下载线程的写盘互相踩。
pub(crate) fn media_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("media"))
        .unwrap_or_else(|_| std::env::temp_dir().join("amp-media"))
}

/// 取配置的内存快照。拿不到就返回 `Null`，调用点按缺省值处理。
pub(crate) fn config_snapshot(app: &AppHandle) -> Value {
    app.try_state::<AppState>()
        .map(|state| state.config_copy())
        .unwrap_or(Value::Null)
}

/// 读配置里 `set.<key>` 的字符串，空串按「没配」处理。
pub(crate) fn config_str(config: &Value, key: &str) -> Option<String> {
    config
        .pointer(&format!("/set/{key}"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// 读配置里 `set.<key>` 的布尔值。
pub(crate) fn config_bool(config: &Value, key: &str, default: bool) -> bool {
    config
        .pointer(&format!("/set/{key}"))
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

/// 读配置里 `set.<key>` 的整数（负数按缺省值处理）。
pub(crate) fn config_u64(config: &Value, key: &str, default: u64) -> u64 {
    config
        .pointer(&format!("/set/{key}"))
        .and_then(Value::as_f64)
        .filter(|value| *value >= 0.0)
        .map(|value| value as u64)
        .unwrap_or(default)
}
