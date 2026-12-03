//! 下载管理：队列线程、流式下载、进度事件、歌词与封面落盘、已下载记录。
//!
//! 行为对齐上游 `main/modules/fileManager.ts`：
//! - 同一个文件名不会重复入队，已下载过的歌曲（按歌曲 id 判断）直接报错；
//! - 文件名按配置的格式（`set.downloadNameFormat`）拼，再清一次 Windows 非法字符；
//! - 先写 `.part` 临时文件，下完再改名；下载失败重试一次；
//! - 下载前用本机 API `/song/url/v1` 换一条新直链（网易云直链有时效）；
//! - 歌词与翻译合并成一份 LRC，配置要求时另存 `.lrc`，同时写进音频标签；
//! - 封面下载后嵌进标签；封面太大就跳过（本轮没有图像压缩依赖，不为此新增依赖）。
//!
//! 线程模型：一个进程级 mpsc 队列 + 固定 3 个下载线程（与上游并发数一致）。
//! 网络与写临时文件在各个线程里并行；只有「抢最终文件名 + 改名」和「改下载记录」
//! 这两步串行，避免同名文件互相覆盖。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::{Accessor, ItemKey, TagExt};
use lofty::tag::{Tag, TagType};
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Manager};

use super::{config_bool, config_snapshot, config_str, media_dir, paths};
use crate::{ipc_util, AppState};

/// 同时进行的下载数，与上游 `MAX_CONCURRENT_DOWNLOADS` 一致。
const MAX_CONCURRENT_DOWNLOADS: usize = 3;
/// 进度事件节流到约 4Hz，避免大文件下载把 IPC 与渲染线程打满。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// 下载历史最多保留的条数，超出丢弃最旧的。
const HISTORY_LIMIT: usize = 500;
/// 单条下载记录里歌词对象的最大体积，超了就不存（歌词对象带逐字歌词时很大）。
const LYRIC_RECORD_LIMIT: usize = 64 * 1024;
/// 建立连接的超时；不限制整个请求，否则大文件在慢网下会被误杀。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 封面超过这个体积就不嵌标签（没有压缩能力时，宁可少图也不把文件写肿）。
const MAX_COVER_BYTES: usize = 4 * 1024 * 1024;

/// 一个下载任务。渲染层只传 url，真正的直链在下载线程里重新取。
#[derive(Clone)]
struct Job {
    url: String,
    filename: String,
    song_info: Value,
    kind: String,
}

static QUEUE: OnceLock<Sender<Job>> = OnceLock::new();
/// 在队列里或正在下载的文件名，用来挡重复点击。
static PENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// 抢最终文件名 + 改名必须串行。
static FINALIZE_LOCK: Mutex<()> = Mutex::new(());
/// 下载记录的读改写必须串行（多个下载线程会同时收尾）。
static STORE_LOCK: Mutex<()> = Mutex::new(());
static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();

/// 启动下载线程池；队列是进程级的，只起一次。
pub fn init(app: &AppHandle) {
    cleanup_stale_parts(app);

    let (sender, receiver) = mpsc::channel::<Job>();
    let receiver = Arc::new(Mutex::new(receiver));

    for index in 0..MAX_CONCURRENT_DOWNLOADS {
        let worker_app = app.clone();
        let worker_receiver = Arc::clone(&receiver);
        let spawned = thread::Builder::new()
            .name(format!("amp-download-{index}"))
            .spawn(move || worker_loop(worker_app, worker_receiver));
        if let Err(err) = spawned {
            eprintln!("[download] 下载线程启动失败: {err}");
        }
    }

    if QUEUE.set(sender).is_err() {
        eprintln!("[download] 下载队列重复初始化，忽略");
    }
}

/// 清掉上次进程被强杀留下的 `.part` 临时文件。
///
/// 只认我们自己造的命名（`名字.<数字>.part`），不碰用户自己放的 `.part` 文件。
fn cleanup_stale_parts(app: &AppHandle) {
    let config = config_snapshot(app);
    let dir = paths::download_dir(app, &config);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some((stem, extension)) = name.rsplit_once('.') else {
            continue;
        };
        if extension != "part" {
            continue;
        }
        let Some((_, suffix)) = stem.rsplit_once('.') else {
            continue;
        };
        if suffix.is_empty() || !suffix.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        if let Err(err) = fs::remove_file(&path) {
            eprintln!("[download] 清理残留临时文件失败 {}: {err}", path.display());
        }
    }
}

fn worker_loop(app: AppHandle, receiver: Arc<Mutex<Receiver<Job>>>) {
    loop {
        let job = {
            // 只在取任务这一小段持锁：某个线程在 recv 上等待时，其它线程排队等锁，
            // 天然把并发限制在「线程数」以内，同时 recv 不会忙等。
            let guard = match receiver.lock() {
                Ok(guard) => guard,
                Err(_) => {
                    eprintln!("[download] 队列锁异常，下载线程退出");
                    return;
                }
            };
            guard.recv()
        };
        let Ok(job) = job else {
            // 发送端被回收说明进程正在退出，线程跟着收工。
            return;
        };

        if let Err(error) = run_job(&app, &job) {
            eprintln!("[download] 下载失败 {}: {error}", job.filename);
            ipc_util::emit_to(
                &app,
                crate::MAIN_LABEL,
                "music-download-complete",
                json!({
                    "success": false,
                    "error": error,
                    "filename": job.filename,
                }),
            );
        }
        release_pending(&job.filename);
    }
}

