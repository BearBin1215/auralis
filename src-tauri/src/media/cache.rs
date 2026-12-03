//! 磁盘缓存：配置解析、占用统计、LRU/FIFO 清理、歌词缓存读写、切换缓存目录。
//!
//! 本轮范围（M6）是「配置 / 统计 / 清理 + 歌词缓存」：
//! - 歌词缓存是实打实有用的（`usePlayerHooks.loadLrc` 先查 `get-cached-lyric`，未命中才走网络）；
//! - 音频文件的磁盘缓存命中留到后续里程碑，所以 `musicEntries` 保留（形状与上游
//!   `disk-cache` store 一致）但这轮不写入，`resolve-cached-music-url` 原样返回在线地址。
//!
//! 缓存索引落在 `<app_data>/media/disk-cache.json`，字段名与上游 electron-store 的
//! `disk-cache` 一致（`musicEntries` / `lyricEntries`），方便以后接缓存命中时对照。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::{config_bool, config_snapshot, config_str, config_u64, media_dir, paths};
use crate::{ipc_util, AppState};

/// 缓存索引文件名。
const STORE_FILE: &str = "disk-cache.json";
/// 缓存根目录下的子目录名，与上游一致。
const MUSIC_DIR: &str = "music";
const LYRIC_DIR: &str = "lyrics";
const DEFAULT_MAX_SIZE_MB: u64 = 4096;
const MIN_CACHE_SIZE_MB: u64 = 256;
const MAX_CACHE_SIZE_MB: u64 = 102_400;
const DEFAULT_POLICY: &str = "lru";

/// 缓存索引的读改写串行执行（多个 IPC 调用可能同时改它）。
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// 单条缓存记录，字段名与上游 `MusicCacheEntry` / `LyricCacheEntry` 对齐。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheEntry {
    key: String,
    #[serde(default)]
    song_id: i64,
    file_path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    last_access_at: u64,
}

/// 缓存索引。
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CacheStore {
    music_entries: BTreeMap<String, CacheEntry>,
    lyric_entries: BTreeMap<String, CacheEntry>,
}

/// 解析后的缓存配置。
struct CacheConfig {
    enabled: bool,
    directory: PathBuf,
    max_size_mb: u64,
    cleanup_policy: String,
}

/// 启动时建好缓存目录（配置里换过目录也按新目录建）。
pub fn init(app: &AppHandle) {
    let config = cache_config(app);
    if let Err(err) = ensure_dirs(&config.directory) {
        eprintln!("[cache] 缓存目录初始化失败: {err}");
    }
}

fn cache_config(app: &AppHandle) -> CacheConfig {
    let config = config_snapshot(app);
    let enabled = config_bool(&config, "enableDiskCache", true);
    let directory = paths::cache_root_dir(app, &config);
    let raw_size = config_u64(&config, "diskCacheMaxSizeMB", DEFAULT_MAX_SIZE_MB);
    let cleanup_policy = match config_str(&config, "diskCacheCleanupPolicy").as_deref() {
        Some("fifo") => "fifo".to_string(),
        _ => DEFAULT_POLICY.to_string(),
    };

    CacheConfig {
        enabled,
        directory,
        max_size_mb: clamp_max_size(raw_size),
        cleanup_policy,
    }
}

/// 上限值收敛到上游的范围，避免配置里写了 0 或天文数字。
fn clamp_max_size(raw: u64) -> u64 {
    raw.clamp(MIN_CACHE_SIZE_MB, MAX_CACHE_SIZE_MB)
}

fn ensure_dirs(root: &Path) -> Result<(), String> {
    paths::ensure_dir(root)?;
    paths::ensure_dir(&root.join(MUSIC_DIR))?;
    paths::ensure_dir(&root.join(LYRIC_DIR))
}

fn store_path(app: &AppHandle) -> PathBuf {
    media_dir(app).join(STORE_FILE)
}

