//! 外挂音源解析（unblock）：拿不到播放地址的歌曲，去其它音乐平台找同名曲目并解析直链。
//!
//! 对应上游 `main/unblockMusic.ts`（Electron 里依赖 npm 包 `@unblockneteasemusic/server`）。
//! 这里用 Rust 直连各平台接口，对渲染层暴露同一个通道 `unblock-music`。
//!
//! 通道处理入口固定在 [`handle_invoke`]，由 `main.rs` 的兜底分支调用。
//!
//! 平台现状（2026-12 本机实测）：
//! - 酷我：`search.kuwo.cn` 搜索 + `antiserver.kuwo.cn` 取址，直链可直接 Range 下载；
//! - 咪咕：`app.c.nf.migu.cn` 搜索 + `listenSong.do` 的 302 Location 取址，直链可直接下载；
//! - 酷狗：`mobilecdn.kugou.com` 搜索 + `m.kugou.com` 的 playInfo 取址，免费曲目可直链下载，
//!   VIP 曲目接口返回空 url（`error: 需要付费`），按该平台失败处理；
//! - pyncmd：上游那个私有平台没有可直连的公开接口，这里不做，选中时忽略。

mod kugou;
mod kuwo;
mod migu;

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::AppHandle;

use crate::ipc_util;
use crate::AppState;

/// 单平台总时间预算：搜索、取址、探测文件大小都算在内，超时就换下一个平台。
const PLATFORM_BUDGET: Duration = Duration::from_secs(8);
/// 单平台最多尝试的高分候选数（同名不同版本时逐个兜底）。
const MAX_CANDIDATES: usize = 3;
/// 常见桌面浏览器 UA：各平台接口对空 UA / 脚本 UA 的容忍度不同，统一带浏览器指纹最稳。
const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";

/// 上游 `ALL_PLATFORMS` 里的四个平台；pyncmd 只保留名字，实际不解析。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Platform {
    Migu,
    Kugou,
    Kuwo,
    PyNcmd,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Migu => "migu",
            Self::Kugou => "kugou",
            Self::Kuwo => "kuwo",
            Self::PyNcmd => "pyncmd",
        }
    }

    /// 有真实实现、可以尝试解析的平台。
    fn supported(self) -> bool {
        !matches!(self, Self::PyNcmd)
    }

    fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "migu" => Some(Self::Migu),
            "kugou" => Some(Self::Kugou),
            "kuwo" => Some(Self::Kuwo),
            "pyncmd" => Some(Self::PyNcmd),
            _ => None,
        }
    }
}

/// 解析成功的一条直链。
pub(crate) struct Resolved {
    pub(crate) url: String,
    pub(crate) br: u64,
    pub(crate) size: u64,
}

/// 渲染层传下来的歌曲信息，只留下匹配要用的字段。
pub(crate) struct SongQuery {
    pub(crate) name: String,
    pub(crate) artists: Vec<String>,
    pub(crate) album: Option<String>,
}

/// 单平台时间预算。每个平台开始时新建一个，避免某个平台卡死拖垮整轮解析。
pub(crate) struct Budget {
    deadline: Instant,
}

impl Budget {
    pub(crate) fn new(total: Duration) -> Self {
        Self {
            deadline: Instant::now() + total,
        }
    }

    /// 剩余可用时间；不足一次请求的最小余量时返回 `None`，调用方应尽快收手。
    pub(crate) fn remaining(&self) -> Option<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|left| *left > Duration::from_millis(200))
    }
}

/// 启动时初始化（HTTP 客户端、平台开关）。
pub fn init(_app: &AppHandle) {
    // 提前建好客户端：第一次解析时不必再等 TLS 初始化。
    let ready = http_client().is_some() && no_redirect_client().is_some();
    println!(
        "[source] 外挂音源初始化{}（已实现：kuwo / migu / kugou）",
        if ready {
            "完成"
        } else {
            "失败：HTTP 客户端创建不出来"
        }
    );
}

