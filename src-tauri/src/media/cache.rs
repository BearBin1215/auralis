//! 磁盘缓存：配置解析、音频缓存命中与写入、占用统计、LRU/FIFO 清理、歌词缓存、切换缓存目录。
//!
//! 音频缓存的落盘位置与上游 Electron 版不同：上游靠渲染层把 blob 写进 userData/AudioCache，
//! 我们直接把「HTTP 流式读取」的字节写进缓存目录（见 `audio/http_stream.rs`）——解码链
//! 读一份、盘上留一份，下次播放同一首歌时 `audio/source.rs` 直接打开本地文件，不再建连接。
//!
//! 缓存 key 的稳定性是这里最关键的一点：网易云直链每次取址都带签名，`/20261203205635/<32 位
//! 随机段>/` 这两段每次都变。所以 key 不用完整 URL，而是取「稳定标记之后的路径」（`jdymusic/`
//! 或 `jd-musicrep-ts/` 之后的部分，同一首歌的不同音质是不同文件、路径也不同），再对这段
//! 材质做 SHA-1 十六进制。渲染层调用 `resolve-cached-music-url` 时会带上 songId，我们把它记在
//! 内存里，只有当路径本身看上去每次都会变（时间戳 / 随机十六进制段 / UUID）时才优先用 songId，
//! 避免「换音质后命中另一档缓存」。
//!
//! 缓存索引落在 `<app_data>/media/disk-cache.json`，字段名与上游 electron-store 的
//! `disk-cache` 一致（`musicEntries` / `lyricEntries`），方便对照。

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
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
/// 同时只允许一首歌在写缓存，避免多次重开同一首时互相覆盖。
const MAX_TRACKED_URLS: usize = 512;
/// 命中时刷新访问时间并回写索引的最小间隔；短时间内重复探测或播放不必反复写整份索引。
const ACCESS_TOUCH_INTERVAL_MS: u64 = 60_000;
/// 网易云直链的稳定分界标记；标记之前的路径段（时间戳、随机串）每次取址都会变。
const NETEASE_STABLE_MARKERS: [&str; 2] = ["/jd-musicrep-ts/", "/jdymusic/"];

/// 缓存索引的读改写串行执行（多个 IPC 调用、播放线程都可能同时改它）。
static STORE_LOCK: Mutex<()> = Mutex::new(());
/// 最近一次读写的索引副本，避免每次命中查询都重新读取并解析整份 `disk-cache.json`。
/// 只反映本进程的读写，外部直接修改磁盘索引不会被感知。
static STORE_MEMORY: Mutex<Option<(PathBuf, CacheStore)>> = Mutex::new(None);

/// 缓存「代次」：清理 / 迁移目录时加一。
///
/// 正在写缓存的播放线程在开始时记下当时的代次，收尾登记索引前再比一次；代次变了说明
/// 用户清过缓存或换过目录，这个文件不该再出现在新索引里（否则清理完过几秒又冒出来）。
static CACHE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 正在写缓存的 key 集合（同一首歌重开时避免两个写线程抢同一个 .part 文件）。
static ACTIVE_WRITES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 在线地址 -> songId 的临时记忆，来自渲染层的 `resolve-cached-music-url` 调用。
///
/// 只存最近 512 条：播放器一次就播一首，进程重启后重新登记即可，不值得落盘。
static URL_SONG_IDS: Mutex<Vec<(String, i64)>> = Mutex::new(Vec::new());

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
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CacheStore {
    music_entries: BTreeMap<String, CacheEntry>,
    lyric_entries: BTreeMap<String, CacheEntry>,
}

/// 解析后的缓存配置。
///
/// 把 store 路径一起装进来，是为了让「读索引 / 写索引」不依赖 `AppHandle`：
/// 播放内核与单测都能拿一份配置直接操作，不用为了测索引去搭一个 Tauri 应用。
#[derive(Clone)]
struct CacheConfig {
    enabled: bool,
    directory: PathBuf,
    store_path: PathBuf,
    max_size_mb: u64,
    cleanup_policy: String,
}

/// 启动时建好缓存目录（配置里换过目录也按新目录建），并清掉上次崩溃留下的半成品。
pub fn init(app: &AppHandle) {
    let config = cache_config(app);
    if let Err(err) = ensure_dirs(&config.directory) {
        eprintln!("[cache] 缓存目录初始化失败: {err}");
    }
    // `.part` 是写到一半的缓存文件：进程启动时不可能有正在写的，直接丢掉。
    cleanup_partials(&config.directory.join(MUSIC_DIR));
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
        store_path: media_dir(app).join(STORE_FILE),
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

/// 清掉目录里 `*.part` 半成品（只在启动时调用，此时没有播放线程在写）。
fn cleanup_partials(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("part") {
            remove_file_quietly(&path);
        }
    }
}

