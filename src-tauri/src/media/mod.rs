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

use std::path::{Path, PathBuf};

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::AppState;

pub mod cache;
pub mod download;
pub mod local;
pub mod paths;
pub mod permissions;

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
                match file_operation_target(app, path) {
                    // 校验通过后仍把原始字符串交给 explorer：它不认 `\\?\` 前缀。
                    Ok(_) => paths::open_path(Path::new(path)),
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

fn file_operation_target(app: &AppHandle, path: &str) -> Result<PathBuf, String> {
    permissions::ensure(app, Path::new(path))
        .or_else(|err| download::recorded_download_file(app, path).ok_or(err))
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
    state.mutate_config(|config| {
        let Some(set) = config.get_mut("set").and_then(Value::as_object_mut) else {
            return;
        };
        let entry = set
            .entry("localMusicDirs".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(list) = entry.as_array_mut() else {
            return;
        };
        if !list.iter().any(|item| item.as_str() == Some(dir)) {
            list.push(Value::String(dir.to_string()));
        }
    });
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
                .and_then(|path| file_operation_target(app, path).ok())
                .is_some_and(|resolved| resolved.exists());
            Value::Bool(exists)
        }
        "select-directory" => paths::select_directory(app),
        "request-local-playback-access" => {
            let url = crate::ipc_util::str_at(args, 0).unwrap_or("");
            match permissions::request_playback_access(app, url) {
                Ok(granted) => serde_json::json!({ "granted": granted }),
                Err(error) => serde_json::json!({ "granted": false, "error": error }),
            }
        }
        "scan-local-music" | "scan-local-music-with-stats" => {
            let directory = crate::ipc_util::str_at(args, 0).unwrap_or("");
            if let Err(error) = permissions::ensure(app, Path::new(directory)) {
                return Some(serde_json::json!({"error": error}));
            }
            remember_library_dir(state, Some(directory));
            local::scan(args, channel == "scan-local-music-with-stats")
        }
        "parse-local-music-metadata" => {
            let paths = crate::ipc_util::at(args, 0).and_then(Value::as_array);
            if paths.map_or(true, |paths| {
                paths.iter().any(|path| {
                    path.as_str().map_or(true, |path| {
                        permissions::ensure(app, Path::new(path)).is_err()
                    })
                })
            }) {
                return Some(serde_json::json!({"error": "元数据路径未获授权"}));
            }
            local::parse_metadata(args)
        }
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
/// 下载记录由媒体层独立保存，避免占用主配置写锁。
pub(crate) fn media_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("media"))
        .unwrap_or_else(|_| std::env::temp_dir().join("auralis-media"))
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