/// 处理 `ipcRenderer.send` 类通道；返回 `true` 表示已处理。
pub fn handle_send(_app: &AppHandle, _state: &AppState, _channel: &str, _args: &Value) -> bool {
    false
}

/// 处理 `ipcRenderer.invoke` 类通道；返回 `Some` 表示已处理。
///
/// 通道参数来自 shim：`invokeChannel('unblock-music', id, data, sources)`，
/// 即 `args = [id, songData, sources]`；`sources` 可能是字符串数组，也可能是
/// `{platform: boolean}` 形状，两种都兼容。
pub fn handle_invoke(
    _app: &AppHandle,
    _state: &AppState,
    channel: &str,
    args: &Value,
) -> Option<Value> {
    if channel != "unblock-music" {
        return None;
    }

    let id = parse_song_id(ipc_util::at(args, 0));
    // 解析失败也返回 Some(Null)：这条通道确实处理了，别让上层打「未实现」的假日志。
    let Some(query) = query_from(ipc_util::at(args, 1)) else {
        return Some(Value::Null);
    };
    let order = platform_order(ipc_util::at(args, 2));
    if order.is_empty() {
        eprintln!("[source] 没有可用的外挂音源平台（选中项都不支持）");
        return Some(Value::Null);
    }

    for platform in order {
        if !platform.supported() {
            continue;
        }
        let budget = Budget::new(PLATFORM_BUDGET);
        let resolved = match platform {
            Platform::Migu => migu::resolve(&query, &budget),
            Platform::Kugou => kugou::resolve(&query, &budget),
            Platform::Kuwo => kuwo::resolve(&query, &budget),
            Platform::PyNcmd => None,
        };
        let Some(resolved) = resolved else {
            eprintln!("[source] {} 未解析出直链", platform.name());
            continue;
        };
        if resolved.url.is_empty() {
            continue;
        }
        // 日志只留平台与歌名：直链里的签名参数不能落盘。
        println!(
            "[source] 外挂音源命中：{} - {}（{}）",
            query.name,
            query
                .artists
                .first()
                .map(String::as_str)
                .unwrap_or("未知歌手"),
            platform.name()
        );
        return Some(json!({
            "data": {
                "data": {
                    "url": resolved.url,
                    "br": resolved.br,
                    "size": resolved.size,
                    "platform": platform.name()
                },
                "params": {
                    "id": id,
                    "type": "song"
                }
            }
        }));
    }

    eprintln!("[source] 外挂音源全部平台失败：{}", query.name);
    Some(Value::Null)
}

/// 后台队列用：按歌名/歌手在启用的外挂平台里找一条直链。
///
/// 界面销毁后没有渲染层做兜底解析，队列切到「官方接口拿不到地址」的歌时靠这里
/// 续上。`sources` 为 `None` 表示快照没带开关（旧版本），按默认平台顺序尝试；
/// `Some([])` 表示用户把所有外挂音源都关了，直接放弃。
pub fn resolve_for_song(song: &Value, sources: Option<&[String]>) -> Option<String> {
    let query = query_from(Some(song))?;
    let order = match sources {
        None => default_platforms(),
        Some(names) => enabled_platforms(names),
    };
    if order.is_empty() {
        return None;
    }

    // 后台切歌是用户点了「下一首」在等，所有平台共用 6 秒预算，超时就放弃，
    // 免得一个卡住的平台把后台切歌拖到十几秒。
    let budget = Budget::new(Duration::from_secs(6));
    for platform in order {
        if !platform.supported() {
            continue;
        }
        let resolved = match platform {
            Platform::Migu => migu::resolve(&query, &budget),
            Platform::Kugou => kugou::resolve(&query, &budget),
            Platform::Kuwo => kuwo::resolve(&query, &budget),
            Platform::PyNcmd => None,
        };
        if let Some(resolved) = resolved.filter(|item| !item.url.is_empty()) {
            println!(
                "[source] 后台解析命中：{} - {}（{}）",
                query.name,
                query
                    .artists
                    .first()
                    .map(String::as_str)
                    .unwrap_or("未知歌手"),
                platform.name()
            );
            return Some(resolved.url);
        }
    }
    None
}