fn load_store(config: &CacheConfig) -> CacheStore {
    if let Ok(cache) = STORE_MEMORY.lock() {
        if let Some((path, store)) = cache.as_ref() {
            if *path == config.store_path {
                return store.clone();
            }
        }
    }
    let store = match fs::read_to_string(&config.store_path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(store) => store,
            Err(err) => {
                eprintln!("[cache] 缓存索引解析失败，按空索引处理: {err}");
                CacheStore::default()
            }
        },
        Err(_) => CacheStore::default(),
    };
    remember_store(config, &store);
    store
}

fn remember_store(config: &CacheConfig, store: &CacheStore) {
    if let Ok(mut cache) = STORE_MEMORY.lock() {
        *cache = Some((config.store_path.clone(), store.clone()));
    }
}

fn save_store(config: &CacheConfig, store: &CacheStore) {
    if let Some(parent) = config.store_path.parent() {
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
    let temp = config.store_path.with_extension("json.tmp");
    if let Err(err) = fs::write(&temp, text) {
        eprintln!("[cache] 缓存索引写入失败: {err}");
        return;
    }
    if let Err(err) = fs::rename(&temp, &config.store_path) {
        eprintln!("[cache] 缓存索引替换失败: {err}");
        let _ = fs::remove_file(&temp);
        return;
    }
    remember_store(config, store);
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

/// 访问时间超过节流间隔时才刷新并需要回写索引。
fn touch_entry(entry: &mut CacheEntry, now: u64) -> bool {
    if now.saturating_sub(entry.last_access_at) >= ACCESS_TOUCH_INTERVAL_MS {
        entry.last_access_at = now;
        true
    } else {
        false
    }
}

// ============================================================================
// 缓存 key：把带签名的在线地址归一成「同一首歌同一音质」的稳定标识
// ============================================================================

/// 从在线地址里拆出来的稳定标识。
struct UrlIdentity {
    /// 用于做哈希的材质（不含 scheme / 查询串里的签名）。
    text: String,
    /// 网易云直链：`text` 是稳定标记之后的路径，主机、时间戳、随机段都已剥掉。
    netease_tail: bool,
    /// 路径里是否带「每次取址都会变」的片段（14 位时间戳 / 32 位十六进制 / UUID）。
    volatile: bool,
}

/// 把在线地址归一成稳定标识。
fn url_identity(url: &str) -> UrlIdentity {
    let trimmed = url.trim();
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let (before_query, query) = without_fragment
        .split_once('?')
        .unwrap_or((without_fragment, ""));
    let after_scheme = before_query
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(before_query);
    let (authority, path) = match after_scheme.find('/') {
        Some(index) => (&after_scheme[..index], &after_scheme[index..]),
        None => (after_scheme, ""),
    };
    // 主机名大小写不敏感；`user@host` 写法只取 host 部分。
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .to_ascii_lowercase();

    for marker in NETEASE_STABLE_MARKERS {
        if let Some(index) = path.find(marker) {
            return UrlIdentity {
                text: path[index..].to_string(),
                netease_tail: true,
                volatile: false,
            };
        }
    }

    let mut text = format!("{host}{path}");
    // 少数老接口把歌曲身份放在查询串里（`/song/media/outer/url?id=123.mp3`）：
    // 这类路径对所有歌都一样，必须把 id 带上，否则不同歌会撞 key。
    for key in ["id", "songId", "songid", "song_id", "ids"] {
        if let Some(value) = query_param(query, key) {
            text.push('?');
            text.push_str(key);
            text.push('=');
            text.push_str(value);
            break;
        }
    }
    let volatile = has_volatile_segment(path);
    UrlIdentity {
        text,
        netease_tail: false,
        volatile,
    }
}

/// 取查询串里某个参数的值（参数名按 ASCII 大小写不敏感比较）。
fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        if name.eq_ignore_ascii_case(key) {
            Some(value)
        } else {
            None
        }
    })
}

/// 路径里是否有「每次取址都会变」的片段。
///
/// 命中时说明这个地址的路径本身不能当 key，只能退回 songId（前提是渲染层登记过）。
fn has_volatile_segment(path: &str) -> bool {
    path.split('/').any(|segment| {
        let segment = segment.split(['?', '#']).next().unwrap_or(segment);
        let timestamp = segment.len() == 14 && segment.bytes().all(|byte| byte.is_ascii_digit());
        let random_hex =
            segment.len() == 32 && segment.bytes().all(|byte| byte.is_ascii_hexdigit());
        timestamp || random_hex || is_uuid(segment)
    })
}