/// 处理 `download-music`：做前置检查后入队，并立刻回一个「已排队」事件。
pub fn handle_download_music(app: &AppHandle, _state: &AppState, args: &Value) -> bool {
    let payload = ipc_util::at(args, 0).cloned().unwrap_or(Value::Null);
    let filename = payload
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if filename.is_empty() {
        emit_error(app, "", "缺少文件名");
        return true;
    }

    let song_info = payload.get("songInfo").cloned().unwrap_or(Value::Null);
    if is_pending(&filename) {
        emit_error(app, &filename, "该歌曲已在下载队列中");
        return true;
    }
    if already_downloaded(app, &song_info) {
        emit_error(app, &filename, "该歌曲已下载");
        return true;
    }

    let job = Job {
        url: payload
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        filename: filename.clone(),
        song_info: song_info.clone(),
        kind: payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("mp3")
            .to_string(),
    };

    mark_pending(&filename);
    let Some(sender) = QUEUE.get() else {
        release_pending(&filename);
        emit_error(app, &filename, "下载队列未初始化");
        return true;
    };
    if sender.send(job).is_err() {
        release_pending(&filename);
        emit_error(app, &filename, "下载队列已关闭");
        return true;
    }

    ipc_util::emit_to(
        app,
        crate::MAIN_LABEL,
        "music-download-queued",
        json!({ "filename": filename, "songInfo": song_info }),
    );
    true
}

/// 一次完整下载：取直链 -> 流式落盘 -> 改名 -> 歌词 / 封面 / 标签 -> 记一笔。
fn run_job(app: &AppHandle, job: &Job) -> Result<(), String> {
    let config = config_snapshot(app);
    let dir = paths::download_dir(app, &config);
    paths::ensure_dir(&dir)?;

    let song = &job.song_info;
    let song_name = song
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&job.filename)
        .to_string();
    let artist = artist_text(song);
    let album = song
        .pointer("/al/name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let format = config_str(&config, "downloadNameFormat")
        .unwrap_or_else(|| paths::DEFAULT_NAME_FORMAT.to_string());
    let base_name = paths::format_download_name(&format, &song_name, &artist, &album);

    let song_id = song.get("id").and_then(Value::as_i64).unwrap_or(0);
    let quality = config_str(&config, "musicQuality").unwrap_or_else(|| "higher".to_string());

    // 渲染层给的直链可能已经过期（网易云直链带签名时效），先问本机 API 换一条。
    let direct_url = refetch_url(app, song_id, &quality).unwrap_or_else(|| job.url.clone());
    if direct_url.is_empty() {
        return Err("没有可用的下载地址".to_string());
    }

    // 临时文件名带时间戳，避免两个任务抢同一个 .part。
    let part_path = dir.join(format!("{base_name}.{}.part", unique_suffix()));
    let (content_type, loaded) =
        download_with_retry(app, job, &direct_url, &part_path, song_id, &quality)?;

    // 扩展名以真实内容为准：直链给的是 mp3 还是 flac 只能看字节。
    let extension = detect_extension(&part_path, content_type.as_deref(), &job.kind);
    let final_path = finalize_file(&dir, &base_name, &extension, &part_path)?;
    let size = fs::metadata(&final_path)
        .map(|meta| meta.len())
        .unwrap_or(loaded);

    // 歌词拿不到不影响主文件；上游同样只是记日志。
    let lyric_value = fetch_lyric(app, song_id);
    let lyric_text = lyric_value.as_ref().map(lyric_text_of).unwrap_or_default();

    if !lyric_text.is_empty() && config_bool(&config, "downloadSaveLyric", false) {
        let lrc_path = final_path.with_extension("lrc");
        if let Err(err) = fs::write(&lrc_path, &lyric_text) {
            eprintln!("[download] 歌词文件写入失败: {err}");
        }
    }

    // 封面与标签同样是尽力而为，失败不能把已经下好的文件判成下载失败。
    let cover = fetch_cover(song);
    write_tags(&final_path, song, &lyric_text, cover);

    let pic_url = cover_url(song);
    let record = json!({
        "id": song_id,
        "name": song_name,
        "filename": job.filename,
        "picUrl": pic_url,
        "ar": artist_array(song),
        "al": album_object(song, &pic_url, &song_name),
        "size": size,
        "path": final_path.to_string_lossy(),
        "downloadTime": now_ms(),
        "type": extension.trim_start_matches('.'),
        // 与上游一致：记录里带上歌词对象；太大就不存，免得记录文件膨胀。
        "lyric": lyric_for_record(lyric_value),
    });
    store_record(app, &final_path, &record);

    emit_progress(app, job, 100, size, size, &final_path, "completed");
    ipc_util::emit_to(
        app,
        crate::MAIN_LABEL,
        "music-download-complete",
        json!({
            "success": true,
            "path": final_path.to_string_lossy(),
            "filename": job.filename,
            "size": size,
            "songInfo": record,
        }),
    );
    Ok(())
}

/// 下载并写临时文件；首次失败后重新取直链再试一次（上游没有重试，这里多给一次机会）。
fn download_with_retry(
    app: &AppHandle,
    job: &Job,
    direct_url: &str,
    part_path: &Path,
    song_id: i64,
    quality: &str,
) -> Result<(Option<String>, u64), String> {
    let mut attempt = 0;
    loop {
        let url = if attempt == 0 {
            direct_url.to_string()
        } else {
            refetch_url(app, song_id, quality).unwrap_or_else(|| direct_url.to_string())
        };
        match stream_to_file(app, job, &url, part_path) {
            Ok(result) => return Ok(result),
            Err(error) => {
                let _ = fs::remove_file(part_path);
                if attempt >= 1 {
                    return Err(error);
                }
                eprintln!("[download] 首次下载失败，重试一次: {error}");
                attempt += 1;
            }
        }
    }
}