fn load_store(app: &AppHandle) -> CacheStore {
    let path = store_path(app);
    let Ok(text) = fs::read_to_string(&path) else {
        return CacheStore::default();
    };
    match serde_json::from_str(&text) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("[cache] 缓存索引解析失败，按空索引处理: {err}");
            CacheStore::default()
        }
    }
}

fn save_store(app: &AppHandle, store: &CacheStore) {
    let path = store_path(app);
    if let Some(parent) = path.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            eprintln!("[cache] 缓存索引目录创建失败: {err}");
            return;
        }
    }
    let text = match serde_json::to_string(store) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("[cache] 缓存索引序列化失败: {err}");
            return;
        }
    };
    let temp = path.with_extension("json.tmp");
    if let Err(err) = fs::write(&temp, text) {
        eprintln!("[cache] 缓存索引写入失败: {err}");
        return;
    }
    if let Err(err) = fs::rename(&temp, &path) {
        eprintln!("[cache] 缓存索引替换失败: {err}");
        let _ = fs::remove_file(&temp);
    }
}

fn store_lock() -> MutexGuard<'static, ()> {
    STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// 歌词缓存的文件名（也是索引里的 key），上游就是 `String(songId)`。
fn lyric_key(song_id: i64) -> String {
    song_id.to_string()
}

/// `cache-lyric`：把歌词对象写成 `<缓存目录>/lyrics/<id>.json`，并更新索引。
pub fn cache_lyric(app: &AppHandle, args: &Value) -> Value {
    let song_id = ipc_util::at(args, 0).and_then(Value::as_i64).unwrap_or(0);
    let lyric = ipc_util::at(args, 1).cloned().unwrap_or(Value::Null);
    if song_id <= 0 || lyric.is_null() {
        return Value::Bool(false);
    }

    let config = cache_config(app);
    if !config.enabled {
        return Value::Bool(false);
    }
    if let Err(err) = ensure_dirs(&config.directory) {
        eprintln!("[cache] 缓存目录不可用: {err}");
        return Value::Bool(false);
    }

    let key = lyric_key(song_id);
    let file_path = config.directory.join(LYRIC_DIR).join(format!("{key}.json"));
    let text = match serde_json::to_string(&lyric) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("[cache] 歌词序列化失败 song_id={song_id}: {err}");
            return Value::Bool(false);
        }
    };
    if let Err(err) = fs::write(&file_path, &text) {
        eprintln!("[cache] 歌词缓存写入失败: {err}");
        return Value::Bool(false);
    }

    let size = text.len() as u64;
    let now = now_ms();
    let _guard = store_lock();
    let mut store = load_store(app);
    let created_at = store
        .lyric_entries
        .get(&key)
        .map(|entry| entry.created_at)
        .unwrap_or(now);
    store.lyric_entries.insert(
        key.clone(),
        CacheEntry {
            key,
            song_id,
            file_path: file_path.to_string_lossy().to_string(),
            size,
            created_at,
            last_access_at: now,
        },
    );
    enforce_limit(&mut store, &config);
    save_store(app, &store);
    Value::Bool(true)
}

/// `get-cached-lyric`：命中就返回歌词对象并把访问时间推后，未命中返回 null。
pub fn get_cached_lyric(app: &AppHandle, args: &Value) -> Value {
    let song_id = ipc_util::at(args, 0).and_then(Value::as_i64).unwrap_or(0);
    if song_id <= 0 {
        return Value::Null;
    }

    let config = cache_config(app);
    if !config.enabled {
        return Value::Null;
    }

    let key = lyric_key(song_id);
    let _guard = store_lock();
    let mut store = load_store(app);
    let Some(entry) = store.lyric_entries.get(&key).cloned() else {
        return Value::Null;
    };

    let path = PathBuf::from(&entry.file_path);
    let Ok(text) = fs::read_to_string(&path) else {
        // 文件被手动删掉了：把索引也清掉，避免每次播放都做一次失败的读盘。
        store.lyric_entries.remove(&key);
        save_store(app, &store);
        return Value::Null;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        store.lyric_entries.remove(&key);
        let _ = fs::remove_file(&path);
        save_store(app, &store);
        return Value::Null;
    };

    if let Some(entry) = store.lyric_entries.get_mut(&key) {
        entry.last_access_at = now_ms();
    }
    save_store(app, &store);
    value
}