fn is_uuid(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// 稳定缓存 key：对归一化后的标识做 SHA-1 十六进制。
///
/// 规则（按优先级）：
/// 1. 网易云直链：只用 `jdymusic/` 或 `jd-musicrep-ts/` 之后的路径 —— 同一首歌、同一音质
///    每次取址都一样，换音质则是不同的文件、自然落在不同 key；
/// 2. 路径里带明显会变的片段且渲染层登记过 songId：用 songId 兜底；
/// 3. 其余：主机 + 路径（查询串只保留 `id` 这类身份参数）。
pub fn cache_key_for(url: &str) -> String {
    let identity = url_identity(url);
    let material = if identity.netease_tail {
        format!("netease:{}", identity.text)
    } else if identity.volatile {
        match registered_song_id(&identity.text) {
            Some(song_id) => format!("song:{song_id}"),
            None => format!("url:{}", identity.text),
        }
    } else {
        format!("url:{}", identity.text)
    };
    sha1_hex(&material)
}

/// 记下「这个在线地址属于哪首歌」。
///
/// 渲染层每次取到播放地址都会先调 `resolve-cached-music-url`，顺手把 songId 带过来；
/// 路径本身能当 key 时用不到它，路径带签名/随机段时靠它把同一首歌的不同地址归到一起。
pub fn remember_song_url(song_id: i64, url: &str) {
    if song_id <= 0 {
        return;
    }
    let identity = url_identity(url);
    if identity.text.is_empty() {
        return;
    }
    let Ok(mut entries) = URL_SONG_IDS.lock() else {
        return;
    };
    if let Some(slot) = entries
        .iter_mut()
        .find(|(registered, _)| *registered == identity.text)
    {
        slot.1 = song_id;
        return;
    }
    entries.push((identity.text, song_id));
    if entries.len() > MAX_TRACKED_URLS {
        entries.remove(0);
    }
}

fn registered_song_id(identity: &str) -> Option<i64> {
    let Ok(entries) = URL_SONG_IDS.lock() else {
        return None;
    };
    entries
        .iter()
        .find(|(registered, _)| registered == identity)
        .map(|(_, song_id)| *song_id)
}

fn sha1_hex(input: &str) -> String {
    format!("{:x}", Sha1::digest(input.as_bytes()))
}

/// 缓存文件名用的扩展名：路径里有认识的音频后缀就沿用，认不出就 `.bin`
/// （symphonia 按内容识别格式，扩展名只是方便人看）。
fn audio_extension(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let extension = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "mp3" | "flac" | "m4a" | "aac" | "wav" | "ogg" | "opus" => format!(".{extension}"),
        _ => ".bin".to_string(),
    }
}

// ============================================================================
// 命中查询与写入句柄
// ============================================================================

/// 命中查询：索引里有、文件在、大小一致才算命中。
///
/// 命中时顺手把访问时间推到当前（LRU 淘汰顺序靠它）。文件被手动删掉或大小对不上
/// （下载中断、磁盘被改过）时，把索引里的坏条目摘掉，下次重新落盘。
pub fn lookup(app: &AppHandle, key: &str) -> Option<PathBuf> {
    if key.is_empty() {
        return None;
    }
    lookup_in(&cache_config(app), key)
}

fn lookup_in(config: &CacheConfig, key: &str) -> Option<PathBuf> {
    if !config.enabled {
        return None;
    }
    let _guard = store_lock();
    let mut store = load_store(config);
    let entry = store.music_entries.get(key).cloned()?;

    let path = PathBuf::from(&entry.file_path);
    let valid = entry.size > 0
        && fs::metadata(&path)
            .map(|meta| meta.is_file() && meta.len() == entry.size)
            .unwrap_or(false);
    if valid {
        let refreshed = store
            .music_entries
            .get_mut(key)
            .is_some_and(|slot| touch_entry(slot, now_ms()));
        if refreshed {
            save_store(config, &store);
        }
        return Some(path);
    }

    // 索引与磁盘对不上：摘条目、删残文件，避免每次播放都白读一次盘。
    store.music_entries.remove(key);
    save_store(config, &store);
    remove_file_quietly(&path);
    None
}

/// 把一份损坏 / 打不开的缓存从索引里摘掉（文件顺手删掉，回收空间）。
pub fn forget(app: &AppHandle, key: &str) {
    let config = cache_config(app);
    let _guard = store_lock();
    let mut store = load_store(&config);
    if let Some(entry) = store.music_entries.remove(key) {
        remove_file_quietly(Path::new(&entry.file_path));
        save_store(&config, &store);
    }
}

/// 一次「边读边写」的缓存句柄。
///
/// 由播放内核在开始拉流时创建（`begin_write`），每读到一段顺序数据就调 `write_chunk`
/// 追加；读完整个文件后调 `finish` 把 `.part` 改名为正式文件并登记索引。
/// 中途停止 / 跳转 / 出错时直接 Drop：半成品 `.part` 会被删掉，不会污染索引。
pub struct CacheWriter {
    config: CacheConfig,
    key: String,
    song_id: i64,
    part_path: PathBuf,
    final_path: PathBuf,
    file: Option<fs::File>,
    written: u64,
    expected: Option<u64>,
    /// 开始写时的缓存代次（清理 / 换目录会让它失效）。
    epoch: u64,
    /// 已收尾：Drop 时不再当半成品删。
    finished: bool,
}