/// 把 HTTP 响应流式写进临时文件，并按节流发进度。
fn stream_to_file(
    app: &AppHandle,
    job: &Job,
    url: &str,
    part_path: &Path,
) -> Result<(Option<String>, u64), String> {
    let mut response = client()
        .get(url)
        .send()
        .map_err(|err| format!("建立下载连接失败: {err}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("下载地址返回 HTTP {status}"));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    // 有些 CDN 不给 Content-Length，这时进度只能按「已下载字节」显示。
    let total = response.content_length().unwrap_or(0);

    let mut file = File::create(part_path).map_err(|err| format!("创建临时文件失败: {err}"))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut loaded: u64 = 0;
    let mut last_emit: Option<Instant> = None;

    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|err| format!("读取下载数据失败: {err}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|err| format!("写入临时文件失败: {err}"))?;
        loaded += read as u64;

        let due = last_emit
            .map(|last| last.elapsed() >= PROGRESS_INTERVAL)
            .unwrap_or(true);
        if due {
            let percent = progress_percent(loaded, total);
            emit_progress(app, job, percent, loaded, total, part_path, "downloading");
            last_emit = Some(Instant::now());
        }
    }

    file.flush()
        .map_err(|err| format!("刷新临时文件失败: {err}"))?;
    drop(file);

    if total > 0 && loaded != total {
        return Err(format!("下载不完整：{loaded}/{total} 字节"));
    }
    Ok((content_type, loaded))
}

fn progress_percent(loaded: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    // 100 留给完成事件：界面看到 100 会把条目从列表里移走，提前报会让进度条闪掉。
    (loaded.saturating_mul(100) / total).min(99)
}

fn emit_progress(
    app: &AppHandle,
    job: &Job,
    progress: u64,
    loaded: u64,
    total: u64,
    path: &Path,
    status: &str,
) {
    let song_info = if job.song_info.is_null() {
        json!({
            "name": job.filename,
            "ar": [{ "name": "本地音乐" }],
            "picUrl": "/images/default_cover.png",
        })
    } else {
        job.song_info.clone()
    };

    ipc_util::emit_to(
        app,
        crate::MAIN_LABEL,
        "music-download-progress",
        json!({
            "filename": job.filename,
            "progress": progress,
            "loaded": loaded,
            "total": total,
            "path": path.to_string_lossy(),
            "status": status,
            "songInfo": song_info,
        }),
    );
}

fn emit_error(app: &AppHandle, filename: &str, error: &str) {
    ipc_util::emit_to(
        app,
        crate::MAIN_LABEL,
        "music-download-error",
        json!({ "filename": filename, "error": error }),
    );
}

/// 抢一个不存在的最终文件名并改过去，返回落盘路径。
fn finalize_file(
    dir: &Path,
    base_name: &str,
    extension: &str,
    part_path: &Path,
) -> Result<PathBuf, String> {
    let _guard = finalize_lock();

    let mut target = dir.join(format!("{base_name}{extension}"));
    let mut counter = 1;
    while target.exists() && counter <= 999 {
        target = dir.join(format!("{base_name} ({counter}){extension}"));
        counter += 1;
    }

    fs::rename(part_path, &target)
        .map_err(|err| format!("改名失败 {}: {err}", target.display()))?;
    Ok(target)
}

// ------------------------------------------------------------------ HTTP

fn client() -> &'static reqwest::blocking::Client {
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent("AMP-Tauri/0.1")
            .build()
            .unwrap_or_else(|err| {
                eprintln!("[download] HTTP 客户端初始化失败，改用默认客户端: {err}");
                reqwest::blocking::Client::new()
            })
    })
}

fn api_base(app: &AppHandle) -> String {
    let port = app
        .try_state::<AppState>()
        .map(|state| state.api_port)
        .unwrap_or(0);
    format!("http://127.0.0.1:{port}")
}

/// 向本机 API 重新要一条直链；不登录或取不到时返回 `None`，由调用方回退。
fn refetch_url(app: &AppHandle, song_id: i64, quality: &str) -> Option<String> {
    if song_id <= 0 {
        return None;
    }
    let url = format!(
        "{}/song/url/v1?id={song_id}&level={}",
        api_base(app),
        urlencoding::encode(quality)
    );
    let value: Value = client()
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    let direct = value.pointer("/data/0/url").and_then(Value::as_str)?;
    // 版权受限时接口返回 null 或空串，此时不要拿它覆盖渲染层给过的地址。
    if direct.starts_with("http") {
        Some(direct.to_string())
    } else {
        None
    }
}

fn fetch_lyric(app: &AppHandle, song_id: i64) -> Option<Value> {
    if song_id <= 0 {
        return None;
    }
    let url = format!("{}/lyric?id={song_id}", api_base(app));
    let value: Value = client()
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;

    let has_original = value
        .pointer("/lrc/lyric")
        .and_then(Value::as_str)
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false);
    let has_translation = value
        .pointer("/tlyric/lyric")
        .and_then(Value::as_str)
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false);

    if has_original || has_translation {
        Some(value)
    } else {
        None
    }
}

fn fetch_cover(song: &Value) -> Option<(String, Vec<u8>)> {
    let pic_url = song
        .get("picUrl")
        .and_then(Value::as_str)
        .or_else(|| song.pointer("/al/picUrl").and_then(Value::as_str))?;
    if pic_url.is_empty() {
        return None;
    }

    // 本地曲库扫出来的封面本身就是 data URL，直接解码，不必再过一趟网络。
    if let Some(rest) = pic_url.strip_prefix("data:") {
        return decode_data_url(rest);
    }
    if !pic_url.starts_with("http") {
        return None;
    }

    // 网易云给的多是 http 地址，上游统一改成 https。
    let url = pic_url.replacen("http://", "https://", 1);
    let response = client().get(url).send().ok()?.error_for_status().ok()?;
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_string();
    let bytes = response.bytes().ok()?.to_vec();
    if bytes.is_empty() || bytes.len() > MAX_COVER_BYTES {
        return None;
    }
    Some((mime, bytes))
}

