//! 本地曲库：递归扫描目录、用 lofty 读标签 / 时长 / 内嵌封面。
//!
//! 字段形状必须与渲染层 `src/renderer/types/localMusic.ts` 的 `LocalMusicMeta` 完全一致
//! （filePath / title / artist / album / duration / cover / lyrics / fileSize / modifiedTime），
//! 否则 `useLocalMusicStore` 存进 IndexedDB 的数据会缺字段。
//!
//! 行为对齐上游 `main/modules/localMusicScanner.ts`：
//! - 单文件解析失败不抛错，退回「文件名当标题 + 未知艺术家 / 专辑」的兜底值；
//! - 内嵌封面超过 1 MiB 不返回（data URL 会大到撑爆 IndexedDB 记录）；
//! - 扫描时单个目录读不动只跳过，不中断整次扫描。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::prelude::{Accessor, ItemKey};
use serde_json::{json, Value};
use walkdir::WalkDir;

use crate::ipc_util;

/// 支持的音频扩展名，与渲染层 `SUPPORTED_AUDIO_FORMATS` 一致。
const SUPPORTED_EXTENSIONS: [&str; 6] = ["mp3", "flac", "wav", "ogg", "m4a", "aac"];
/// 内嵌封面上限；超过就不转 data URL。
const MAX_COVER_BYTES: usize = 1024 * 1024;
/// 元数据解析的并发上限，与上游的 `min(8, max(2, cpus))` 相同思路。
const MAX_PARSE_WORKERS: usize = 8;

/// `scan-local-music` / `scan-local-music-with-stats`。
///
/// `with_stats` 为真时返回 `[{path, modifiedTime}]`（渲染层用它做增量扫描），
/// 否则只返回路径字符串数组。出错时返回 `{error}`，形状与上游一致。
pub fn scan(args: &Value, with_stats: bool) -> Value {
    let folder = ipc_util::str_at(args, 0).unwrap_or("").trim().to_string();
    if folder.is_empty() {
        return json!({ "error": "未提供扫描目录" });
    }

    match collect_files(Path::new(&folder)) {
        Ok(files) => {
            let count = files.len();
            let list: Vec<Value> = files
                .into_iter()
                .map(|(path, modified_time)| {
                    if with_stats {
                        json!({
                            "path": path.to_string_lossy(),
                            "modifiedTime": modified_time,
                        })
                    } else {
                        Value::String(path.to_string_lossy().to_string())
                    }
                })
                .collect();
            json!({ "files": list, "count": count })
        }
        Err(error) => json!({ "error": error }),
    }
}

/// 递归收集音频文件；返回 (路径, 修改时间毫秒)。
///
/// 排序是刻意的：目录遍历顺序依赖文件系统，排一下让增量扫描与日志都稳定可复现。
fn collect_files(root: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    if !root.exists() {
        return Err(format!("文件夹不存在: {}", root.display()));
    }
    if !root.is_dir() {
        return Err(format!("路径不是文件夹: {}", root.display()));
    }

    let mut files: Vec<(PathBuf, u64)> = Vec::new();
    // walkdir 默认会把读不动的目录作为 Err 返回，这里直接跳过，不打断整次扫描。
    for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if !is_supported_audio(path) {
            continue;
        }
        let modified_time = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0);
        files.push((path.to_path_buf(), modified_time));
    }

    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}

/// `parse-local-music-metadata`：批量解析，输入是文件路径数组。
pub fn parse_metadata(args: &Value) -> Value {
    let paths: Vec<String> = ipc_util::at(args, 0)
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    if paths.is_empty() {
        return json!([]);
    }
    Value::Array(parse_many(&paths))
}