/// `resolve-cached-music-url`：本轮不做音频缓存命中，原样返回在线地址。
///
/// 返回形状要跟上游一致（`{url, cached, queued}`），否则 `usePlayerHooks` 里
/// `result?.url` 拿不到值会退回原地址，多绕一圈。
pub fn resolve_cached_music_url(args: &Value) -> Value {
    let payload = ipc_util::at(args, 0).cloned().unwrap_or(Value::Null);
    let url = payload
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // 本地 / 文件地址本来就在盘上，与上游一样按「已命中」处理。
    if url.starts_with("local://") || url.starts_with("file://") {
        return json!({ "url": url, "cached": true, "queued": false });
    }
    json!({ "url": url, "cached": false, "queued": false })
}

/// `get-disk-cache-stats`：占用统计。
pub fn stats(app: &AppHandle) -> Value {
    let config = cache_config(app);
    let mut store = load_store(app);
    prune_missing(&mut store);

    let music_size: u64 = store.music_entries.values().map(|entry| entry.size).sum();
    let lyric_size: u64 = store.lyric_entries.values().map(|entry| entry.size).sum();
    let total_size = music_size + lyric_size;
    let limit = config.max_size_mb.saturating_mul(1024 * 1024);
    let usage = if limit > 0 {
        ((total_size as f64) / (limit as f64)).min(1.0)
    } else {
        0.0
    };

    json!({
        "enabled": config.enabled,
        "directory": config.directory.to_string_lossy().to_string(),
        "maxSizeMB": config.max_size_mb,
        "cleanupPolicy": config.cleanup_policy.clone(),
        "totalSizeBytes": total_size,
        "musicSizeBytes": music_size,
        "lyricSizeBytes": lyric_size,
        "totalFiles": store.music_entries.len() + store.lyric_entries.len(),
        "musicFiles": store.music_entries.len(),
        "lyricFiles": store.lyric_entries.len(),
        "usage": usage,
    })
}

/// `clear-disk-cache`：按 scope（all / music / lyrics）删文件 + 清索引。
pub fn clear_disk_cache(app: &AppHandle, args: &Value) -> Value {
    let scope = match ipc_util::str_at(args, 0) {
        Some("music") => "music",
        Some("lyrics") => "lyrics",
        _ => "all",
    };
    let config = cache_config(app);

    let _guard = store_lock();
    let mut store = load_store(app);
    if scope == "all" || scope == "music" {
        clear_entries(&mut store.music_entries);
    }
    if scope == "all" || scope == "lyrics" {
        clear_entries(&mut store.lyric_entries);
    }
    save_store(app, &store);

    if scope != "lyrics" {
        remove_empty_dir(&config.directory.join(MUSIC_DIR));
    }
    if scope != "music" {
        remove_empty_dir(&config.directory.join(LYRIC_DIR));
    }
    Value::Bool(true)
}

/// `clear-lyrics-cache`：只清歌词缓存。
pub fn clear_lyrics_cache(app: &AppHandle) -> Value {
    clear_disk_cache(app, &json!(["lyrics"]))
}

/// `clear-audio-cache`（send 通道）。
///
/// Rust 内核直接走 HTTP 流播放，没有上游那层临时音频目录；这里只清理历史版本
/// 可能留下的 `AudioCache` 目录里的 mp3/m4a，行为与上游保持一致（清掉即返回）。
pub fn clear_audio_cache(app: &AppHandle) -> bool {
    let Ok(data_dir) = app.path().app_data_dir() else {
        return true;
    };
    let dir = data_dir.join("AudioCache");
    let Ok(entries) = fs::read_dir(&dir) else {
        return true;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if extension == "mp3" || extension == "m4a" {
            remove_file_quietly(&path);
        }
    }
    true
}