/// 解析 `image/jpeg;base64,xxxx` 这一段（`data:` 之后的部分）。
fn decode_data_url(rest: &str) -> Option<(String, Vec<u8>)> {
    let (meta, payload) = rest.split_once(";base64,")?;
    if meta.is_empty() {
        return None;
    }
    let bytes = BASE64.decode(payload).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_COVER_BYTES {
        return None;
    }
    Some((meta.to_string(), bytes))
}

// ------------------------------------------------------------------ 标签

/// 把标题 / 艺术家 / 专辑 / 歌词 / 封面写进音频标签。
///
/// 用 lofty 的通用 `Tag`：按扩展名选标签类型（mp3=ID3v2、flac/ogg=VorbisComments、
/// m4a=ilst），整份替换现有标签 —— 与上游「先 removeTags 再写」的行为一致。
fn write_tags(path: &Path, song: &Value, lyric: &str, cover: Option<(String, Vec<u8>)>) {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let tag_type = match extension.as_str() {
        "flac" | "ogg" => TagType::VorbisComments,
        "m4a" | "mp4" => TagType::Mp4Ilst,
        _ => TagType::Id3v2,
    };

    let mut tag = Tag::new(tag_type);
    if let Some(title) = song.get("name").and_then(Value::as_str) {
        tag.set_title(title.to_string());
    }
    tag.set_artist(artist_text(song));
    if let Some(album) = song
        .pointer("/al/name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        tag.set_album(album.to_string());
    }
    if let Some(track) = song.get("no").and_then(Value::as_u64) {
        if track > 0 {
            tag.set_track(track as u32);
        }
    }
    if let Some(year) = song.get("publishTime").and_then(Value::as_i64) {
        if let Some(year) = year_from_epoch_ms(year) {
            tag.set_year(year);
        }
    }
    if !lyric.is_empty() {
        tag.insert_text(ItemKey::Lyrics, lyric.to_string());
    }
    if let Some((mime, data)) = cover {
        tag.push_picture(Picture::new_unchecked(
            PictureType::CoverFront,
            Some(MimeType::from_str(&mime)),
            Some("Album cover".to_string()),
            data,
        ));
    }

    if let Err(err) = tag.save_to_path(path, WriteOptions::new()) {
        eprintln!("[download] 写标签失败 {}: {err}", path.display());
    }
}

// ------------------------------------------------------------------ 扩展名

/// 以真实内容判断扩展名：文件头优先，其次 Content-Type，最后才用渲染层给的 type。
fn detect_extension(path: &Path, content_type: Option<&str>, kind: &str) -> String {
    let mut head = [0u8; 16];
    let read = File::open(path)
        .and_then(|mut file| file.read(&mut head))
        .unwrap_or(0);
    if let Some(extension) = sniff_extension(&head[..read]) {
        return extension.to_string();
    }
    if let Some(extension) = extension_from_content_type(content_type) {
        return extension.to_string();
    }

    // 渲染层给的 `type` 只当提示：只有音频白名单里的扩展名才拼进文件名，
    // 其余一律回退 `.mp3`。不选「拒绝下载」是因为真实容器已经由文件头 /
    // Content-Type 判断过，这个字段只是最后的猜测；为一个可选字段让整次下载
    // 失败不划算。白名单之外的字符串（含 `../evil` 这类路径片段）不会进文件名。
    paths::audio_extension(kind)
        .unwrap_or(paths::DEFAULT_AUDIO_EXTENSION)
        .to_string()
}

/// 从文件头几个字节认容器格式。
fn sniff_extension(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"ID3") || (head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0) {
        return Some(".mp3");
    }
    if head.starts_with(b"fLaC") {
        return Some(".flac");
    }
    // MP4 家族：前 4 字节是 box 长度，接着是 "ftyp"。
    if head.len() >= 8 && &head[4..8] == b"ftyp" {
        return Some(".m4a");
    }
    if head.starts_with(b"OggS") {
        return Some(".ogg");
    }
    if head.starts_with(b"RIFF") && head.len() >= 12 && &head[8..12] == b"WAVE" {
        return Some(".wav");
    }
    None
}

fn extension_from_content_type(content_type: Option<&str>) -> Option<&'static str> {
    let normalized = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "audio/mpeg" | "audio/mp3" => Some(".mp3"),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => Some(".m4a"),
        "audio/aac" => Some(".aac"),
        "audio/flac" | "audio/x-flac" => Some(".flac"),
        "audio/wav" | "audio/x-wav" => Some(".wav"),
        "audio/ogg" => Some(".ogg"),
        _ => None,
    }
}

// ------------------------------------------------------------------ 歌词

fn lyric_text_of(lyric: &Value) -> String {
    let original = lyric
        .pointer("/lrc/lyric")
        .and_then(Value::as_str)
        .unwrap_or("");
    let translation = lyric
        .pointer("/tlyric/lyric")
        .and_then(Value::as_str)
        .unwrap_or("");

    if original.trim().is_empty() {
        return translation.to_string();
    }
    if translation.trim().is_empty() {
        return original.to_string();
    }
    merge_lrc(original, translation)
}

