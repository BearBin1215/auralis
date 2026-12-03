//! 咪咕：搜索用 `MIGUM3.0/content/search_all.do`，取址用老的
//! `MIGUM2.0/content/sub/listenSong.do`。后者不返回 JSON，而是回一个 302/305，
//! 真正的直链在响应头的 `Location` 里（`freetyst.nf.migu.cn` 上的 mp3）。
//!
//! 两个接口都不需要 Cookie、签名或特殊请求头，但取址必须关闭自动跳转，
//! 否则客户端会顺着 302 把整个音频文件当成响应体拉下来。

use serde_json::Value;

use super::{
    get_json, get_location, match_score, probe_size, Budget, Resolved, SongQuery, MAX_CANDIDATES,
};

const SEARCH_API: &str = "https://app.c.nf.migu.cn/MIGUM3.0/v1.0/content/search_all.do";
const LISTEN_API: &str = "https://app.c.nf.migu.cn/MIGUM2.0/v1.0/content/sub/listenSong.do";

struct Candidate {
    content_id: String,
    copyright_id: String,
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
        .get("songResultData")
        .and_then(|data| data.get("result"))
        .and_then(Value::as_array)?;
    Some(list.iter().filter_map(candidate_from_json).collect())
}

fn search_url(keyword: &str) -> String {
    format!(
        "{SEARCH_API}?isCopyright=1&text={}&pageNo=1&pageSize=10&searchSwitch={}",
        urlencoding::encode(keyword),
        // `{"song":1}` 只让结果里出现单曲，避免歌手/专辑条目混进来。
        urlencoding::encode("{\"song\":1}")
    )
}

/// `toneFlag` 用 HQ：本机实测匿名请求拿到的仍是 128kbps 左右的 mp3，
/// 换 SQ/PQ/LQ 返回的文件完全一样，所以固定 HQ，不需要再探测音质。
fn listen_url(content_id: &str, copyright_id: &str) -> String {
    format!(
        "{LISTEN_API}?toneFlag=HQ&netType=00&ua=Android_migu&version=5.0.9&text=0&resourceType=2\
         &copyrightId={}&contentId={}&channel=0",
        urlencoding::encode(copyright_id),
        urlencoding::encode(content_id)
    )
}

fn resolve_candidate(candidate: &Candidate, budget: &Budget) -> Option<Resolved> {
    if candidate.content_id.is_empty() || candidate.copyright_id.is_empty() {
        return None;
    }
    // 取 302/305 上的 Location，注意这里不能跟随跳转。
    let url = get_location(
        &listen_url(&candidate.content_id, &candidate.copyright_id),
        budget,
    )?
    .trim()
    .to_string();
    if !url.starts_with("http") {
        return None;
    }
    let size = probe_size(&url, budget).unwrap_or(0);
    Some(Resolved {
        url,
        br: 128_000,
        size,
    })
}

fn candidate_from_json(value: &Value) -> Option<Candidate> {
    let content_id = value.get("contentId").and_then(Value::as_str)?.to_string();
    if content_id.is_empty() {
        return None;
    }
    let copyright_id = value
        .get("copyrightId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(Candidate {
        content_id,
        copyright_id,
        name: value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        artist: join_singers(value.get("singers")),
        album: first_album(value.get("albums")),
    })
}

/// 咪咕的歌手是 `singers: [{id, name}]`，拼成 `A/B` 交给匹配函数。
fn join_singers(singers: Option<&Value>) -> String {
    let Some(list) = singers.and_then(Value::as_array) else {
        return String::new();
    };
    list.iter()
        .filter_map(|singer| singer.get("name").and_then(Value::as_str))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

fn first_album(albums: Option<&Value>) -> String {
    albums
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .and_then(|album| album.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实接口返回的单曲结构（截断，只保留匹配用到的字段）。
    const SAMPLE: &str = r#"{
        "code": "000000",
        "info": "成功",
        "songResultData": {
            "totalCount": "278",
            "result": [{
                "id": "1113200233",
                "resourceType": "2",
                "contentId": "600913000002601091",
                "copyrightId": "63372200381",
                "name": "起风了",
                "singers": [{"id": "1111563990", "name": "买辣椒也用券"}],
                "albums": [{"id": "1115083587", "name": "起风了", "type": "1"}],
                "chargeAuditions": "0"
            }]
        }
    }"#;

    #[test]
    fn parse_search_result_reads_singers_and_album() {
        let value = serde_json::from_str::<Value>(SAMPLE);
        assert!(value.is_ok());
        let Some(value) = value.ok() else { return };
        let list = value
            .get("songResultData")
            .and_then(|data| data.get("result"))
            .and_then(Value::as_array);
        assert!(list.is_some());
        let candidates: Vec<Candidate> = list
            .map(|list| list.iter().filter_map(candidate_from_json).collect())
            .unwrap_or_default();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].content_id, "600913000002601091");
        assert_eq!(candidates[0].artist, "买辣椒也用券");
        assert_eq!(candidates[0].album, "起风了");
    }

    #[test]
    fn urls_encode_keyword_and_keep_required_params() {
        let url = search_url("起风了 买辣椒也用券");
        assert!(url.starts_with("https://app.c.nf.migu.cn/MIGUM3.0/v1.0/content/search_all.do?"));
        assert!(url.contains("%E8%B5%B7%E9%A3%8E%E4%BA%86"));
        assert!(!url.contains(' '));
        assert!(url.contains("isCopyright=1"));
        assert!(url.contains("searchSwitch=%7B%22song%22%3A1%7D"));

        let listen = listen_url("600913000002601091", "63372200381");
        assert!(listen.contains("contentId=600913000002601091"));
        assert!(listen.contains("copyrightId=63372200381"));
        assert!(listen.contains("toneFlag=HQ"));
        assert!(listen.contains("resourceType=2"));
    }
}