/// `switch-disk-cache-directory`：换缓存目录，按 action 决定迁移 / 销毁 / 保留旧文件。
pub fn switch_directory(app: &AppHandle, state: &AppState, args: &Value) -> Value {
    let payload = ipc_util::at(args, 0).cloned().unwrap_or(Value::Null);
    let directory = payload
        .get("directory")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let action = match payload.get("action").and_then(Value::as_str) {
        Some("migrate") => "migrate",
        Some("destroy") => "destroy",
        _ => "keep",
    };

    let current = cache_config(app);
    if directory.is_empty() {
        return switch_result(false, &current, 0, 0);
    }
    let target = PathBuf::from(&directory);
    if target == current.directory {
        return switch_result(true, &current, 0, 0);
    }
    if let Err(err) = ensure_dirs(&target) {
        eprintln!("[cache] 目标缓存目录不可用: {err}");
        return switch_result(false, &current, 0, 0);
    }

    let mut migrated = 0u64;
    let mut destroyed = 0u64;
    {
        let _guard = store_lock();
        let mut store = load_store(app);
        if action == "migrate" {
            migrated += migrate_entries(&mut store.music_entries, &target.join(MUSIC_DIR));
            migrated += migrate_entries(&mut store.lyric_entries, &target.join(LYRIC_DIR));
        } else if action == "destroy" {
            destroyed += clear_entries(&mut store.music_entries);
            destroyed += clear_entries(&mut store.lyric_entries);
        }
        save_store(app, &store);
    }

    // 写回配置：渲染层的缓存设置页读的就是这几个键。
    let target_string = target.to_string_lossy().to_string();
    state.mutate_config(|config| {
        if let Some(set) = config.get_mut("set").and_then(Value::as_object_mut) {
            set.insert("diskCacheDir".to_string(), json!(target_string));
        }
    });

    if action == "destroy" {
        remove_empty_dir(&current.directory.join(MUSIC_DIR));
        remove_empty_dir(&current.directory.join(LYRIC_DIR));
        remove_empty_dir(&current.directory);
    }

    let updated = cache_config(app);
    switch_result(true, &updated, migrated, destroyed)
}

fn switch_result(success: bool, config: &CacheConfig, migrated: u64, destroyed: u64) -> Value {
    json!({
        "success": success,
        "config": {
            "enabled": config.enabled,
            "directory": config.directory.to_string_lossy().to_string(),
            "maxSizeMB": config.max_size_mb,
            "cleanupPolicy": config.cleanup_policy.clone(),
        },
        "migratedFiles": migrated,
        "destroyedFiles": destroyed,
    })
}

/// 把索引里记录的缓存文件搬到新目录，返回成功搬走的数量。
///
/// 不判断「文件是否在旧目录下」：索引里的路径都是我们自己写的，
/// 直接「存在就搬、搬不动就跳过」更省事，也不会因为 Windows 路径大小写差异误判。
fn migrate_entries(entries: &mut BTreeMap<String, CacheEntry>, target_dir: &Path) -> u64 {
    if entries.is_empty() {
        return 0;
    }
    if let Err(err) = fs::create_dir_all(target_dir) {
        eprintln!("[cache] 迁移目标目录创建失败: {err}");
        return 0;
    }

    let mut moved = 0u64;
    for entry in entries.values_mut() {
        let source = PathBuf::from(&entry.file_path);
        if !source.exists() {
            continue;
        }
        let Some(file_name) = source.file_name() else {
            continue;
        };
        let target = target_dir.join(file_name);
        if move_file(&source, &target).is_ok() {
            entry.file_path = target.to_string_lossy().to_string();
            moved += 1;
        }
    }
    moved
}

