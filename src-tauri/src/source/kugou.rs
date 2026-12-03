//! 酷狗：搜索用 `mobilecdn.kugou.com/api/v3/search/song`（标准 JSON），
//! 取址用老移动端的 `m.kugou.com/app/i/getSongInfo.php?cmd=playInfo`。
//!
//! 免费曲目直接返回 `url`；VIP/付费曲目返回空 `url` 并在 `error` 里写「需要付费」，
//! 这种情况按该曲目失败处理，继续试下一个同名候选或下一个平台。
//! 两个接口都不需要 Cookie 或签名，直链（`sharefs.kugou.com`）也不需要特殊请求头。

use serde_json::Value;

use super::{get_json, match_score, probe_size, Budget, Resolved, SongQuery, MAX_CANDIDATES};

const SEARCH_API: &str = "http://mobilecdn.kugou.com/api/v3/search/song";
const PLAY_API: &str = "http://m.kugou.com/app/i/getSongInfo.php";

struct Candidate {
    hash: String,
    name: String,
    artist: String,
    album: String,
}

pub(crate) fn resolve(query: &SongQuery, budget: &Budget) -> Option<Resolved> {
    let candidates = search(query, budget)?;

    let mut ranked: Vec<(i32, &Candidate)> = candidates
        .iter()
        .filter_map(|candidate| {
            match_score(
                &candidate.name,
                &candidate.artist,
                Some(candidate.album.as_str()),
                query,
            )
            .map(|score| (score, candidate))
        })
        .collect();
    ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));

    for (_, candidate) in ranked.iter().take(MAX_CANDIDATES) {
        if budget.remaining().is_none() {
            break;
        }
        if let Some(resolved) = resolve_candidate(candidate, budget) {
            return Some(resolved);
        }
    }
    None
}

fn search(query: &SongQuery, budget: &Budget) -> Option<Vec<Candidate>> {
    let keyword = match query.artists.first() {
        Some(artist) if !artist.is_empty() => format!("{} {}", query.name, artist),
        _ => query.name.clone(),
    };
    let value = get_json(&search_url(&keyword), budget)?;
    let list = value
        .get("data")
        .and_then(|data| data.get("info"))
        .and_then(Value::as_array)?;
    Some(list.iter().filter_map(candidate_from_json).collect())
}

fn search_url(keyword: &str) -> String {
    format!(
        "{SEARCH_API}?format=json&keyword={}&page=1&pagesize=10&showtype=1",
        urlencoding::encode(keyword)
    )
}

fn play_url(hash: &str) -> String {
    format!("{PLAY_API}?cmd=playInfo&hash={}", urlencoding::encode(hash))
}

fn resolve_candidate(candidate: &Candidate, budget: &Budget) -> Option<Resolved> {
    if candidate.hash.is_empty() {
        return None;
    }
    let value = get_json(&play_url(&candidate.hash), budget)?;
    let url = playback_url(&value)?;
    // 酷狗正常会给出 bitRate / fileSize；缺了再探一次文件长度。
    let br = value
        .get("bitRate")
        .and_then(Value::as_u64)
        .filter(|rate| *rate > 0)
        .unwrap_or(128)
        * 1000;
    let size = match value.get("fileSize").and_then(Value::as_u64) {
        Some(size) if size > 0 => size,
        _ => probe_size(&url, budget).unwrap_or(0),
    };
    Some(Resolved { url, br, size })
}

/// 取可播放直链：优先 `url`，付费接口有时把可用地址塞在 `backup_url` 里。
fn playback_url(value: &Value) -> Option<String> {
    if let Some(url) = value
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| url.starts_with("http"))
    {
        return Some(url.to_string());
    }
    let backup = value.get("backup_url").and_then(Value::as_object)?;
    backup
        .values()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|url| url.starts_with("http"))
        .map(str::to_string)
}

fn candidate_from_json(value: &Value) -> Option<Candidate> {
    let hash = value
        .get("hash")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if hash.is_empty() {
        return None;
    }
    Some(Candidate {
        hash,
        name: value
            .get("songname")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        artist: value
            .get("singername")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        album: value
            .get("album_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实搜索接口返回的片段（截断）；付费曲目 `pay_type` 为 3，免费为 0。
    const SAMPLE: &str = r#"{
        "status": 1,
        "errcode": 0,
        "data": {
            "total": 480,
            "info": [{
                "hash": "1b742d449f9fc81c029b676814147c49",
                "songname": "起风了",
                "singername": "买辣椒也用券",
                "album_name": "起风了 (旧版)",
                "album_id": "53303903",
                "duration": 312,
                "pay_type": 3,
                "bitrate": 128
            }, {
                "hash": "efec0563692caf94c184248b1d83227f",
                "songname": "海阔天空",
                "singername": "BEYOND",
                "album_name": "海阔天空",
                "duration": 312,
                "pay_type": 0,
                "bitrate": 128
            }]
        }
    }"#;

    #[test]
    fn parse_search_result_reads_hash_and_singer() {
        let value = serde_json::from_str::<Value>(SAMPLE);
        assert!(value.is_ok());
        let Some(value) = value.ok() else { return };
        let list = value
            .get("data")
            .and_then(|data| data.get("info"))
            .and_then(Value::as_array);
        let candidates: Vec<Candidate> = list
            .map(|list| list.iter().filter_map(candidate_from_json).collect())
            .unwrap_or_default();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].hash, "1b742d449f9fc81c029b676814147c49");
        assert_eq!(candidates[0].artist, "买辣椒也用券");
        assert_eq!(candidates[1].name, "海阔天空");
    }

    #[test]
    fn playback_url_handles_paid_and_backup_shapes() {
        let paid = serde_json::json!({ "url": "", "error": "需要付费", "backup_url": {} });
        assert!(playback_url(&paid).is_none());

        let with_backup = serde_json::json!({
            "url": "",
            "backup_url": { "0": "https://sharefs.kugou.com/a.mp3" }
        });
        assert_eq!(
            playback_url(&with_backup).as_deref(),
            Some("https://sharefs.kugou.com/a.mp3")
        );

        let normal = serde_json::json!({ "url": "https://sharefs.kugou.com/b.mp3" });
        assert_eq!(
            playback_url(&normal).as_deref(),
            Some("https://sharefs.kugou.com/b.mp3")
        );
    }

    #[test]
    fn urls_are_built_with_encoded_keyword() {
        let url = search_url("起风了 买辣椒也用券");
        assert!(url.starts_with("http://mobilecdn.kugou.com/api/v3/search/song?"));
        assert!(url.contains("%E8%B5%B7%E9%A3%8E%E4%BA%86"));
        assert!(!url.contains(' '));
        assert!(url.contains("pagesize=10"));

        assert_eq!(
            play_url("1b742d449f9fc81c029b676814147c49"),
            "http://m.kugou.com/app/i/getSongInfo.php?cmd=playInfo&hash=1b742d449f9fc81c029b676814147c49"
        );
    }
}