/// 把渲染层同步下来的「已启用音源」名单换成平台顺序。
fn enabled_platforms(names: &[String]) -> Vec<Platform> {
    let mut order: Vec<Platform> = Vec::new();
    for name in names {
        let Some(platform) = Platform::from_name(name) else {
            continue;
        };
        if platform.supported() && !order.contains(&platform) {
            order.push(platform);
        }
    }
    order
}

/// 带浏览器 UA、跟随跳转的客户端（搜索与取址都用它）。
fn http_client() -> Option<&'static reqwest::blocking::Client> {
    static CELL: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CELL.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(BROWSER_UA)
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::limited(4))
            .build()
            .ok()
    })
    .as_ref()
}

/// 不跟随跳转的客户端：咪咕的播放地址藏在 302/305 的 Location 头里，跟丢了就拿不到。
fn no_redirect_client() -> Option<&'static reqwest::blocking::Client> {
    static CELL: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CELL.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(BROWSER_UA)
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()
    })
    .as_ref()
}

/// GET 一段文本；非 2xx 与网络错误都当失败（不 panic）。
pub(crate) fn get_text(url: &str, budget: &Budget) -> Option<String> {
    let left = budget.remaining()?;
    let response = http_client()?.get(url).timeout(left).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.text().ok()
}

/// GET 一段 JSON。
pub(crate) fn get_json(url: &str, budget: &Budget) -> Option<Value> {
    let text = get_text(url, budget)?;
    serde_json::from_str(&text).ok()
}

/// GET 一个会跳转的地址，只取 `Location` 头里的目标（不下载响应体）。
pub(crate) fn get_location(url: &str, budget: &Budget) -> Option<String> {
    let left = budget.remaining()?;
    let response = no_redirect_client()?.get(url).timeout(left).send().ok()?;
    let status = response.status();
    if !status.is_success() && !status.is_redirection() {
        return None;
    }
    response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// 用 `Range: bytes=0-0` 探一次文件总长度；顺带确认直链真的能下载。
pub(crate) fn probe_size(url: &str, budget: &Budget) -> Option<u64> {
    let left = budget.remaining()?;
    let response = http_client()?
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .timeout(left)
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    if let Some(total) = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|range| range.rsplit_once('/'))
        .and_then(|(_, total)| total.trim().parse::<u64>().ok())
    {
        return Some(total);
    }
    // 服务端忽略了 Range 时 Content-Length 就是整个文件大小。
    response.content_length()
}