fn move_file(source: &Path, target: &Path) -> std::io::Result<()> {
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            // 跨盘 rename 会被拒，退回「复制 + 删源」。
            fs::copy(source, target)?;
            fs::remove_file(source)
        }
    }
}

/// 清掉一份索引里的全部缓存文件，返回删除条数。
fn clear_entries(entries: &mut BTreeMap<String, CacheEntry>) -> u64 {
    let count = entries.len() as u64;
    for entry in entries.values() {
        remove_file_quietly(Path::new(&entry.file_path));
    }
    entries.clear();
    count
}

fn remove_file_quietly(path: &Path) {
    if path.exists() {
        if let Err(err) = fs::remove_file(path) {
            eprintln!("[cache] 删除缓存文件失败 {}: {err}", path.display());
        }
    }
}

fn remove_empty_dir(dir: &Path) {
    // 目录非空或权限不足时忽略：清缓存不该因为一个空目录判定失败。
    let _ = fs::remove_dir(dir);
}

/// 索引里的文件已经不在磁盘上，就从索引里摘掉（顺手纠正大小）。
fn prune_missing(store: &mut CacheStore) {
    store
        .music_entries
        .retain(|_, entry| Path::new(&entry.file_path).exists());
    store.lyric_entries.retain(|_, entry| {
        let path = Path::new(&entry.file_path);
        if !path.exists() {
            return false;
        }
        if let Ok(metadata) = fs::metadata(path) {
            entry.size = metadata.len();
        }
        true
    });
}