/// 多线程解析：按块切分给若干线程，单文件失败只影响自己。
///
/// 用静态切块（`chunks_mut`）而不是共享下标，是为了让每个线程各自写自己那段结果，
/// 不需要额外的锁；代价是任务可能分得不均，但解析耗时主要由文件大小决定，
/// 随机分布的切块误差可以接受。
fn parse_many(paths: &[String]) -> Vec<Value> {
    let cores = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(2);
    let workers = cores.clamp(2, MAX_PARSE_WORKERS).min(paths.len());
    let chunk_size = paths.len().div_ceil(workers);

    let mut results: Vec<Value> = vec![Value::Null; paths.len()];
    std::thread::scope(|scope| {
        for (chunk, slot) in paths.chunks(chunk_size).zip(results.chunks_mut(chunk_size)) {
            scope.spawn(move || {
                for (offset, path) in chunk.iter().enumerate() {
                    slot[offset] = parse_one(Path::new(path));
                }
            });
        }
    });
    results
}

/// 解析单个文件；任何失败都退回兜底值。
pub(crate) fn parse_one(path: &Path) -> Value {
    let (file_size, modified_time) = fs::metadata(path)
        .map(|metadata| {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_millis() as u64)
                .unwrap_or(0);
            (metadata.len(), modified)
        })
        .unwrap_or((0, 0));

    let fallback_title = title_from_path(path);
    let mut title = fallback_title.clone();
    let mut artist = "未知艺术家".to_string();
    let mut album = "未知专辑".to_string();
    let mut duration: u64 = 0;
    let mut cover = Value::Null;
    let mut lyrics = Value::Null;

    // 解析失败（文件损坏、格式不支持标签）不算错误：用兜底值继续。
    if let Ok(tagged) = lofty::read_from_path(path) {
        duration = tagged.properties().duration().as_millis() as u64;
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(value) = tag.title().filter(|text| !text.trim().is_empty()) {
                title = value.to_string();
            }
            if let Some(value) = tag.artist().filter(|text| !text.trim().is_empty()) {
                artist = value.to_string();
            }
            if let Some(value) = tag.album().filter(|text| !text.trim().is_empty()) {
                album = value.to_string();
            }
            if let Some(picture) = tag.pictures().first() {
                cover = cover_to_data_url(
                    picture.mime_type().map(|mime| mime.as_str()),
                    picture.data(),
                )
                .map(Value::String)
                .unwrap_or(Value::Null);
            }
            if let Some(text) = tag.get_string(&ItemKey::Lyrics) {
                if !text.trim().is_empty() {
                    lyrics = Value::String(text.to_string());
                }
            }
        }
    }

    json!({
        "filePath": path.to_string_lossy(),
        "title": title,
        "artist": artist,
        "album": album,
        "duration": duration,
        "cover": cover,
        "lyrics": lyrics,
        "fileSize": file_size,
        "modifiedTime": modified_time,
    })
}

/// 扩展名是否在支持列表里。
pub(crate) fn is_supported_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| SUPPORTED_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// 从路径取「去目录、去扩展名」的标题，作为标签缺失时的兜底。
fn title_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