impl CacheWriter {
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 已经写入的字节数（也等于下一段数据应有的绝对偏移）。
    pub fn written(&self) -> u64 {
        self.written
    }

    /// 服务器给出的文件总长度（没给就是 None）。
    pub fn expected(&self) -> Option<u64> {
        self.expected
    }

    /// 追加一段顺序数据。写盘失败只影响缓存本身，调用方应放弃缓存继续播放。
    pub fn write_chunk(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Err(io::Error::other("缓存文件已关闭"));
        };
        file.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// 收尾：校验长度、关句柄、改名、登记索引。返回是否登记成功。
    ///
    /// 有意设计成「消费 self」：调用点可以先挪到后台线程再收尾，不占用解码线程。
    pub fn finish(mut self) -> bool {
        self.finished = true;
        // Windows 下文件还有打开的句柄时不能改名，先关掉。
        self.file = None;

        if let Some(expected) = self.expected {
            if self.written != expected {
                eprintln!(
                    "[cache] 缓存长度不符，丢弃 key={} 期望={expected} 实际={}",
                    self.key, self.written
                );
                remove_file_quietly(&self.part_path);
                return false;
            }
        }
        if CACHE_EPOCH.load(Ordering::Relaxed) != self.epoch {
            // 写盘期间用户清过缓存 / 换过目录：这份文件不该再登记。
            remove_file_quietly(&self.part_path);
            return false;
        }
        if self.written == 0 {
            remove_file_quietly(&self.part_path);
            return false;
        }
        if let Err(err) = fs::rename(&self.part_path, &self.final_path) {
            eprintln!(
                "[cache] 缓存文件改名失败 {}: {err}",
                self.part_path.display()
            );
            remove_file_quietly(&self.part_path);
            return false;
        }

        let now = now_ms();
        let size = self.written;
        let final_path = self.final_path.to_string_lossy().to_string();
        let _guard = store_lock();
        // 取锁后再确认一次代次：改名到登记之间用户可能刚好清了缓存（清理要拿同一把锁，
        // 所以拿到锁之后代次不会变），这时文件已经重新出现在缓存目录里，必须删掉。
        if CACHE_EPOCH.load(Ordering::Relaxed) != self.epoch {
            drop(_guard);
            remove_file_quietly(&self.final_path);
            return false;
        }
        let mut store = load_store(&self.config);
        let created_at = store
            .music_entries
            .get(&self.key)
            .map(|entry| entry.created_at)
            .unwrap_or(now);
        // 同一个 key 之前落过盘（比如缓存文件损坏后重下）：旧文件换个扩展名时清掉，别留孤儿。
        if let Some(previous) = store.music_entries.get(&self.key) {
            let previous_path = PathBuf::from(&previous.file_path);
            if previous_path != self.final_path {
                remove_file_quietly(&previous_path);
            }
        }
        store.music_entries.insert(
            self.key.clone(),
            CacheEntry {
                key: self.key.clone(),
                song_id: self.song_id,
                file_path: final_path,
                size,
                created_at,
                last_access_at: now,
            },
        );
        // 写完立刻做一次轻量淘汰：只在超上限时才真删文件。
        enforce_limit(&mut store, &self.config);
        save_store(&self.config, &store);
        println!("[cache] 缓存写入完成 key={} size={} bytes", self.key, size);
        true
    }
}

impl Drop for CacheWriter {
    fn drop(&mut self) {
        let unfinished = !self.finished;
        // 先关句柄再删文件，否则 Windows 上删不掉。
        self.file = None;
        if unfinished {
            if self.written > 0 {
                eprintln!(
                    "[cache] 缓存未写完已清理 key={} bytes={}",
                    self.key, self.written
                );
            }
            remove_file_quietly(&self.part_path);
        }
        release_write(&self.key);
    }
}

/// 开始写一份缓存。返回 None 表示不写（缓存关着 / 同一首歌已在写 / 目录不可用）。
pub fn begin_write(
    app: &AppHandle,
    key: &str,
    url: &str,
    expected: Option<u64>,
) -> Option<CacheWriter> {
    begin_write_in(&cache_config(app), key, url, expected)
}