/// 超过上限时按策略淘汰，直到降回上限以内。
fn enforce_limit(store: &mut CacheStore, config: &CacheConfig) {
    let max_bytes = config.max_size_mb.saturating_mul(1024 * 1024);
    let removals = plan_evictions(
        &store.music_entries,
        &store.lyric_entries,
        max_bytes,
        &config.cleanup_policy,
    );

    for (kind, key) in removals {
        let entry = match kind {
            CacheKind::Music => store.music_entries.remove(&key),
            CacheKind::Lyrics => store.lyric_entries.remove(&key),
        };
        if let Some(entry) = entry {
            remove_file_quietly(Path::new(&entry.file_path));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheKind {
    Music,
    Lyrics,
}

/// 纯函数：算出要淘汰哪些条目（顺序即淘汰顺序）。
///
/// LRU 按最后访问时间、FIFO 按创建时间，都是「越旧越先走」；
/// 只在总量超上限时才动手，淘汰到刚好不超为止。
fn plan_evictions(
    music: &BTreeMap<String, CacheEntry>,
    lyrics: &BTreeMap<String, CacheEntry>,
    max_bytes: u64,
    policy: &str,
) -> Vec<(CacheKind, String)> {
    let mut items: Vec<(CacheKind, &str, u64, u64, u64)> = Vec::new();
    for (key, entry) in music {
        items.push((
            CacheKind::Music,
            key.as_str(),
            entry.size,
            entry.created_at,
            entry.last_access_at,
        ));
    }
    for (key, entry) in lyrics {
        items.push((
            CacheKind::Lyrics,
            key.as_str(),
            entry.size,
            entry.created_at,
            entry.last_access_at,
        ));
    }

    let total: u64 = items.iter().map(|item| item.2).sum();
    if total <= max_bytes {
        return Vec::new();
    }

    if policy == "fifo" {
        items.sort_by_key(|item| item.3);
    } else {
        items.sort_by_key(|item| item.4);
    }

    let mut remaining = total;
    let mut removals = Vec::new();
    for (kind, key, size, _, _) in items {
        if remaining <= max_bytes {
            break;
        }
        remaining = remaining.saturating_sub(size);
        removals.push((kind, key.to_string()));
    }
    removals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, size: u64, created_at: u64, last_access_at: u64) -> (String, CacheEntry) {
        (
            key.to_string(),
            CacheEntry {
                key: key.to_string(),
                song_id: key.parse().unwrap_or(0),
                file_path: format!(r"D:\cache\lyrics\{key}.json"),
                size,
                created_at,
                last_access_at,
            },
        )
    }

    #[test]
    fn lyric_key_is_song_id() {
        assert_eq!(lyric_key(12345), "12345");
        assert_eq!(lyric_key(0), "0");
    }

    #[test]
    fn max_size_is_clamped_to_sane_range() {
        assert_eq!(clamp_max_size(0), MIN_CACHE_SIZE_MB);
        assert_eq!(clamp_max_size(128), MIN_CACHE_SIZE_MB);
        assert_eq!(clamp_max_size(4096), 4096);
        assert_eq!(clamp_max_size(u64::MAX), MAX_CACHE_SIZE_MB);
    }

    #[test]
    fn no_eviction_when_under_limit() {
        let mut lyrics = BTreeMap::new();
        lyrics.insert("1".to_string(), entry("1", 100, 1, 1).1);
        assert!(plan_evictions(&BTreeMap::new(), &lyrics, 1000, "lru").is_empty());
    }

    #[test]
    fn lru_evicts_least_recently_used_first() {
        let mut lyrics = BTreeMap::new();
        lyrics.insert("old".to_string(), entry("old", 100, 1, 10).1);
        lyrics.insert("mid".to_string(), entry("mid", 100, 2, 20).1);
        lyrics.insert("new".to_string(), entry("new", 100, 3, 30).1);

        let removals = plan_evictions(&BTreeMap::new(), &lyrics, 200, "lru");
        assert_eq!(removals, vec![(CacheKind::Lyrics, "old".to_string())]);

        let removals = plan_evictions(&BTreeMap::new(), &lyrics, 100, "lru");
        assert_eq!(
            removals,
            vec![
                (CacheKind::Lyrics, "old".to_string()),
                (CacheKind::Lyrics, "mid".to_string())
            ]
        );
    }

    #[test]
    fn fifo_evicts_oldest_created_first() {
        let mut lyrics = BTreeMap::new();
        // 故意让「创建早的」最近被访问过：FIFO 仍然先淘汰它。
        lyrics.insert("old".to_string(), entry("old", 100, 1, 99).1);
        lyrics.insert("new".to_string(), entry("new", 100, 2, 1).1);

        let removals = plan_evictions(&BTreeMap::new(), &lyrics, 100, "fifo");
        assert_eq!(removals, vec![(CacheKind::Lyrics, "old".to_string())]);
    }

    #[test]
    fn eviction_covers_music_and_lyrics_together() {
        let mut music = BTreeMap::new();
        music.insert("m".to_string(), entry("m", 300, 1, 1).1);
        let mut lyrics = BTreeMap::new();
        lyrics.insert("l".to_string(), entry("l", 300, 2, 2).1);

        let removals = plan_evictions(&music, &lyrics, 300, "lru");
        assert_eq!(removals, vec![(CacheKind::Music, "m".to_string())]);
    }

    #[test]
    fn cache_entry_serializes_with_upstream_field_names() {
        let (_, value) = entry("42", 10, 1, 2);
        let json = serde_json::to_value(&value).unwrap();
        assert_eq!(
            json.get("filePath").and_then(Value::as_str),
            Some(r"D:\cache\lyrics\42.json")
        );
        assert_eq!(json.get("songId").and_then(Value::as_i64), Some(42));
        assert_eq!(json.get("createdAt").and_then(Value::as_u64), Some(1));
        assert_eq!(json.get("lastAccessAt").and_then(Value::as_u64), Some(2));

        let parsed: CacheEntry = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.key, "42");
        assert_eq!(parsed.size, 10);
    }

    #[test]
    fn cache_store_tolerates_missing_fields() {
        let store: CacheStore = serde_json::from_str("{}").unwrap();
        assert!(store.music_entries.is_empty());
        assert!(store.lyric_entries.is_empty());
    }
}