/// 归一化歌名/歌手：解 HTML 实体、转小写、去掉括号内的副标题与所有标点空白。
///
/// 各平台的曲名写法差异很大（`起风了&nbsp;(旧版)`、`海阔天空 (Live)-时光音乐会`），
/// 归一化后落在同一串字符上才好比较。
pub(crate) fn normalize_text(raw: &str) -> String {
    let decoded = decode_entities(raw).to_lowercase();
    let mut out = String::with_capacity(decoded.len());
    let mut bracket_depth = 0usize;
    for ch in decoded.chars() {
        match ch {
            '(' | '（' | '[' | '【' | '《' | '〈' => {
                bracket_depth += 1;
                continue;
            }
            ')' | '）' | ']' | '】' | '》' | '〉' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        if bracket_depth > 0 {
            continue;
        }
        // 只留字母数字与汉字；标点、空白、连接符一律丢掉。
        if ch.is_alphanumeric() {
            out.push(ch);
        }
    }
    out
}

/// 解掉上游各平台返回的常见 HTML 实体（酷我把 `&` 写成 `&nbsp;` / `&amp;`）。
fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let entities = [
        ("&nbsp;", " "),
        ("&amp;", "&"),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&quot;", "\""),
        ("&lt;", "<"),
        ("&gt;", ">"),
    ];
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let mut matched = false;
        for (entity, replacement) in entities {
            if let Some(stripped) = tail.strip_prefix(entity) {
                out.push_str(replacement);
                rest = stripped;
                matched = true;
                break;
            }
        }
        if !matched {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// 候选曲目是否命中这首歌的歌手。
pub(crate) fn artist_hit(candidate_artist: &str, query: &SongQuery) -> bool {
    let candidate = normalize_text(candidate_artist);
    if candidate.is_empty() {
        return false;
    }
    query.artists.iter().any(|artist| {
        let target = normalize_text(artist);
        !target.is_empty() && (candidate.contains(&target) || target.contains(&candidate))
    })
}

/// 给一条候选打分；返回 `None` 表示歌名都对不上，直接排除。
///
/// 分数只用于同一平台内排序，绝对值没有意义：
/// 歌名完全相等 40 分，候选包含目标 20 分，目标包含候选 10 分；
/// 歌手命中加 15 分，没命中扣 20 分（避免翻唱把原唱挤掉）；
/// 专辑同名再加 3 分。歌名只是「包含」关系时必须歌手命中，否则一律排除。
pub(crate) fn match_score(
    candidate_name: &str,
    candidate_artist: &str,
    candidate_album: Option<&str>,
    query: &SongQuery,
) -> Option<i32> {
    let target = normalize_text(&query.name);
    let candidate = normalize_text(candidate_name);
    if target.is_empty() || candidate.is_empty() {
        return None;
    }

    let name_score = if candidate == target {
        40
    } else if target.chars().count() >= 2 && candidate.contains(&target) {
        20
    } else if candidate.chars().count() >= 3 && target.contains(&candidate) {
        10
    } else {
        return None;
    };

    let hit_artist = artist_hit(candidate_artist, query);
    if name_score < 40 && !hit_artist {
        return None;
    }

    let mut score = name_score;
    if hit_artist {
        score += 15;
    } else if !query.artists.is_empty() {
        score -= 20;
    }
    if let (Some(album), Some(candidate_album)) = (query.album.as_deref(), candidate_album) {
        let expected = normalize_text(album);
        if !expected.is_empty() && expected == normalize_text(candidate_album) {
            score += 3;
        }
    }
    Some(score)
}

/// 从渲染层传下来的歌曲对象里取歌名与歌手。
///
/// 上游 `SongResult` 里歌手既有 `artists` 也有 `ar`，专辑既有 `album` 也有 `al`，
/// 两种形态都兼容；歌名都没有就没什么可搜的，直接放弃。
fn query_from(value: Option<&Value>) -> Option<SongQuery> {
    let song = value?;
    let name = song
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        return None;
    }

    let mut artists: Vec<String> = Vec::new();
    for key in ["artists", "ar"] {
        let Some(list) = song.get(key).and_then(Value::as_array) else {
            continue;
        };
        for item in list {
            let Some(artist) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let artist = artist.trim();
            if !artist.is_empty() && !artists.iter().any(|existing| existing == artist) {
                artists.push(artist.to_string());
            }
        }
        if !artists.is_empty() {
            break;
        }
    }

    let album = ["album", "al"].iter().find_map(|key| {
        song.get(*key)
            .and_then(|album| album.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    });

    Some(SongQuery {
        name,
        artists,
        album,
    })
}

/// 歌曲 id 转数字；转不了就按 0 处理（上游 `params.id` 是数字）。
fn parse_song_id(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// 解析平台顺序：`sources` 是字符串数组、`{platform: boolean}` 对象/对象数组都兼容，
/// 顺序按渲染层给的顺序（上游就是按 `enabledPlatforms` 的顺序兜底）。
/// 完全没传 `sources` 时用上游默认的四个平台（pyncmd 无实现，实际只会走三个）。
fn platform_order(sources: Option<&Value>) -> Vec<Platform> {
    let Some(sources) = sources else {
        return default_platforms();
    };
    if sources.is_null() {
        return default_platforms();
    }

    let mut names: Vec<String> = Vec::new();
    match sources {
        Value::String(name) => names.push(name.clone()),
        Value::Array(items) => {
            for item in items {
                match item {
                    Value::String(name) => names.push(name.clone()),
                    Value::Object(map) => {
                        // 形状一：{"platform": "kugou", "enabled": true}
                        // 有名字字段时先按这个形状解析，不能先去扫 bool 值，
                        // 否则 "enabled": true 会被当成一个平台名。
                        let named = map
                            .get("platform")
                            .or_else(|| map.get("name"))
                            .or_else(|| map.get("source"))
                            .or_else(|| map.get("id"))
                            .and_then(Value::as_str);
                        if let Some(name) = named {
                            let enabled = map
                                .get("enabled")
                                .or_else(|| map.get("checked"))
                                .or_else(|| map.get("value"))
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            if enabled {
                                names.push(name.to_string());
                            }
                            continue;
                        }
                        // 形状二：{"kugou": true, "kuwo": false}
                        for (key, value) in map {
                            if value.as_bool() == Some(true) {
                                names.push(key.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Value::Object(map) => {
            for (key, value) in map {
                if value.as_bool() == Some(true) {
                    names.push(key.clone());
                }
            }
        }
        _ => {}
    }

    let mut order: Vec<Platform> = Vec::new();
    for name in names {
        let Some(platform) = Platform::from_name(&name) else {
            continue;
        };
        if platform.supported() && !order.contains(&platform) {
            order.push(platform);
        }
    }
    order
}

/// 上游默认平台顺序（`ALL_PLATFORMS` 去掉没有实现的 pyncmd）。
fn default_platforms() -> Vec<Platform> {
    vec![Platform::Migu, Platform::Kugou, Platform::Kuwo]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(name: &str, artists: &[&str], album: Option<&str>) -> SongQuery {
        SongQuery {
            name: name.to_string(),
            artists: artists.iter().map(|artist| artist.to_string()).collect(),
            album: album.map(str::to_string),
        }
    }

    #[test]
    fn normalize_strips_entities_brackets_and_punctuation() {
        assert_eq!(normalize_text("起风了&nbsp;(旧版)"), "起风了");
        assert_eq!(
            normalize_text("海阔天空 (Live)-时光音乐会"),
            "海阔天空时光音乐会"
        );
        assert_eq!(normalize_text("Don't Stop（Live）"), "dontstop");
        assert_eq!(normalize_text("【纯音乐】夜曲"), "夜曲");
        assert_eq!(normalize_text("  周杰伦  "), "周杰伦");
    }

    #[test]
    fn match_prefers_exact_title_with_artist() {
        let target = query("起风了", &["买辣椒也用券"], Some("起风了"));
        let exact = match_score("起风了", "买辣椒也用券", Some("起风了"), &target);
        let cover = match_score("起风了", "周深", None, &target);
        // 不带括号的副标题不会在归一化时被切掉，只能靠「包含」关系拿低一点的歌名分。
        let other = match_score("起风了 旧版", "买辣椒也用券", Some("起风了"), &target);
        assert!(exact.is_some());
        assert!(cover.is_some());
        assert!(other.is_some());
        // 原唱命中歌手，分数必须高于翻唱。
        assert!(exact.unwrap_or(0) > cover.unwrap_or(0));
        assert!(exact.unwrap_or(0) > other.unwrap_or(0));
    }

    #[test]
    fn match_rejects_unrelated_and_unbacked_contains() {
        let target = query("起风了", &["买辣椒也用券"], None);
        assert!(match_score("海阔天空", "BEYOND", None, &target).is_none());
        // 只靠包含关系且歌手对不上：排除。
        assert!(match_score("起风了 翻唱合集", "某翻唱歌手", None, &target).is_none());
        assert!(match_score("", "", None, &target).is_none());
    }

    #[test]
    fn artist_hit_handles_dotted_and_joined_names() {
        let target = query("光年之外", &["邓紫棋"], None);
        assert!(artist_hit("G.E.M.邓紫棋", &target));
        assert!(artist_hit("邓紫棋", &target));
        assert!(!artist_hit("周杰伦", &target));
    }

    #[test]
    fn platform_order_accepts_string_array_and_object_shapes() {
        let list = json!(["kuwo", "migu"]);
        assert_eq!(
            platform_order(Some(&list)),
            vec![Platform::Kuwo, Platform::Migu]
        );

        let map = json!({ "kugou": true, "kuwo": false });
        assert_eq!(platform_order(Some(&map)), vec![Platform::Kugou]);

        let objects = json!([
            { "platform": "migu", "enabled": true },
            { "platform": "kuwo", "enabled": false }
        ]);
        assert_eq!(platform_order(Some(&objects)), vec![Platform::Migu]);

        // pyncmd 没有实现，选中也不安排解析。
        let only_pyncmd = json!(["pyncmd"]);
        assert!(platform_order(Some(&only_pyncmd)).is_empty());

        // 没传就用默认顺序。
        assert_eq!(platform_order(None), default_platforms());
        assert_eq!(platform_order(Some(&Value::Null)), default_platforms());

        // 未知平台忽略，重复去重，顺序保持。
        let messy = json!(["kuwo", "qq", "kuwo", "migu"]);
        assert_eq!(
            platform_order(Some(&messy)),
            vec![Platform::Kuwo, Platform::Migu]
        );
    }

    #[test]
    fn enabled_platforms_respects_user_selection() {
        let names = vec![
            "kuwo".to_string(),
            "pyncmd".to_string(),
            "custom".to_string(),
            "kuwo".to_string(),
            "migu".to_string(),
        ];
        assert_eq!(
            enabled_platforms(&names),
            vec![Platform::Kuwo, Platform::Migu]
        );
        // 用户全关（空数组）与只选了 Rust 没有实现的平台：都不解析。
        assert!(enabled_platforms(&[]).is_empty());
        assert!(enabled_platforms(&["custom".to_string()]).is_empty());
    }

    #[test]
    fn parse_song_id_tolerates_strings_and_garbage() {
        assert_eq!(parse_song_id(Some(&json!(347230))), 347230);
        assert_eq!(parse_song_id(Some(&json!("347230"))), 347230);
        assert_eq!(parse_song_id(Some(&json!("abc"))), 0);
        assert_eq!(parse_song_id(None), 0);
    }

    #[test]
    fn query_from_accepts_both_artist_shapes() {
        let modern = json!({
            "name": "起风了",
            "artists": [{ "name": "买辣椒也用券" }],
            "album": { "name": "起风了" }
        });
        let parsed = query_from(Some(&modern));
        assert!(parsed.is_some());
        if let Some(parsed) = parsed {
            assert_eq!(parsed.name, "起风了");
            assert_eq!(parsed.artists, vec!["买辣椒也用券".to_string()]);
            assert_eq!(parsed.album.as_deref(), Some("起风了"));
        }

        let legacy = json!({
            "name": "夜曲",
            "ar": [{ "name": "周杰伦" }],
            "al": { "name": "十一月的萧邦" }
        });
        let parsed = query_from(Some(&legacy));
        assert!(parsed.is_some());
        if let Some(parsed) = parsed {
            assert_eq!(parsed.artists, vec!["周杰伦".to_string()]);
            assert_eq!(parsed.album.as_deref(), Some("十一月的萧邦"));
        }

        assert!(query_from(None).is_none());
        assert!(query_from(Some(&json!({ "name": "" }))).is_none());
    }
}