/// 原文与翻译按时间戳合成一份 LRC（同一时间戳相邻两行），与上游 `mergeLyrics` 一致。
fn merge_lrc(original: &str, translation: &str) -> String {
    let original_map = parse_lrc_map(original);
    if original_map.is_empty() {
        // 没有原文（只有翻译）时直接给翻译，别返回空串。
        return translation.to_string();
    }

    let translated = parse_lrc_map(translation);
    let mut merged: Vec<(String, String, usize)> = Vec::new();

    for (index, (time, text)) in original_map.into_iter().enumerate() {
        merged.push((time.clone(), text, index * 2));
        if let Some(extra) = translated.get(&time) {
            merged.push((time, extra.clone(), index * 2 + 1));
        }
    }

    // 时间标签是零填充的 `[mm:ss.xxx]`，按字符串排序即按时间排序；
    // 同一时间戳保留「原文在前、翻译在后」。
    merged.sort_by(|left, right| left.0.cmp(&right.0).then(left.2.cmp(&right.2)));
    merged
        .into_iter()
        .map(|(time, text, _)| format!("{time}{text}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_lrc_map(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let tags = extract_time_tags(line);
        if tags.is_empty() {
            continue;
        }
        let content = strip_time_tags(line);
        if content.is_empty() {
            continue;
        }
        for tag in tags {
            map.insert(tag, content.clone());
        }
    }
    map
}

/// 抽出一行里所有的 `[mm:ss]` / `[mm:ss.xxx]` 时间标签（手写解析，避免为此引入正则依赖）。
fn extract_time_tags(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    let mut tags = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'[' {
            if let Some(offset) = line[index..].find(']') {
                let candidate = &line[index..index + offset + 1];
                if is_time_tag(candidate) {
                    tags.push(candidate.to_string());
                    index += offset + 1;
                    continue;
                }
            }
        }
        index += 1;
    }
    tags
}

/// 去掉行首行中的所有时间标签，剩下的就是歌词内容。
fn strip_time_tags(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut output = String::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'[' {
            if let Some(offset) = line[index..].find(']') {
                let candidate = &line[index..index + offset + 1];
                if is_time_tag(candidate) {
                    index += offset + 1;
                    continue;
                }
            }
        }
        // 按字符推进，别把多字节字符从中间切断。
        let Some(ch) = line[index..].chars().next() else {
            break;
        };
        output.push(ch);
        index += ch.len_utf8();
    }
    output.trim().to_string()
}

fn is_time_tag(tag: &str) -> bool {
    let Some(inner) = tag
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    let Some((minutes, rest)) = inner.split_once(':') else {
        return false;
    };
    if minutes.len() != 2 || !minutes.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let (seconds, fraction) = match rest.split_once('.') {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (rest, None),
    };
    if seconds.len() != 2 || !seconds.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if let Some(fraction) = fraction {
        if fraction.is_empty()
            || fraction.len() > 3
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return false;
        }
    }
    true
}

// ------------------------------------------------------------------ 小工具

fn artist_text(song: &Value) -> String {
    let names: Vec<String> = song
        .get("ar")
        .and_then(Value::as_array)
        .map(|artists| {
            artists
                .iter()
                .filter_map(|artist| artist.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    if names.is_empty() {
        "未知艺术家".to_string()
    } else {
        names.join("、")
    }
}

fn artist_array(song: &Value) -> Value {
    match song.get("ar").and_then(Value::as_array) {
        Some(list) if !list.is_empty() => Value::Array(list.clone()),
        _ => json!([{ "name": "本地音乐" }]),
    }
}

fn cover_url(song: &Value) -> String {
    song.get("picUrl")
        .and_then(Value::as_str)
        .or_else(|| song.pointer("/al/picUrl").and_then(Value::as_str))
        .filter(|url| !url.is_empty())
        .unwrap_or("/images/default_cover.png")
        .to_string()
}

fn album_object(song: &Value, pic_url: &str, song_name: &str) -> Value {
    match song.get("al") {
        Some(album) if album.is_object() => album.clone(),
        _ => json!({ "picUrl": pic_url, "name": song_name }),
    }
}

fn lyric_for_record(lyric: Option<Value>) -> Value {
    match lyric {
        Some(value) => {
            let serialized = value.to_string();
            if serialized.len() > LYRIC_RECORD_LIMIT {
                eprintln!(
                    "[download] 歌词对象 {} 字节，超过记录上限，不写进下载记录",
                    serialized.len()
                );
                Value::Null
            } else {
                value
            }
        }
        None => Value::Null,
    }
}

fn unique_suffix() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// 从「毫秒时间戳」算年份，够写标签的 year 字段用（不引入日期库）。
fn year_from_epoch_ms(epoch_ms: i64) -> Option<u32> {
    if epoch_ms <= 0 {
        return None;
    }
    let days = epoch_ms.div_euclid(86_400_000);
    // Howard Hinnant 的 civil_from_days：把「距 1970-01-01 的天数」换成公历年月日。
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let civil_year = if month <= 2 { year + 1 } else { year };
    u32::try_from(civil_year).ok()
}

fn is_pending(filename: &str) -> bool {
    PENDING
        .lock()
        .map(|list| list.iter().any(|item| item == filename))
        .unwrap_or(false)
}

fn mark_pending(filename: &str) {
    if let Ok(mut list) = PENDING.lock() {
        if !list.iter().any(|item| item == filename) {
            list.push(filename.to_string());
        }
    }
}

fn release_pending(filename: &str) {
    if let Ok(mut list) = PENDING.lock() {
        list.retain(|item| item != filename);
    }
}

fn finalize_lock() -> MutexGuard<'static, ()> {
    FINALIZE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn store_lock() -> MutexGuard<'static, ()> {
    STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ------------------------------------------------------------------ 已下载记录

/// 下载记录：文件放在 `<app_data>/media/downloads.json`。
///
/// 上游把 `downloadedSongs` 塞进主配置（`config.json`），这里单独放一个文件：
/// 下载记录带歌词对象，混进主配置会让每次 `get-store-value` 都变重，
/// 也会和渲染层的配置写入抢同一个文件。字段形状与上游保持一致。
#[derive(Default)]
struct DownloadStore {
    /// 键是文件绝对路径，值与上游 `newSongInfo` 同形状。
    songs: Map<String, Value>,
    history: Vec<Value>,
}

impl DownloadStore {
    fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            eprintln!(
                "[download] 下载记录解析失败，按空记录处理: {}",
                path.display()
            );
            return Self::default();
        };
        Self {
            songs: value
                .get("downloadedSongs")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            history: value
                .get("history")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                eprintln!("[download] 下载记录目录创建失败: {err}");
                return;
            }
        }
        let value = json!({
            "downloadedSongs": Value::Object(self.songs.clone()),
            "history": Value::Array(self.history.clone()),
        });
        let text = match serde_json::to_string_pretty(&value) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("[download] 下载记录序列化失败: {err}");
                return;
            }
        };
        // 先写临时文件再替换，避免进程被杀时留下半截 JSON。
        let temp = path.with_extension("json.tmp");
        if let Err(err) = fs::write(&temp, text) {
            eprintln!("[download] 下载记录写入失败: {err}");
            return;
        }
        if let Err(err) = fs::rename(&temp, path) {
            eprintln!("[download] 下载记录替换失败: {err}");
            let _ = fs::remove_file(&temp);
        }
    }
}