fn begin_write_in(
    config: &CacheConfig,
    key: &str,
    url: &str,
    expected: Option<u64>,
) -> Option<CacheWriter> {
    if !config.enabled || key.is_empty() {
        return None;
    }
    if let Err(err) = ensure_dirs(&config.directory) {
        eprintln!("[cache] 缓存目录不可用，跳过写缓存: {err}");
        return None;
    }
    if !claim_write(key) {
        return None;
    }

    let extension = audio_extension(url);
    let final_path = config
        .directory
        .join(MUSIC_DIR)
        .join(format!("{key}{extension}"));
    let part_path = config.directory.join(MUSIC_DIR).join(format!("{key}.part"));
    // 上次崩溃可能留下同名 .part，直接覆盖。
    let file = match fs::File::create(&part_path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("[cache] 缓存文件创建失败 {}: {err}", part_path.display());
            release_write(key);
            return None;
        }
    };

    let song_id = registered_song_id(&url_identity(url).text).unwrap_or(0);
    println!("[cache] 开始写缓存 key={key} expected={expected:?}");
    Some(CacheWriter {
        config: config.clone(),
        key: key.to_string(),
        song_id,
        part_path,
        final_path,
        file: Some(file),
        written: 0,
        expected,
        epoch: CACHE_EPOCH.load(Ordering::Relaxed),
        finished: false,
    })
}

fn claim_write(key: &str) -> bool {
    let Ok(mut active) = ACTIVE_WRITES.lock() else {
        return false;
    };
    if active.iter().any(|active_key| active_key == key) {
        return false;
    }
    active.push(key.to_string());
    true
}

fn release_write(key: &str) {
    if let Ok(mut active) = ACTIVE_WRITES.lock() {
        active.retain(|active_key| active_key != key);
    }
}

// ============================================================================
// 歌词缓存（M6 已有能力，本轮不改行为）
// ============================================================================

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
    let mut store = load_store(&config);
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
    save_store(&config, &store);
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
    let mut store = load_store(&config);
    let Some(entry) = store.lyric_entries.get(&key).cloned() else {
        return Value::Null;
    };

    let path = PathBuf::from(&entry.file_path);
    let Ok(text) = fs::read_to_string(&path) else {
        // 文件被手动删掉了：把索引也清掉，避免每次播放都做一次失败的读盘。
        store.lyric_entries.remove(&key);
        save_store(&config, &store);
        return Value::Null;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        store.lyric_entries.remove(&key);
        let _ = fs::remove_file(&path);
        save_store(&config, &store);
        return Value::Null;
    };

    let refreshed = store
        .lyric_entries
        .get_mut(&key)
        .is_some_and(|entry| touch_entry(entry, now_ms()));
    if refreshed {
        save_store(&config, &store);
    }
    value
}

/// `resolve-cached-music-url`：登记「这个地址属于哪首歌」，并把命中状态回报给渲染层。
///
/// 地址本身原样返回：渲染层很多逻辑按 `local://` 判断「已下载」，直接换成缓存文件路径
/// 会把这些逻辑带偏。真正的本地命中在播放内核里做（`audio/source.rs`）。
pub fn resolve_cached_music_url(app: &AppHandle, args: &Value) -> Value {
    let payload = ipc_util::at(args, 0).cloned().unwrap_or(Value::Null);
    let url = payload
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let song_id = payload.get("songId").and_then(Value::as_i64).unwrap_or(0);

    // 本地 / 文件地址本来就在盘上，与上游一样按「已命中」处理。
    if url.starts_with("local://") || url.starts_with("file://") {
        return json!({ "url": url, "cached": true, "queued": false });
    }
    if song_id > 0 {
        remember_song_url(song_id, &url);
    }

    let cached = url.starts_with("http://") || url.starts_with("https://");
    let cached = cached && lookup(app, &cache_key_for(&url)).is_some();
    json!({ "url": url, "cached": cached, "queued": false })
}

// ============================================================================
// 统计与清理
// ============================================================================