/// 把内嵌封面转成 `data:<mime>;base64,<...>`。
fn cover_to_data_url(mime: Option<&str>, data: &[u8]) -> Option<String> {
    if data.is_empty() || data.len() > MAX_COVER_BYTES {
        return None;
    }
    let mime = mime
        .filter(|value| !value.is_empty())
        .unwrap_or("image/jpeg");
    Some(format!("data:{mime};base64,{}", BASE64.encode(data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_extensions_are_matched_case_insensitively() {
        assert!(is_supported_audio(Path::new(r"D:\music\a.mp3")));
        assert!(is_supported_audio(Path::new(r"D:\music\a.FLAC")));
        assert!(is_supported_audio(Path::new(r"D:\music\a.m4a")));
        assert!(!is_supported_audio(Path::new(r"D:\music\a.txt")));
        assert!(!is_supported_audio(Path::new(r"D:\music\no-extension")));
    }

    #[test]
    fn title_falls_back_to_file_stem() {
        assert_eq!(title_from_path(Path::new(r"D:\music\晴天.mp3")), "晴天");
        assert_eq!(
            title_from_path(Path::new(r"D:\music\A.B - C.flac")),
            "A.B - C"
        );
    }

    #[test]
    fn cover_is_encoded_as_data_url() {
        let url = cover_to_data_url(Some("image/png"), b"abc").unwrap();
        assert_eq!(url, "data:image/png;base64,YWJj");
        // 没有 mime 时按 jpeg 兜底，与上游一致。
        let fallback = cover_to_data_url(None, b"abc").unwrap();
        assert!(fallback.starts_with("data:image/jpeg;base64,"));
        assert!(cover_to_data_url(Some("image/jpeg"), &[]).is_none());
    }

    #[test]
    fn oversized_cover_is_dropped() {
        let big = vec![0u8; MAX_COVER_BYTES + 1];
        assert!(cover_to_data_url(Some("image/jpeg"), &big).is_none());
    }

    #[test]
    fn scan_reports_missing_folder() {
        let value = scan(&json!(["D:/definitely-not-exists-auralis-test"]), false);
        assert!(value.get("error").is_some());
    }

    #[test]
    fn scan_without_folder_reports_error() {
        let value = scan(&json!([]), true);
        assert_eq!(
            value.get("error").and_then(Value::as_str),
            Some("未提供扫描目录")
        );
    }

    /// 造一个 0.1 秒的静音 WAV，用来端到端验证「扫描 -> lofty 读时长 -> 输出字段形状」。
    fn write_test_wav(path: &Path) {
        use std::io::Write;

        let sample_rate: u32 = 8_000;
        let samples: u32 = 800;
        let data_len: u32 = samples * 2;
        let mut file = fs::File::create(path).unwrap();
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + data_len).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap();
        file.write_all(&sample_rate.to_le_bytes()).unwrap();
        file.write_all(&(sample_rate * 2).to_le_bytes()).unwrap();
        file.write_all(&2u16.to_le_bytes()).unwrap();
        file.write_all(&16u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&data_len.to_le_bytes()).unwrap();
        file.write_all(&vec![0u8; data_len as usize]).unwrap();
    }

    #[test]
    fn parse_one_reads_real_wav_and_keeps_meta_shape() {
        let dir = std::env::temp_dir().join("auralis-media-test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auralis-media-test-tone.wav");
        write_test_wav(&path);

        let meta = parse_one(&path);
        // 字段名必须与渲染层 LocalMusicMeta 完全一致。
        for field in [
            "filePath",
            "title",
            "artist",
            "album",
            "duration",
            "cover",
            "lyrics",
            "fileSize",
            "modifiedTime",
        ] {
            assert!(meta.get(field).is_some(), "缺字段: {field}");
        }
        assert_eq!(
            meta.get("filePath").and_then(Value::as_str),
            Some(path.to_string_lossy().as_ref())
        );
        // 没有标签时用文件名兜底。
        assert_eq!(
            meta.get("title").and_then(Value::as_str),
            Some("auralis-media-test-tone")
        );
        assert!(meta.get("duration").and_then(Value::as_u64).unwrap() > 0);
        assert!(meta.get("cover").is_some_and(Value::is_null));
        assert!(meta.get("fileSize").and_then(Value::as_u64).unwrap() > 0);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn scan_finds_wav_and_reports_modified_time() {
        let dir = std::env::temp_dir().join("auralis-media-test-scan");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        let nested = dir.join("sub").join("nested.wav");
        write_test_wav(&nested);
        fs::write(dir.join("ignore.txt"), b"not audio").unwrap();

        let plain = scan(&json!([dir.to_string_lossy()]), false);
        assert_eq!(plain.get("count").and_then(Value::as_u64), Some(1));
        assert_eq!(
            plain.pointer("/files/0").and_then(Value::as_str),
            Some(nested.to_string_lossy().as_ref())
        );

        let with_stats = scan(&json!([dir.to_string_lossy()]), true);
        assert_eq!(with_stats.get("count").and_then(Value::as_u64), Some(1));
        assert!(
            with_stats
                .pointer("/files/0/modifiedTime")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                > 0
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