fn store_path(app: &AppHandle) -> PathBuf {
    media_dir(app).join("downloads.json")
}

fn load_store(app: &AppHandle) -> DownloadStore {
    DownloadStore::load(&store_path(app))
}

fn save_store(app: &AppHandle, store: &DownloadStore) {
    store.save(&store_path(app));
}

fn store_record(app: &AppHandle, path: &Path, record: &Value) {
    let _guard = store_lock();
    let mut store = load_store(app);
    store
        .songs
        .insert(path.to_string_lossy().to_string(), record.clone());
    store.history.insert(0, record.clone());
    if store.history.len() > HISTORY_LIMIT {
        store.history.truncate(HISTORY_LIMIT);
    }
    save_store(app, &store);
}

fn already_downloaded(app: &AppHandle, song_info: &Value) -> bool {
    let song_id = song_info.get("id").and_then(Value::as_i64).unwrap_or(0);
    if song_id == 0 {
        return false;
    }
    let store = load_store(app);
    store
        .songs
        .values()
        .any(|info| info.get("id").and_then(Value::as_i64) == Some(song_id))
}

/// `get-downloads-path`：优先返回配置里的下载目录，没配置就是系统下载目录。
pub fn downloads_path(app: &AppHandle, state: &AppState) -> Value {
    let config = state.config_copy();
    Value::String(
        paths::download_dir(app, &config)
            .to_string_lossy()
            .to_string(),
    )
}