/// `get-disk-cache-stats`：占用统计（音频文件现在是真实文件，所以数字会真的涨）。
pub fn stats(app: &AppHandle) -> Value {
    let config = cache_config(app);
    let _guard = store_lock();
    let mut store = load_store(&config);
    if prune_missing(&mut store) {
        // 把「索引里有、盘上没了」的坏条目写回去，否则统计会一直报虚高。
        save_store(&config, &store);
    }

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
    let mut store = load_store(&config);
    if scope == "all" || scope == "music" {
        clear_entries(&mut store.music_entries);
        // 正在写音频缓存的播放线程据此放弃登记（否则清完几秒后又冒出来）。
        CACHE_EPOCH.fetch_add(1, Ordering::Relaxed);
    }
    if scope == "all" || scope == "lyrics" {
        clear_entries(&mut store.lyric_entries);
    }
    save_store(&config, &store);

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
/// 上游会在 userData/AudioCache 里留临时音频，Rust 内核走的是缓存目录下的 `music/`；
/// 这里顺带把历史版本可能留下的 `AudioCache` 目录里的 mp3/m4a 清掉，行为与上游保持一致。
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
    if let Err(error) = super::permissions::ensure(app, &target) {
        eprintln!("[cache] 目标目录未获授权: {error}");
        return switch_result(false, &current, 0, 0);
    }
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
        let mut store = load_store(&current);
        if action == "migrate" {
            // 迁移 / 销毁都会让「正在写的缓存」失去意义，代次加一让它们收尾时放弃。
            CACHE_EPOCH.fetch_add(1, Ordering::Relaxed);
            migrated += migrate_entries(&mut store.music_entries, &target.join(MUSIC_DIR));
            migrated += migrate_entries(&mut store.lyric_entries, &target.join(LYRIC_DIR));
        } else if action == "destroy" {
            CACHE_EPOCH.fetch_add(1, Ordering::Relaxed);
            destroyed += clear_entries(&mut store.music_entries);
            destroyed += clear_entries(&mut store.lyric_entries);
        }
        save_store(&current, &store);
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

/// 索引里的文件已经不在磁盘上，就从索引里摘掉（顺手纠正大小）。返回是否有改动。
fn prune_missing(store: &mut CacheStore) -> bool {
    let before = store.music_entries.len() + store.lyric_entries.len();

    store.music_entries.retain(|_, entry| {
        let path = Path::new(&entry.file_path);
        if !path.exists() {
            return false;
        }
        if let Ok(metadata) = fs::metadata(path) {
            entry.size = metadata.len();
        }
        true
    });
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

    before != store.music_entries.len() + store.lyric_entries.len()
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

    /// 造一份指向临时目录的缓存配置；测试之间用不同名字避免互相踩。
    fn test_config(name: &str, enabled: bool, max_size_mb: u64) -> CacheConfig {
        let root = std::env::temp_dir().join(format!("auralis-cache-test-{name}"));
        let _ = fs::remove_dir_all(&root);
        CacheConfig {
            enabled,
            directory: root.clone(),
            store_path: root.join(STORE_FILE),
            max_size_mb,
            cleanup_policy: "lru".to_string(),
        }
    }

    /// 直接往索引里塞一条记录（模拟「索引有、磁盘另说」的命中判断场景）。
    fn insert_test_entry(
        config: &CacheConfig,
        key: &str,
        path: &Path,
        size: u64,
        created_at: u64,
        last_access_at: u64,
    ) {
        let _guard = store_lock();
        let mut store = load_store(config);
        store.music_entries.insert(
            key.to_string(),
            CacheEntry {
                key: key.to_string(),
                song_id: 0,
                file_path: path.to_string_lossy().to_string(),
                size,
                created_at,
                last_access_at,
            },
        );
        save_store(config, &store);
    }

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

    // ------------------------------------------------------------------
    // 缓存 key 稳定性
    // ------------------------------------------------------------------

    #[test]
    fn cache_key_is_stable_for_netease_signed_urls() {
        // 同一首歌两次取址：时间戳段、随机段、主机名、签名查询串都变了，只有标记之后的路径不变。
        let first = "http://m701.music.126.net/20261203205635/34cca0bd8db94844904e761df6d7d4b7/jdymusic/obj/wo3DlMOGwrbDjj7DisKw/57805174329/d036/394a/0c37/69a93c351b86ec28d0d94b690352cb18.mp3?vuutv=first";
        let second = "http://m801.music.126.net/20261204010101/9f78599980bddc288e57aefabda2cdb5/jdymusic/obj/wo3DlMOGwrbDjj7DisKw/57805174329/d036/394a/0c37/69a93c351b86ec28d0d94b690352cb18.mp3?vuutv=second";
        assert_eq!(cache_key_for(first), cache_key_for(second));
        // key 就是 SHA-1 十六进制，40 个字符。
        assert_eq!(cache_key_for(first).len(), 40);
    }

    #[test]
    fn cache_key_differs_for_different_songs_or_qualities() {
        let base = "http://m701.music.126.net/20261203205635/34cca0bd8db94844904e761df6d7d4b7/jd-musicrep-ts/7b82/a0f8/36f8/da2d8cb66e74e10aebf14e69112332dd.mp3?vuutv=x";
        let other_song = "http://m701.music.126.net/20261203205635/34cca0bd8db94844904e761df6d7d4b7/jd-musicrep-ts/1111/2222/3333/4444.mp3?vuutv=x";
        assert_ne!(cache_key_for(base), cache_key_for(other_song));

        // 同一首歌换音质：稳定尾部里的文件名 hash 不同，key 必须不同（否则会命中另一档音质）。
        let other_quality = "http://m701.music.126.net/20261203205635/34cca0bd8db94844904e761df6d7d4b7/jd-musicrep-ts/7b82/a0f8/36f8/ffffffffffffffffffffffffffffffff.mp3?vuutv=x";
        assert_ne!(cache_key_for(base), cache_key_for(other_quality));
    }

    #[test]
    fn cache_key_ignores_signature_query_for_stable_paths() {
        let first = "https://cdn.example.com/music/demo/hello.mp3?token=aaa&expires=1";
        let second = "https://cdn.example.com/music/demo/hello.mp3?token=bbb&expires=2";
        assert_eq!(cache_key_for(first), cache_key_for(second));
        assert_ne!(
            cache_key_for(first),
            cache_key_for("https://cdn.example.com/music/demo/bye.mp3?token=aaa")
        );
    }

    #[test]
    fn cache_key_uses_registered_song_id_when_path_is_unstable() {
        // 路径里带 14 位时间戳（每次取址都会变），渲染层登记的 songId 是唯一稳定身份。
        let first = "https://open.example.com/20261203205635/stream/abc-111?sig=1";
        let second = "https://open.example.com/20261204010101/stream/abc-222?sig=2";
        remember_song_url(987_654, first);
        remember_song_url(987_654, second);
        assert_eq!(cache_key_for(first), cache_key_for(second));

        // 另一首歌（即使路径时间戳一样）不能撞 key。
        let other = "https://open.example.com/20261203205635/stream/xyz-333?sig=3";
        remember_song_url(987_655, other);
        assert_ne!(cache_key_for(first), cache_key_for(other));
    }

    #[test]
    fn cache_key_keeps_quality_separate_for_stable_paths() {
        // 路径稳定时不拿 songId 当 key：同一首 id、不同音质的两个文件必须分开缓存。
        remember_song_url(424_242, "https://cdn.example.com/a/128/demo.mp3?token=1");
        remember_song_url(424_242, "https://cdn.example.com/a/320/demo.mp3?token=2");
        assert_ne!(
            cache_key_for("https://cdn.example.com/a/128/demo.mp3?token=1"),
            cache_key_for("https://cdn.example.com/a/320/demo.mp3?token=2")
        );
    }

    #[test]
    fn cache_key_keeps_legacy_outer_url_song_id() {
        // `/song/media/outer/url` 对所有歌路径都一样，身份在查询串的 id 上。
        assert_ne!(
            cache_key_for("https://music.163.com/song/media/outer/url?id=111.mp3"),
            cache_key_for("https://music.163.com/song/media/outer/url?id=222.mp3")
        );
    }

    #[test]
    fn audio_extension_follows_url_suffix() {
        assert_eq!(audio_extension("https://a.com/x/y.mp3?token=1"), ".mp3");
        assert_eq!(audio_extension("https://a.com/x/y.FLAC"), ".flac");
        assert_eq!(audio_extension("https://a.com/stream"), ".bin");
    }

    // ------------------------------------------------------------------
    // 命中判断
    // ------------------------------------------------------------------

    #[test]
    fn lookup_misses_when_file_is_missing() {
        let config = test_config("lookup-missing", true, 64);
        let path = config.directory.join("music").join("gone.mp3");
        insert_test_entry(&config, "key-missing", &path, 12, 1, 1);

        assert!(lookup_in(&config, "key-missing").is_none());
        // 坏条目被摘掉，避免每次播放都白读一次盘。
        assert!(load_store(&config).music_entries.is_empty());
    }

    #[test]
    fn lookup_misses_when_size_does_not_match() {
        let config = test_config("lookup-size", true, 64);
        fs::create_dir_all(config.directory.join(MUSIC_DIR)).unwrap();
        let path = config.directory.join("music").join("broken.mp3");
        fs::write(&path, b"0123456789").unwrap();
        insert_test_entry(&config, "key-size", &path, 20, 1, 1);

        assert!(lookup_in(&config, "key-size").is_none());
        assert!(load_store(&config).music_entries.is_empty());
        // 大小对不上的残文件顺手删掉，回收空间。
        assert!(!path.exists());
    }

    #[test]
    fn lookup_hits_and_updates_last_access() {
        let config = test_config("lookup-hit", true, 64);
        fs::create_dir_all(config.directory.join(MUSIC_DIR)).unwrap();
        let path = config.directory.join("music").join("hit.mp3");
        fs::write(&path, b"0123456789").unwrap();
        insert_test_entry(&config, "key-hit", &path, 10, 111, 222);

        assert_eq!(lookup_in(&config, "key-hit"), Some(path));
        let entry = load_store(&config)
            .music_entries
            .get("key-hit")
            .cloned()
            .expect("命中后条目应保留");
        assert!(
            entry.last_access_at > 222,
            "命中应刷新访问时间，实际 {}",
            entry.last_access_at
        );
    }

    #[test]
    fn lookup_ignores_index_when_cache_disabled() {
        let config = test_config("lookup-disabled", false, 64);
        fs::create_dir_all(config.directory.join(MUSIC_DIR)).unwrap();
        let path = config.directory.join("music").join("disabled.mp3");
        fs::write(&path, b"0123456789").unwrap();
        insert_test_entry(&config, "key-disabled", &path, 10, 1, 1);

        assert!(lookup_in(&config, "key-disabled").is_none());
        // 关掉缓存时不该动索引（用户可能只是想临时关一下，回头还要接着用）。
        assert!(load_store(&config)
            .music_entries
            .contains_key("key-disabled"));
    }

    // ------------------------------------------------------------------
    // 写入与索引登记
    // ------------------------------------------------------------------

    #[test]
    fn writer_registers_entry_after_finish() {
        let config = test_config("writer-register", true, 4096);
        let url = "https://cdn.example.com/music/demo.mp3?token=abc";
        let key = cache_key_for(url);

        let mut writer =
            begin_write_in(&config, &key, url, Some(11)).expect("缓存开启时应能开始写");
        writer.write_chunk(b"hello ").unwrap();
        writer.write_chunk(b"world").unwrap();
        assert_eq!(writer.written(), 11);
        assert!(writer.finish(), "长度符合时应登记成功");

        let store = load_store(&config);
        let entry = store.music_entries.get(&key).expect("写完后应登记索引");
        assert_eq!(entry.size, 11);
        let path = PathBuf::from(&entry.file_path);
        assert_eq!(fs::read(&path).unwrap(), b"hello world");
        assert_eq!(
            path.extension().and_then(|value| value.to_str()),
            Some("mp3")
        );
        assert_eq!(lookup_in(&config, &key), Some(path));
    }

    #[test]
    fn unfinished_writer_drops_partial_file_and_keeps_index_empty() {
        let config = test_config("writer-partial", true, 4096);
        let url = "https://cdn.example.com/music/partial.mp3";
        let key = cache_key_for(url);

        let mut writer = begin_write_in(&config, &key, url, Some(100)).expect("应能开始写");
        writer.write_chunk(b"abc").unwrap();
        let part_path = writer.part_path.clone();
        assert!(part_path.exists());
        drop(writer);

        assert!(!part_path.exists(), "中途放弃应删掉 .part 半成品");
        assert!(load_store(&config).music_entries.is_empty());
    }

    #[test]
    fn writer_discards_data_whose_length_does_not_match() {
        let config = test_config("writer-short", true, 4096);
        let url = "https://cdn.example.com/music/short.mp3";
        let key = cache_key_for(url);

        let mut writer = begin_write_in(&config, &key, url, Some(10)).expect("应能开始写");
        writer.write_chunk(b"abc").unwrap();
        assert!(!writer.finish(), "长度不符（网络提前断开）应放弃登记");
        assert!(load_store(&config).music_entries.is_empty());
        assert!(!config
            .directory
            .join(MUSIC_DIR)
            .join(format!("{key}.part"))
            .exists());
    }

    #[test]
    fn writer_is_refused_when_cache_disabled() {
        let config = test_config("writer-disabled", false, 4096);
        assert!(begin_write_in(&config, "disabled-key", "https://a.com/x.mp3", Some(3)).is_none());
        // 关缓存时连目录都不该建。
        assert!(!config.directory.join(MUSIC_DIR).exists());
    }

    #[test]
    fn second_writer_for_same_key_is_refused() {
        let config = test_config("writer-double", true, 4096);
        let url = "https://cdn.example.com/music/double.mp3";
        let key = cache_key_for(url);

        let first = begin_write_in(&config, &key, url, Some(10)).expect("第一次应能写");
        assert!(
            begin_write_in(&config, &key, url, Some(10)).is_none(),
            "同一首歌已在写时不应再开一个 .part"
        );
        drop(first);
        assert!(begin_write_in(&config, &key, url, Some(10)).is_some());
    }

    // ------------------------------------------------------------------
    // 清理顺序
    // ------------------------------------------------------------------

    #[test]
    fn writing_new_entry_evicts_least_recently_used_file() {
        // 上限 1 MiB：先放一条 700 KiB 的旧缓存，再写一条 500 KiB 的新缓存。
        let config = test_config("evict-lru", true, 1);
        fs::create_dir_all(config.directory.join(MUSIC_DIR)).unwrap();
        let old_path = config.directory.join("music").join("old.mp3");
        fs::write(&old_path, vec![0u8; 700 * 1024]).unwrap();
        insert_test_entry(&config, "old-key", &old_path, 700 * 1024, 1, 1);

        let url = "https://cdn.example.com/music/new.mp3";
        let key = cache_key_for(url);
        let mut writer = begin_write_in(&config, &key, url, Some(500 * 1024)).expect("应能开始写");
        let chunk = vec![7u8; 500 * 1024];
        writer.write_chunk(&chunk).unwrap();
        assert!(writer.finish());

        let store = load_store(&config);
        assert!(
            !store.music_entries.contains_key("old-key"),
            "LRU 应先淘汰最久没访问的那条"
        );
        assert!(store.music_entries.contains_key(&key));
        assert!(!old_path.exists(), "被淘汰的缓存文件应真的从盘上删掉");
    }

    // ------------------------------------------------------------------
    // 原有清理规则（纯函数）用例
    // ------------------------------------------------------------------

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
