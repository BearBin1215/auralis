//! 酷我：搜索用老的 `search.kuwo.cn/r.s` 接口，取址用 `antiserver.kuwo.cn` 的
//! `convert_url`。两点都不需要 Cookie / 签名，返回的是可以直接下载的 mp3 直链。
//!
//! 搜索接口返回的是「单引号当引号」的伪 JSON，主路径把单引号换成双引号交给 serde，
//! 歌名里带英文单引号时会破坏这种替换，所以留了一条逐字段扫描的兜底路径。

use serde_json::Value;

use super::{get_text, match_score, probe_size, Budget, Resolved, SongQuery, MAX_CANDIDATES};

const SEARCH_API: &str = "http://search.kuwo.cn/r.s";
const ANTI_API: &str = "http://antiserver.kuwo.cn/anti.s";

struct Candidate {
    rid: String,
    name: String,
    artist: String,
    album: String,
    formats: String,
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
    let text = get_text(&search_url(&keyword), budget)?;
    Some(parse_abslist(&text))
}

/// 搜索地址；关键词里中文与空格都要转义。
fn search_url(keyword: &str) -> String {
    format!(
        "{SEARCH_API}?all={}&ft=music&itemset=web_2013&client=kt&pn=0&rn=10&rformat=json&encoding=utf8",
        urlencoding::encode(keyword)
    )
}

/// 取址地址；`rid` 是纯数字，酷我的惯例是在前面拼 `MUSIC_`。
fn anti_url(rid: &str) -> String {
    format!("{ANTI_API}?type=convert_url&format=mp3&response=url&rid=MUSIC_{rid}")
}

fn resolve_candidate(candidate: &Candidate, budget: &Budget) -> Option<Resolved> {
    // 完全没有 mp3 格式的曲目，antiserver 只会回一句「refuse request!」，不必浪费一次请求。
    if !candidate.formats.contains("MP3") {
        return None;
    }
    let url = get_text(&anti_url(&candidate.rid), budget)?
        .trim()
        .to_string();
    if !url.starts_with("http") {
        return None;
    }
    // 探测文件长度，顺带确认直链真能下载；探不到就按 0 处理，不影响播放。
    let size = probe_size(&url, budget).unwrap_or(0);
    Some(Resolved {
        url,
        // antiserver 的 `format=mp3` 固定给 128kbps 的 mp3。
        br: 128_000,
        size,
    })
}

