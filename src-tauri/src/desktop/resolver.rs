//! 前台与后台共享的扩展音源解析。
use serde_json::{json, Value};

fn client() -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .ok()
}

pub fn resolve_extensions(
    settings: &Value,
    song: &Value,
    quality: &str,
    sources: &[String],
) -> Option<String> {
    if settings.get("enableMusicUnblock").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if sources.iter().any(|source| source == "lxMusic") {
        if let Some(url) = crate::ext::lx_runtime::resolve(settings, song, quality) {
            return Some(resolve_audio_url(&url).unwrap_or(url));
        }
    }
    if sources.iter().any(|source| source == "gdmusic") {
        if let Some(url) = gd(song, quality) {
            return Some(url);
        }
    }
    crate::source::resolve_for_song(song, Some(sources))
}

fn resolve_audio_url(url: &str) -> Option<String> {
    if !url.contains("/api/") && !url.contains("type=url") {
        return Some(url.into());
    }
    let response = client()?.get(url).send().ok()?.error_for_status().ok()?;
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .to_string();
    if mime.contains("audio/") || mime.contains("application/octet-stream") {
        return Some(response.url().to_string());
    }
    if !mime.contains("json") {
        return None;
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    response.take(1024 * 1024).read_to_end(&mut bytes).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    ["/url", "/data/url", "/audio_url", "/link", "/src"]
        .into_iter()
        .find_map(|path| {
            value
                .pointer(path)
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

pub(super) fn custom(settings: &Value, song: &Value, quality: &str) -> Option<String> {
    let plugin: Value = serde_json::from_str(settings.get("customApiPlugin")?.as_str()?).ok()?;
    let id = song.get("id")?;
    let quality = plugin
        .get("qualityMapping")
        .and_then(|map| map.get(quality))
        .and_then(Value::as_str)
        .unwrap_or(quality);
    let params = plugin
        .get("params")?
        .as_object()?
        .iter()
        .map(|(key, value)| {
            (
                key.clone(),
                match value.as_str().unwrap_or("") {
                    "{songId}" => id
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| id.to_string()),
                    "{quality}" => quality.to_string(),
                    value => value.to_string(),
                },
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let url = plugin.get("apiUrl")?.as_str()?;
    let parsed = tauri::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let client = client()?;
    let request = if plugin
        .get("method")
        .and_then(Value::as_str)
        .is_some_and(|method| method.eq_ignore_ascii_case("POST"))
    {
        client.post(url).json(&params)
    } else {
        client.get(url).query(&params)
    };
    let value: Value = request.send().ok()?.error_for_status().ok()?.json().ok()?;
    let path = plugin
        .get("responseUrlPath")?
        .as_str()?
        .replace('[', ".")
        .replace(']', "");
    let mut value = &value;
    for part in path.split('.').filter(|p| !p.is_empty()) {
        value = match value {
            Value::Array(items) => items.get(part.parse::<usize>().ok()?)?,
            _ => value.get(part)?,
        };
    }
    value.as_str().map(str::to_string)
}

fn gd(song: &Value, quality: &str) -> Option<String> {
    let client = client()?;
    let name = song.get("name")?.as_str()?;
    let artists = song
        .get("ar")
        .or_else(|| song.get("artists"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let quality = match quality {
        "standard" => "128",
        "higher" => "192",
        "exhigh" => "320",
        "lossless" => "740",
        _ => "999",
    };
    for source in ["joox", "tidal", "netease"] {
        let search = (|| -> Option<Value> {
            client
                .get("https://music-api.gdstudio.xyz/api.php")
                .query(&[
                    ("types", "search"),
                    ("source", source),
                    ("name", &format!("{name} {artists}")),
                    ("count", "1"),
                    ("pages", "1"),
                ])
                .send()
                .ok()?
                .json()
                .ok()
        })();
        let Some(search) = search else {
            continue;
        };
        let Some(track) = search.get(0) else {
            continue;
        };
        let params = json!({"types":"url", "source":track.get("source").and_then(Value::as_str).unwrap_or(source), "id":track.get("id"), "br":quality});
        let value = (|| -> Option<Value> {
            client
                .get("https://music-api.gdstudio.xyz/api.php")
                .query(&params)
                .send()
                .ok()?
                .json()
                .ok()
        })();
        let Some(value) = value else {
            continue;
        };
        if let Some(url) = value
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        {
            return Some(url.replace(char::from(92), ""));
        }
    }
    None
}