/// `get-downloaded-music`：过滤掉文件已经不在的条目，按下载时间倒序返回。
pub fn downloaded_list(app: &AppHandle) -> Value {
    let _guard = store_lock();
    let mut store = load_store(app);

    let mut valid: Vec<Value> = Vec::new();
    store.songs.retain(|path, info| {
        if Path::new(path).exists() {
            valid.push(info.clone());
            true
        } else {
            false
        }
    });

    valid.sort_by(|left, right| {
        let left_time = left
            .get("downloadTime")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let right_time = right
            .get("downloadTime")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        right_time
            .partial_cmp(&left_time)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // 顺手把失效记录清掉，省得每次打开下载页都重算一遍。
    save_store(app, &store);
    Value::Array(valid)
}

/// 决定删除目标：下载记录里的路径放宽到「形状合法」即可（记录是本程序自己写的，
/// 换过下载目录之后旧目录里的文件仍要能删）；其余路径必须落在允许的根目录内。
fn delete_target(path: &str, recorded: bool, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let raw = Path::new(path);
    if recorded {
        paths::canonical_for_check(raw)
    } else {
        paths::ensure_within_roots(raw, roots)
    }
}

/// `delete-downloaded-music`：删文件 + 删记录（有同名的 `.lrc` 一起带走）。
///
/// 渲染层传来的路径一律当不可信输入：只允许删「下载记录里列出的文件」或
/// 「当前下载目录内」的文件，`.lrc` 走同一套校验。早期写法直接
/// `remove_file(渲染层给的路径)`，等于把任意文件删除能力交给了页面。
pub fn delete_downloaded(app: &AppHandle, args: &Value) -> Value {
    let Some(path) = ipc_util::str_at(args, 0) else {
        return Value::Bool(false);
    };
    if path.trim().is_empty() {
        return Value::Bool(false);
    }

    let config = config_snapshot(app);
    // 删除比「打开 / 查存在」更危险，根目录只给下载目录，不收缓存与数据目录。
    let roots = vec![paths::download_dir(app, &config)];

    let _guard = store_lock();
    let mut store = load_store(app);
    let recorded = store.songs.contains_key(path);

    let resolved = match delete_target(path, recorded, &roots) {
        Ok(resolved) => resolved,
        Err(err) => {
            eprintln!("[download] 拒绝删除 {path}: {err}");
            return Value::Bool(false);
        }
    };

    let mut removed = false;
    if resolved.exists() {
        match fs::remove_file(&resolved) {
            Ok(()) => removed = true,
            Err(err) => eprintln!("[download] 删除文件失败 {}: {err}", resolved.display()),
        }
    }

    // 记录无论文件在不在都要清：留着只会得到一条点不开的条目。
    // 键按渲染层传回的同一个字符串删，和 `store_record` 写入时一致。
    if store.songs.remove(path).is_some() {
        save_store(app, &store);
    }

    // 同名 `.lrc` 与主文件同目录：把「主文件所在目录」加进根目录再校验一次。
    // 这样换过下载目录后旧目录里的歌词也能清掉，而不会把校验放宽到该目录之外。
    let lrc_path = resolved.with_extension("lrc");
    let mut lrc_roots = roots.clone();
    if let Some(parent) = resolved.parent() {
        lrc_roots.push(parent.to_path_buf());
    }
    match paths::ensure_within_roots(&lrc_path, &lrc_roots) {
        Ok(lrc_resolved) => {
            if lrc_resolved.exists() {
                if let Err(err) = fs::remove_file(&lrc_resolved) {
                    eprintln!(
                        "[download] 删除歌词文件失败 {}: {err}",
                        lrc_resolved.display()
                    );
                }
            }
        }
        Err(err) => eprintln!("[download] 跳过歌词文件 {}: {err}", lrc_path.display()),
    }

    Value::Bool(removed)
}

/// `clear-downloaded-music`：只清记录，不动磁盘上的文件（与上游一致）。
pub fn clear_downloaded(app: &AppHandle) -> Value {
    let _guard = store_lock();
    let mut store = load_store(app);
    store.songs.clear();
    save_store(app, &store);
    Value::Bool(true)
}

/// `clear-downloads-history`：清下载历史（不影响已下载列表）。
pub fn clear_history(app: &AppHandle) -> bool {
    let _guard = store_lock();
    let mut store = load_store(app);
    store.history.clear();
    save_store(app, &store);
    true
}

/// `save-lyric-file`：把渲染层拼好的 LRC 存到下载目录，重名时自动加序号。
pub fn save_lyric_file(app: &AppHandle, args: &Value) -> Value {
    let payload = ipc_util::at(args, 0).cloned().unwrap_or(Value::Null);
    let filename = payload
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let content = payload
        .get("lrcContent")
        .and_then(Value::as_str)
        .unwrap_or("");

    if filename.is_empty() {
        return json!({ "success": false, "error": "缺少文件名" });
    }

    let config = config_snapshot(app);
    let dir = paths::download_dir(app, &config);
    if let Err(error) = paths::ensure_dir(&dir) {
        return json!({ "success": false, "error": error });
    }

    let base = paths::sanitize_filename(&filename);
    let mut target = dir.join(format!("{base}.lrc"));
    let mut counter = 1;
    while target.exists() && counter <= 999 {
        target = dir.join(format!("{base} ({counter}).lrc"));
        counter += 1;
    }

    match fs::write(&target, content) {
        Ok(()) => json!({ "success": true, "path": target.to_string_lossy() }),
        Err(err) => {
            eprintln!("[download] 保存歌词文件失败: {err}");
            json!({ "success": false, "error": err.to_string() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_recognizes_common_containers() {
        assert_eq!(sniff_extension(b"ID3\x04\x00\x00"), Some(".mp3"));
        assert_eq!(sniff_extension(&[0xFF, 0xFB, 0x90, 0x00]), Some(".mp3"));
        assert_eq!(sniff_extension(b"fLaC\x00\x00\x00\x22"), Some(".flac"));
        assert_eq!(sniff_extension(b"\x00\x00\x00\x20ftypM4A "), Some(".m4a"));
        assert_eq!(sniff_extension(b"OggS\x00\x02"), Some(".ogg"));
        assert_eq!(
            sniff_extension(b"RIFF\x24\x08\x00\x00WAVEfmt "),
            Some(".wav")
        );
        assert_eq!(sniff_extension(b"nonsense"), None);
        // 太短的头不能越界读取。
        assert_eq!(sniff_extension(&[0xFF]), None);
        assert_eq!(sniff_extension(b""), None);
    }

    #[test]
    fn detect_extension_reads_real_file_header() {
        let path = std::env::temp_dir().join("amp-media-test-ext.bin");

        std::fs::write(&path, b"fLaC\x00\x00\x00\x22payload").unwrap();
        // 文件头说了算：即使渲染层说这是 mp3，也要按 flac 落盘。
        assert_eq!(detect_extension(&path, None, "mp3"), ".flac");

        std::fs::write(&path, b"not-an-audio-header").unwrap();
        // 文件头认不出时用 Content-Type。
        assert_eq!(detect_extension(&path, Some("audio/mp4"), ""), ".m4a");
        // 都没有时用渲染层给的 type。
        assert_eq!(detect_extension(&path, None, "flac"), ".flac");
        // 完全没法判断时退回 mp3，与上游一致。
        assert_eq!(detect_extension(&path, None, ""), ".mp3");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn content_type_maps_to_extension() {
        assert_eq!(
            extension_from_content_type(Some("audio/mpeg")),
            Some(".mp3")
        );
        assert_eq!(
            extension_from_content_type(Some("audio/mp4; charset=binary")),
            Some(".m4a")
        );
        assert_eq!(
            extension_from_content_type(Some("audio/flac")),
            Some(".flac")
        );
        assert_eq!(extension_from_content_type(Some("application/json")), None);
        assert_eq!(extension_from_content_type(None), None);
    }

    #[test]
    fn detect_extension_falls_back_for_non_audio_type() {
        let path = std::env::temp_dir().join("amp-media-test-ext-fallback.bin");
        std::fs::write(&path, b"not-an-audio-header").unwrap();

        // 白名单内的扩展名（大小写不敏感）照用。
        assert_eq!(detect_extension(&path, None, "FLAC"), ".flac");
        assert_eq!(detect_extension(&path, None, ".ape"), ".ape");
        // 白名单之外的一律回退 mp3，渲染层塞不进任意字符串。
        assert_eq!(detect_extension(&path, None, "exe"), ".mp3");
        assert_eq!(detect_extension(&path, None, "../../evil"), ".mp3");
        assert_eq!(detect_extension(&path, None, "mp3/../mp3"), ".mp3");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn delete_target_allows_records_but_not_arbitrary_paths() {
        let root = std::env::temp_dir().join("amp-media-test-delete-roots");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let inside = root.join("a.mp3");
        fs::write(&inside, b"x").unwrap();
        let roots = vec![root.clone()];

        // 下载目录内的文件：放行。
        assert!(delete_target(&inside.to_string_lossy(), false, &roots).is_ok());
        // 记录里列出的文件可能在别的目录（换过下载目录），放行。
        let elsewhere = std::env::temp_dir().join("amp-media-test-delete-elsewhere.mp3");
        assert!(delete_target(&elsewhere.to_string_lossy(), true, &roots).is_ok());
        // 既不在记录里也不在下载目录内：拒绝。
        assert!(delete_target(&elsewhere.to_string_lossy(), false, &roots).is_err());
        // 记录路径也要形状合法，UNC 一律拒绝。
        assert!(delete_target(r"\\server\share\b.mp3", true, &roots).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn time_tags_are_parsed_and_stripped() {
        assert!(is_time_tag("[00:01.00]"));
        assert!(is_time_tag("[12:34]"));
        assert!(!is_time_tag("[00:01.0000]"));
        assert!(!is_time_tag("[1:02]"));
        // 不带小数的 [mm:ss] 是合法 LRC 时间标签（上游正则同样认）。
        assert!(is_time_tag("[00:01]"));

        assert_eq!(
            extract_time_tags("[00:01.00][00:02.00]hello"),
            vec!["[00:01.00]".to_string(), "[00:02.00]".to_string()]
        );
        assert_eq!(strip_time_tags("[00:01.00]hello [00:02.00]"), "hello");
        // 非时间标签（比如 [ti:歌名]）要保留成歌词内容。
        assert_eq!(strip_time_tags("[ti:晴天]"), "[ti:晴天]");
    }

    #[test]
    fn merge_lrc_keeps_original_before_translation() {
        let original = "[00:02.00]world\n[00:01.00]hello";
        let translation = "[00:01.00]你好";
        assert_eq!(
            merge_lrc(original, translation),
            "[00:01.00]hello\n[00:01.00]你好\n[00:02.00]world"
        );
    }

    #[test]
    fn merge_lrc_handles_missing_translation() {
        assert_eq!(merge_lrc("[00:01.00]hello", ""), "[00:01.00]hello");
        assert_eq!(merge_lrc("", "[00:01.00]你好"), "[00:01.00]你好");
    }

    #[test]
    fn lyric_text_prefers_merged_when_translation_exists() {
        let lyric = json!({
            "lrc": { "lyric": "[00:01.00]hello" },
            "tlyric": { "lyric": "[00:01.00]你好" },
        });
        assert_eq!(lyric_text_of(&lyric), "[00:01.00]hello\n[00:01.00]你好");
        assert_eq!(lyric_text_of(&json!({})), "");
        assert_eq!(
            lyric_text_of(&json!({ "tlyric": { "lyric": "[00:01.00]你好" } })),
            "[00:01.00]你好"
        );
    }

    #[test]
    fn year_from_epoch_ms_is_civil_year() {
        assert_eq!(year_from_epoch_ms(0), None);
        assert_eq!(year_from_epoch_ms(-1), None);
        assert_eq!(year_from_epoch_ms(1_700_000_000_000), Some(2023));
        assert_eq!(year_from_epoch_ms(946_684_800_000), Some(2000));
        assert_eq!(year_from_epoch_ms(1_767_225_600_000), Some(2026));
    }

    #[test]
    fn progress_never_reports_complete_early() {
        assert_eq!(progress_percent(0, 1000), 0);
        assert_eq!(progress_percent(999, 1000), 99);
        assert_eq!(progress_percent(1000, 1000), 99);
        assert_eq!(progress_percent(2000, 1000), 99);
        // 不知道总大小时不瞎猜。
        assert_eq!(progress_percent(500, 0), 0);
    }

    #[test]
    fn data_url_decodes_cover() {
        let encoded = BASE64.encode(b"fake-image");
        let (mime, bytes) = decode_data_url(&format!("image/jpeg;base64,{encoded}")).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert_eq!(bytes, b"fake-image");
        assert!(decode_data_url("not-a-data-url").is_none());
    }

    #[test]
    fn artist_text_joins_with_ideographic_comma() {
        let song = json!({ "ar": [{ "name": "周杰伦" }, { "name": "费玉清" }] });
        assert_eq!(artist_text(&song), "周杰伦、费玉清");
        assert_eq!(artist_text(&json!({})), "未知艺术家");
    }

    #[test]
    fn download_store_round_trips_songs_and_history() {
        let dir = std::env::temp_dir().join("amp-media-test-store");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("downloads.json");

        let mut store = DownloadStore::default();
        let record = json!({
            "id": 42,
            "name": "晴天",
            "filename": "晴天 - 周杰伦",
            "path": r"D:\music\晴天 - 周杰伦.mp3",
            "downloadTime": 1_700_000_000_000_i64,
        });
        store
            .songs
            .insert(record["path"].as_str().unwrap().to_string(), record.clone());
        store.history.push(record.clone());
        store.save(&path);

        let loaded = DownloadStore::load(&path);
        assert_eq!(loaded.songs.len(), 1);
        assert_eq!(loaded.history.len(), 1);
        assert_eq!(
            loaded
                .songs
                .values()
                .next()
                .and_then(|info| info.get("id"))
                .and_then(Value::as_i64),
            Some(42)
        );

        // 坏文件不能让读取直接 panic 或丢光数据以外的行为，按空记录处理。
        fs::write(&path, b"{not json").unwrap();
        let broken = DownloadStore::load(&path);
        assert!(broken.songs.is_empty());
        assert!(broken.history.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