/// 解析伪 JSON 形式的搜索结果。
fn parse_abslist(text: &str) -> Vec<Candidate> {
    let swapped = text.replace('\'', "\"");
    if let Ok(value) = serde_json::from_str::<Value>(&swapped) {
        if let Some(list) = value.get("abslist").and_then(Value::as_array) {
            let parsed: Vec<Candidate> = list.iter().filter_map(candidate_from_json).collect();
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    scan_abslist(text)
}

fn candidate_from_json(value: &Value) -> Option<Candidate> {
    let raw_rid = value
        .get("MUSICRID")
        .and_then(Value::as_str)
        .or_else(|| value.get("DC_TARGETID").and_then(Value::as_str))?;
    let rid = raw_rid.trim().trim_start_matches("MUSIC_").to_string();
    if rid.is_empty() {
        return None;
    }
    Some(Candidate {
        rid,
        name: json_text(value, "SONGNAME"),
        artist: json_text(value, "ARTIST"),
        album: json_text(value, "ALBUM"),
        formats: json_text(value, "FORMATS"),
    })
}

fn json_text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// 兜底路径：直接按 `'KEY':'value'` 的形态逐字段扫，不依赖整体 JSON 合法。
fn scan_abslist(text: &str) -> Vec<Candidate> {
    split_abslist_objects(text)
        .iter()
        .filter_map(|block| {
            let raw_rid =
                scan_field(block, "MUSICRID").or_else(|| scan_field(block, "DC_TARGETID"))?;
            let rid = raw_rid.trim().trim_start_matches("MUSIC_").to_string();
            if rid.is_empty() {
                return None;
            }
            Some(Candidate {
                rid,
                name: scan_field(block, "SONGNAME").unwrap_or_default(),
                artist: scan_field(block, "ARTIST").unwrap_or_default(),
                album: scan_field(block, "ALBUM").unwrap_or_default(),
                formats: scan_field(block, "FORMATS").unwrap_or_default(),
            })
        })
        .collect()
}

/// 把 `abslist:[...]` 里的每个 `{...}` 对象切出来；大括号配对即一个对象。
fn split_abslist_objects(text: &str) -> Vec<String> {
    let Some(start) = text.find("abslist") else {
        return Vec::new();
    };
    let slice = &text[start..];
    let mut depth = 0i32;
    let mut object_start: Option<usize> = None;
    let mut blocks: Vec<String> = Vec::new();
    for (index, ch) in slice.char_indices() {
        match ch {
            '{' => {
                if depth == 0 {
                    object_start = Some(index);
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    if let Some(begin) = object_start.take() {
                        blocks.push(slice[begin..=index].to_string());
                    }
                }
                depth = depth.max(0);
            }
            _ => {}
        }
    }
    blocks
}

/// 从伪 JSON 对象块里取一个字段；值以 `'` 结尾，后面紧跟 `,` 或 `}`。
fn scan_field(block: &str, key: &str) -> Option<String> {
    let marker = format!("'{key}':'");
    let start = block.find(&marker)? + marker.len();
    let rest = &block[start..];
    let mut out = String::new();
    for (index, ch) in rest.char_indices() {
        if ch == '\'' {
            let following = rest[index + 1..].trim_start();
            if following.starts_with(',') || following.starts_with('}') {
                return Some(out);
            }
        }
        out.push(ch);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实接口返回的片段（截断）；酷我用单引号、`&nbsp;`、`\u0026` 这些写法都要能吃下。
    const SAMPLE: &str = "{'HIT':'3127','abslist':[{'ALBUM':'起风了&nbsp;(旧版)',\
'ARTIST':'买辣椒也用券','DC_TARGETID':'26445261','DURATION':'312',\
'FORMATS':'AAC48|ALFLAC|MP3128|MP3H|WMA128','MUSICRID':'MUSIC_26445261','SONGNAME':'起风了'},\
{'ALBUM':'起风了','ARTIST':'黄子弘凡\\u0026江皓南','DC_TARGETID':'481642973',\
'FORMATS':'AAC48|MP3128','MUSICRID':'MUSIC_481642973','SONGNAME':'起风了（现场版）'}]}";

    #[test]
    fn parse_abslist_reads_quoted_fields() {
        let candidates = parse_abslist(SAMPLE);
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].rid, "26445261");
        assert_eq!(candidates[0].name, "起风了");
        assert_eq!(candidates[0].artist, "买辣椒也用券");
        assert!(candidates[0].formats.contains("MP3128"));
        assert_eq!(candidates[1].rid, "481642973");
    }

    #[test]
    fn parse_abslist_falls_back_when_apostrophe_breaks_json() {
        // 歌名里带英文单引号：整段替换会破坏 JSON，应走逐字段扫描。
        let text = "{'abslist':[{'ARTIST':'Guns N' Roses','DC_TARGETID':'123','FORMATS':'MP3128',\
'MUSICRID':'MUSIC_123','SONGNAME':'Sweet Child O' Mine'}]}";
        let candidates = parse_abslist(text);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].rid, "123");
        assert_eq!(candidates[0].name, "Sweet Child O' Mine");
    }

    #[test]
    fn urls_are_built_with_encoded_keyword() {
        let url = search_url("起风了 买辣椒也用券");
        assert!(url.starts_with("http://search.kuwo.cn/r.s?all="));
        assert!(url.contains("%E8%B5%B7%E9%A3%8E%E4%BA%86"));
        assert!(!url.contains(' '));
        assert!(url.contains("rformat=json"));

        assert_eq!(
            anti_url("26445261"),
            "http://antiserver.kuwo.cn/anti.s?type=convert_url&format=mp3&response=url&rid=MUSIC_26445261"
        );
    }
}
