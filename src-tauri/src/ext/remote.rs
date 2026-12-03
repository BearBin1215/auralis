//! 局域网远程控制服务（M7 补）：手机浏览器打开 `http://<本机IP>:<端口>/` 控制播放。
//!
//! 上游 `remoteControl.ts` 用 express 起服务、把页面当安装包资源文件读；Tauri 版这边：
//!   - `GET /`：手机端控制页，用 `include_str!` 编进二进制，安装包不需要额外资源；
//!   - `GET /api/state`：播放状态 JSON（歌名/歌手/封面/进度/音量/队列长度）；
//!   - `POST /api/control`：`{action, value?}`，执行后直接返回最新状态。
//!
//! 为什么没有 SSE：axum 的 `Sse` 需要 `futures` 的 `Stream`，而 `Cargo.toml` 不在本次可改
//! 范围内；控制页改用每 500ms 拉一次 `/api/state`，对手机端控制够用且没有额外依赖。
//!
//! 权限：监听 `0.0.0.0`（手机要连得上），来源按 `config.remoteControl.allowedIps` 过滤；
//! 列表为空表示允许同局域网任意地址（与上游一致）。不做 token——家庭局域网内靠 IP 白名单
//! 兜底，少一层会过期的握手。
//!
//! 生命周期：`ext::init` 时按启动配置拉起；`update-remote-control-config` 落盘后由
//! `system.rs` 调 [`apply`] 重启/停止。端口被占用只写日志、不 panic，旧服务不会被误停。

use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::audio::AudioEngine;
use crate::desktop;
use crate::AppState;

/// 默认端口：与上游默认值、`ServerSetting.vue` 的默认值保持一致；
/// 和 NCM API 端口（`set.musicApiPort`，30488 起顺延）是两个独立服务，互不占位。
const DEFAULT_PORT: u16 = 31888;

/// 只绑定通配地址，手机才能从局域网访问；回环地址服务手机连不上。
const BIND_ADDR: &str = "0.0.0.0";

/// 重启时旧监听器被 abort 后要等它真正释放端口，最多重试这么多次（50ms 一次）。
const REBIND_TRIES: usize = 20;
const REBIND_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

/// 手机端控制页。编进二进制而不是运行时读安装包，避免资源路径在不同安装形态下不一致。
const PAGE_HTML: &str = include_str!("../../assets/remote-control.html");

/// 远程页最后设置过的音量。
///
/// 内核 `status()` 不带音量字段、渲染层音量只存在 localStorage，Rust 侧读不到桌面端当前值；
/// 这里只能记住「远程页调过的音量」用于回显，初始 1.0。已知缺口：桌面端拖音量后手机页
/// 不会立刻同步，等内核 `status()` 增加 volume 字段后可以删掉这个静态变量。
static LAST_VOLUME: OnceLock<Mutex<f32>> = OnceLock::new();

/// 当前运行中的服务。改配置时先 abort 旧任务再按新配置起，任务句柄由 Tauri 运行时持有。
static SERVER: OnceLock<Mutex<Option<Running>>> = OnceLock::new();

struct Running {
    port: u16,
    allowed: AllowedIps,
    task: tauri::async_runtime::JoinHandle<()>,
}

fn server_slot() -> &'static Mutex<Option<Running>> {
    SERVER.get_or_init(|| Mutex::new(None))
}

fn last_volume() -> f32 {
    LAST_VOLUME
        .get_or_init(|| Mutex::new(1.0))
        .lock()
        .map(|volume| *volume)
        .unwrap_or(1.0)
}

fn remember_volume(volume: f32) {
    if let Ok(mut slot) = LAST_VOLUME.get_or_init(|| Mutex::new(1.0)).lock() {
        *slot = volume.clamp(0.0, 1.0);
    }
}

/// 远程控制配置（只取本模块关心的三个字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteConfig {
    enabled: bool,
    port: u16,
    /// 原始白名单字符串：配置了但全是非法 IP 时也要保持「只允许白名单」的语义，
    /// 不能在解析失败后变成「放行全部」。
    allowed_ips: Vec<String>,
}

impl RemoteConfig {
    /// 从完整配置里解析 `remoteControl` 段；缺字段按默认值处理。
    fn from_value(config: &Value) -> Self {
        let section = config
            .get("remoteControl")
            .filter(|value| value.is_object());
        let enabled = section
            .and_then(|value| value.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let port = section
            .and_then(|value| value.get("port"))
            .and_then(Value::as_u64)
            .filter(|port| (1024..=65535).contains(port))
            .unwrap_or(u64::from(DEFAULT_PORT)) as u16;
        let allowed_ips = section
            .and_then(|value| value.get("allowedIps"))
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|entry| !entry.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        Self {
            enabled,
            port,
            allowed_ips,
        }
    }
}

/// 来源 IP 白名单。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct AllowedIps {
    /// true 表示配置里写了条目，需要过滤；空条目列表才是「放行同局域网任意地址」。
    restrict: bool,
    list: Vec<IpAddr>,
}

impl AllowedIps {
    fn from_entries(entries: &[String]) -> Self {
        Self {
            restrict: !entries.is_empty(),
            list: entries
                .iter()
                .filter_map(|entry| entry.trim().parse::<IpAddr>().ok())
                .map(normalize_ip)
                .collect(),
        }
    }

    fn permits(&self, ip: IpAddr) -> bool {
        if !self.restrict {
            return true;
        }
        self.list.contains(&normalize_ip(ip))
    }
}

/// 双栈 socket 对 IPv4 连接可能报 `::ffff:192.168.x.x`，比较前统一成 IPv4。
fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        other => other,
    }
}

/// 控制动作。带参数的动作在解析阶段就校验，避免非法值传到内核。
#[derive(Debug, Clone, PartialEq)]
enum ControlAction {
    PlayPause,
    Next,
    Prev,
    /// 跳转到第几秒。
    Seek(f64),
    /// 音量 0.0~1.0。
    Volume(f32),
}

impl ControlAction {
    /// 解析 `POST /api/control` 的 JSON body：`{action: string, value?: number}`。
    fn parse(body: &Value) -> Result<Self, String> {
        let action = body
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let value = || body.get("value").and_then(Value::as_f64);

        match action.as_str() {
            // 页面上是同一个按钮，这里也接受几种常见写法，方便 lead 用 curl 试。
            "playpause" | "toggle-play" | "toggle" => Ok(Self::PlayPause),
            "next" | "next-play" => Ok(Self::Next),
            "prev" | "previous" | "prev-play" => Ok(Self::Prev),
            "seek" => {
                let secs = value().ok_or_else(|| "seek 需要 value（秒）".to_string())?;
                if !secs.is_finite() || secs < 0.0 {
                    return Err("seek 的 value 必须是非负秒数".to_string());
                }
                Ok(Self::Seek(secs))
            }
            "volume" => {
                let raw = value().ok_or_else(|| "volume 需要 value（0~1 或 0~100）".to_string())?;
                if !raw.is_finite() {
                    return Err("volume 的 value 必须是数字".to_string());
                }
                // 页面滑杆传 0~1；curl 手调时写 0~100 的百分数也认，少一个换算坑。
                let volume = if raw > 1.0 { raw / 100.0 } else { raw };
                Ok(Self::Volume(volume.clamp(0.0, 1.0) as f32))
            }
            "" => Err("缺少 action 字段".to_string()),
            other => Err(format!("不支持的动作: {other}")),
        }
    }

    /// 日志里用的短名，避免把 f64 精度打出来。
    fn label(&self) -> &'static str {
        match self {
            Self::PlayPause => "playpause",
            Self::Next => "next",
            Self::Prev => "prev",
            Self::Seek(_) => "seek",
            Self::Volume(_) => "volume",
        }
    }
}

/// HTTP 层与真实应用状态之间的接口。
///
/// 抽成 trait 是为了单测能注入桩实现，把路由、IP 过滤、JSON 序列化整条链路跑起来，
/// 不需要启动 Tauri 运行时。
trait RemoteBackend: Send + Sync + 'static {
    fn snapshot(&self) -> Value;
    fn control(&self, action: &ControlAction) -> Result<Value, String>;
}

struct AppBackend {
    app: AppHandle,
}

impl RemoteBackend for AppBackend {
    fn snapshot(&self) -> Value {
        build_state(&self.app)
    }

    fn control(&self, action: &ControlAction) -> Result<Value, String> {
        apply_action(&self.app, action)?;
        Ok(self.snapshot())
    }
}

/// 路由共享状态：后端 + 白名单。
struct ServerCtx {
    backend: Arc<dyn RemoteBackend>,
    allowed: AllowedIps,
}

/// 启动时按配置拉起服务（`ext::init` 调用）。
pub fn init(app: &AppHandle) {
    let config = app.state::<AppState>().config_copy();
    apply(app, &config);
}

/// 按最新配置应用远程控制：配置没变就什么都不做，关掉就停服务，改了端口/白名单就重启。
///
/// `update-remote-control-config` 落盘后由 `system.rs` 调用；端口冲突只写日志，
/// 不影响配置保存，也不 panic。
pub fn apply(app: &AppHandle, config: &Value) {
    let wanted = RemoteConfig::from_value(config);
    let allowed = AllowedIps::from_entries(&wanted.allowed_ips);
    let mut slot = match server_slot().lock() {
        Ok(slot) => slot,
        Err(_) => {
            eprintln!("[remote] 服务状态锁异常，跳过本次配置应用");
            return;
        }
    };

    if let Some(previous) = slot.as_ref() {
        let unchanged =
            wanted.enabled && previous.port == wanted.port && previous.allowed == allowed;
        if unchanged {
            return;
        }
    }

    // 先把旧任务停掉；abort 后监听器由运行时回收，端口释放有极短延迟，重启时用重试兜住。
    let had_running = slot.take();
    if let Some(previous) = &had_running {
        previous.task.abort();
        println!("[remote] 已停止端口 {} 上的远程控制服务", previous.port);
    }
    drop(slot);

    if !wanted.enabled {
        if had_running.is_none() {
            println!("[remote] 远程控制未启用，不启动服务");
        }
        return;
    }

    match start_server(app, wanted.port, allowed, had_running.is_some()) {
        Ok(running) => {
            println!(
                "[remote] 远程控制已启动: http://<本机IP>:{}/ （{}）",
                running.port,
                if running.allowed.restrict {
                    format!("允许 {} 个 IP", running.allowed.list.len())
                } else {
                    "同局域网任意地址".to_string()
                }
            );
            if let Ok(mut slot) = server_slot().lock() {
                *slot = Some(running);
            }
        }
        Err(err) => {
            eprintln!("[remote] 远程控制启动失败: {err}（端口被占用时请在设置里换一个端口）");
        }
    }
}

/// 同步绑定端口（失败能立刻报给调用方），再把监听器交给 Tauri 的 tokio 运行时。
fn start_server(
    app: &AppHandle,
    port: u16,
    allowed: AllowedIps,
    retry: bool,
) -> Result<Running, String> {
    let listener = bind_listener(port, retry)?;
    let backend: Arc<dyn RemoteBackend> = Arc::new(AppBackend { app: app.clone() });
    let router = build_router(Arc::new(ServerCtx {
        backend,
        allowed: allowed.clone(),
    }));
    let port_for_log = port;

    let task = tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!("[remote] 监听器转换失败: {err}");
                return;
            }
        };
        let service = router.into_make_service_with_connect_info::<SocketAddr>();
        if let Err(err) = axum::serve(listener, service).await {
            eprintln!("[remote] 端口 {port_for_log} 服务退出: {err}");
        }
    });

    Ok(Running {
        port,
        allowed,
        task,
    })
}

/// 绑定通配地址。刚停掉旧服务时端口可能还没释放，按 `retry` 做一小段重试。
fn bind_listener(port: u16, retry: bool) -> Result<TcpListener, String> {
    let tries = if retry { REBIND_TRIES } else { 1 };
    let mut last_err = String::new();
    for attempt in 0..tries {
        match TcpListener::bind((BIND_ADDR, port)) {
            Ok(listener) => {
                listener
                    .set_nonblocking(true)
                    .map_err(|err| format!("设置非阻塞失败: {err}"))?;
                if attempt > 0 {
                    println!("[remote] 端口 {port} 等待 {attempt} 次后绑定成功");
                }
                return Ok(listener);
            }
            Err(err) => last_err = err.to_string(),
        }
        std::thread::sleep(REBIND_INTERVAL);
    }
    Err(format!("监听 {BIND_ADDR}:{port} 失败: {last_err}"))
}

fn build_router(ctx: Arc<ServerCtx>) -> Router {
    Router::new()
        .route("/", get(index_page))
        .route("/api/state", get(api_state))
        .route("/api/control", post(api_control))
        .with_state(ctx)
}

async fn index_page(
    State(ctx): State<Arc<ServerCtx>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !ctx.allowed.permits(peer.ip()) {
        return forbidden(peer.ip());
    }
    Html(PAGE_HTML).into_response()
}

async fn api_state(
    State(ctx): State<Arc<ServerCtx>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !ctx.allowed.permits(peer.ip()) {
        return forbidden(peer.ip());
    }
    Json(ctx.backend.snapshot()).into_response()
}

async fn api_control(
    State(ctx): State<Arc<ServerCtx>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    if !ctx.allowed.permits(peer.ip()) {
        return forbidden(peer.ip());
    }
    let action = match ControlAction::parse(&body) {
        Ok(action) => action,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    match ctx.backend.control(&action) {
        Ok(state) => Json(state).into_response(),
        Err(err) => {
            eprintln!("[remote] 动作 {} 执行失败: {err}", action.label());
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response()
        }
    }
}

fn forbidden(ip: IpAddr) -> Response {
    eprintln!("[remote] 拒绝来自 {ip} 的访问：不在 allowedIps 白名单内");
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "ok": false, "error": "该 IP 不在允许列表内" })),
    )
        .into_response()
}

/// 真实快照：内核状态 + 渲染层上报的当前歌曲 + 后台队列长度。
fn build_state(app: &AppHandle) -> Value {
    let kernel = match app.try_state::<Arc<AudioEngine>>() {
        Some(engine) => engine.status(),
        None => json!({}),
    };
    let song = app
        .state::<AppState>()
        .now_playing
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    let queue_length = desktop::queue::snapshot(app)
        .get("songs")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);

    state_from_parts(song.as_ref(), &kernel, queue_length, last_volume())
}

/// 把各来源拼成手机端状态 JSON。纯函数，单测直接覆盖字段映射与缺省容错。
fn state_from_parts(
    song: Option<&Value>,
    kernel: &Value,
    queue_length: usize,
    volume: f32,
) -> Value {
    let (title, artist, album, cover) = song_fields(song);
    let playing = kernel
        .get("playing")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let paused = kernel
        .get("paused")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let position = kernel
        .get("positionSecs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let duration = kernel
        .get("durationSecs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    // 内核里音量是 f32，直接转 JSON 会得到 0.800000011920929 这种尾巴；
    // 手机页只按百分数展示，四舍五入到两位小数（0.01 精度）即可。
    let volume = (f64::from(volume.clamp(0.0, 1.0)) * 100.0).round() / 100.0;

    json!({
        "ok": true,
        "title": title,
        "artist": artist,
        "album": album,
        "cover": cover,
        "playing": playing,
        "paused": paused,
        "positionSecs": position,
        "durationSecs": duration,
        "volume": volume,
        "queueLength": queue_length,
    })
}

/// 从渲染层上报的歌曲对象里取展示字段。
///
/// 字段形状沿用上游 `SongResult`：歌名 `name`，歌手 `ar[].name`（新接口）或
/// `artists[].name`（旧接口），封面 `picUrl` / `al.picUrl` / `album.picUrl`。
fn song_fields(song: Option<&Value>) -> (String, String, String, String) {
    let Some(song) = song.filter(|value| value.is_object()) else {
        return (
            "未在播放".to_string(),
            String::new(),
            String::new(),
            String::new(),
        );
    };

    let title = non_empty(song.get("name").and_then(Value::as_str))
        .unwrap_or_else(|| "未在播放".to_string());
    let artist = song
        .get("ar")
        .or_else(|| song.get("artists"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .filter(|name| !name.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default();
    let album_of = |key: &str| {
        song.get(key)
            .and_then(|album| album.get("name"))
            .and_then(Value::as_str)
            .and_then(|name| non_empty(Some(name)))
    };
    let album = album_of("al")
        .or_else(|| album_of("album"))
        .unwrap_or_default();
    let cover_of = |key: &str| {
        song.get(key)
            .and_then(|album| album.get("picUrl"))
            .and_then(Value::as_str)
            .and_then(|url| non_empty(Some(url)))
    };
    let cover = non_empty(song.get("picUrl").and_then(Value::as_str))
        .or_else(|| cover_of("al"))
        .or_else(|| cover_of("album"))
        .unwrap_or_default();

    (title, artist, album, cover)
}

fn non_empty(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// 执行控制动作。播放/暂停与切歌走 `desktop::dispatch_action`，和托盘、媒体键、歌词窗
/// 按钮完全同一条路径（界面在就交给渲染层、不在就内核/队列兜底）；进度和音量直接操作内核。
fn apply_action(app: &AppHandle, action: &ControlAction) -> Result<(), String> {
    match action {
        ControlAction::PlayPause => {
            desktop::dispatch_action(app, "togglePlay");
            Ok(())
        }
        ControlAction::Next => {
            desktop::dispatch_action(app, "nextPlay");
            Ok(())
        }
        ControlAction::Prev => {
            desktop::dispatch_action(app, "prevPlay");
            Ok(())
        }
        ControlAction::Seek(secs) => {
            let engine = audio_engine(app)?;
            let duration = engine
                .status()
                .get("durationSecs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            // 拖到末尾之外没必要，内核自己也会夹，但先夹一下日志和状态更直观。
            let target = if duration > 0.0 {
                secs.min(duration)
            } else {
                *secs
            };
            engine.seek(target)?;
            Ok(())
        }
        ControlAction::Volume(volume) => {
            let engine = audio_engine(app)?;
            engine.set_volume(*volume);
            remember_volume(*volume);
            Ok(())
        }
    }
}

fn audio_engine(app: &AppHandle) -> Result<Arc<AudioEngine>, String> {
    app.try_state::<Arc<AudioEngine>>()
        .map(|engine| engine.inner().clone())
        .ok_or_else(|| "音频内核未初始化".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn config_parsing_uses_defaults_for_missing_fields() {
        let config = RemoteConfig::from_value(&json!({}));
        assert!(!config.enabled);
        assert_eq!(config.port, DEFAULT_PORT);
        assert!(config.allowed_ips.is_empty());

        let config = RemoteConfig::from_value(&json!({
            "remoteControl": { "enabled": true, "port": 34567, "allowedIps": [" 192.168.1.20 ", ""] }
        }));
        assert!(config.enabled);
        assert_eq!(config.port, 34567);
        assert_eq!(config.allowed_ips, vec!["192.168.1.20".to_string()]);

        // 非法端口回落到默认值，避免把 0 / 65536 这种值传给 bind。
        let config = RemoteConfig::from_value(&json!({
            "remoteControl": { "enabled": true, "port": 80, "allowedIps": [] }
        }));
        assert_eq!(config.port, DEFAULT_PORT);
    }

    #[test]
    fn allowed_ips_empty_means_allow_all() {
        let allowed = AllowedIps::from_entries(&[]);
        assert!(allowed.permits("192.168.1.2".parse().unwrap()));
        assert!(allowed.permits("127.0.0.1".parse().unwrap()));
    }

    #[test]
    fn allowed_ips_matches_exact_and_normalizes_mapped_v6() {
        let allowed =
            AllowedIps::from_entries(&["192.168.1.20".to_string(), "fe80::1".to_string()]);
        assert!(allowed.permits("192.168.1.20".parse().unwrap()));
        // 双栈下 IPv4 客户端可能以 ::ffff:192.168.1.20 出现。
        assert!(allowed.permits("::ffff:192.168.1.20".parse().unwrap()));
        assert!(allowed.permits("fe80::1".parse().unwrap()));
        assert!(!allowed.permits("192.168.1.21".parse().unwrap()));
    }

    #[test]
    fn allowed_ips_with_only_invalid_entries_denies_everyone() {
        // 配了条目但全是非法 IP 时不能退化成「放行全部」，否则等于把白名单关了。
        let allowed = AllowedIps::from_entries(&["not-an-ip".to_string()]);
        assert!(allowed.restrict);
        assert!(!allowed.permits("192.168.1.2".parse().unwrap()));
    }

    #[test]
    fn control_action_mapping() {
        assert_eq!(
            ControlAction::parse(&json!({ "action": "playpause" })).unwrap(),
            ControlAction::PlayPause
        );
        assert_eq!(
            ControlAction::parse(&json!({ "action": "Next" })).unwrap(),
            ControlAction::Next
        );
        assert_eq!(
            ControlAction::parse(&json!({ "action": "prev" })).unwrap(),
            ControlAction::Prev
        );
        assert_eq!(
            ControlAction::parse(&json!({ "action": "seek", "value": 42.5 })).unwrap(),
            ControlAction::Seek(42.5)
        );
        assert_eq!(
            ControlAction::parse(&json!({ "action": "volume", "value": 0.35 })).unwrap(),
            ControlAction::Volume(0.35)
        );
        // 百分数写法换算成 0~1。
        assert_eq!(
            ControlAction::parse(&json!({ "action": "volume", "value": 70 })).unwrap(),
            ControlAction::Volume(0.7)
        );
        // 越界值夹到合法区间。
        assert_eq!(
            ControlAction::parse(&json!({ "action": "volume", "value": 250 })).unwrap(),
            ControlAction::Volume(1.0)
        );

        assert!(ControlAction::parse(&json!({})).is_err());
        assert!(ControlAction::parse(&json!({ "action": "rewind" })).is_err());
        assert!(ControlAction::parse(&json!({ "action": "seek" })).is_err());
        assert!(ControlAction::parse(&json!({ "action": "seek", "value": -1 })).is_err());
    }

    #[test]
    fn state_serialization_maps_song_and_kernel() {
        let song = json!({
            "id": 123,
            "name": "晴天",
            "picUrl": "https://p1.music.126.net/a.jpg",
            "ar": [{ "name": "周杰伦" }, { "name": "杨瑞代" }],
            "al": { "name": "叶惠美" },
        });
        let kernel = json!({
            "playing": true,
            "paused": false,
            "positionSecs": 61.5,
            "durationSecs": 269.0,
            "url": "http://127.0.0.1/stream",
        });
        let state = state_from_parts(Some(&song), &kernel, 12, 0.5);
        assert_eq!(state["ok"], true);
        assert_eq!(state["title"], "晴天");
        assert_eq!(state["artist"], "周杰伦 / 杨瑞代");
        assert_eq!(state["album"], "叶惠美");
        assert_eq!(state["cover"], "https://p1.music.126.net/a.jpg");
        assert_eq!(state["playing"], true);
        assert_eq!(state["positionSecs"], 61.5);
        assert_eq!(state["durationSecs"], 269.0);
        assert_eq!(state["volume"], 0.5);
        assert_eq!(state["queueLength"], 12);
    }

    #[test]
    fn state_serialization_handles_missing_song_and_alt_cover_field() {
        let empty = state_from_parts(None, &json!({}), 0, 1.0);
        assert_eq!(empty["title"], "未在播放");
        assert_eq!(empty["artist"], "");
        assert_eq!(empty["cover"], "");
        assert_eq!(empty["playing"], false);
        assert_eq!(empty["positionSecs"], 0.0);

        // 只有 al.picUrl 没有顶层 picUrl 时也要取到封面。
        let song = json!({ "name": "a", "al": { "picUrl": "https://x/b.jpg" } });
        let state = state_from_parts(Some(&song), &json!({}), 0, 1.0);
        assert_eq!(state["cover"], "https://x/b.jpg");
        assert_eq!(state["artist"], "");
    }

    /// 单测桩后端：固定状态 + 记录收到的动作，用来验证 HTTP 路由这一层。
    struct StubBackend {
        actions: Mutex<Vec<String>>,
    }

    impl RemoteBackend for StubBackend {
        fn snapshot(&self) -> Value {
            state_from_parts(None, &json!({ "playing": false }), 3, 0.8)
        }

        fn control(&self, action: &ControlAction) -> Result<Value, String> {
            self.actions
                .lock()
                .unwrap()
                .push(action.label().to_string());
            Ok(self.snapshot())
        }
    }

    /// 起一个随机端口的真实 axum 服务（不依赖 Tauri 运行时），返回监听地址。
    ///
    /// 服务线程故意不回收：测试进程退出时一起结束，随机端口也不会和其它测试冲突。
    fn spawn_test_server(allowed: AllowedIps) -> SocketAddr {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("测试端口绑定失败");
        let addr = listener.local_addr().expect("测试地址读取失败");
        listener.set_nonblocking(true).expect("设置非阻塞失败");
        let router = build_router(Arc::new(ServerCtx {
            backend: Arc::new(StubBackend {
                actions: Mutex::new(Vec::new()),
            }),
            allowed,
        }));
        // 独立线程 + current_thread 运行时跑服务，测试主体用阻塞客户端请求。
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("测试运行时创建失败");
            runtime.block_on(async move {
                let listener =
                    tokio::net::TcpListener::from_std(listener).expect("tokio 监听器转换失败");
                let service = router.into_make_service_with_connect_info::<SocketAddr>();
                let _ = axum::serve(listener, service).await;
            });
        });
        addr
    }

    fn http_json(
        client: &reqwest::blocking::Client,
        method: &str,
        url: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut request = match method {
            "POST" => client.post(url),
            _ => client.get(url),
        };
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_string(&body).unwrap());
        }
        let response = request.send().expect("测试请求发送失败");
        let status = response.status().as_u16();
        let text = response.text().expect("测试响应读取失败");
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, value)
    }

    #[test]
    fn http_layer_serves_page_state_and_control() {
        let addr = spawn_test_server(AllowedIps::default());
        let base = format!("http://{addr}");
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("测试客户端创建失败");

        // 首页：控制页 HTML 必须能取到（include_str! 真的编进去了）。
        let page = client.get(format!("{base}/")).send().expect("首页请求失败");
        assert_eq!(page.status().as_u16(), 200);
        let html = page.text().expect("首页读取失败");
        assert!(html.contains("远程控制"), "控制页缺少标题");

        // 状态接口：字段形状固定。
        let (status, state) = http_json(&client, "GET", &format!("{base}/api/state"), None);
        assert_eq!(status, 200);
        assert_eq!(state["ok"], true);
        assert_eq!(state["queueLength"], 3);
        assert_eq!(state["volume"], 0.8);

        // 控制接口：合法动作 200 并回最新状态；非法动作 400。
        let (status, state) = http_json(
            &client,
            "POST",
            &format!("{base}/api/control"),
            Some(json!({ "action": "next" })),
        );
        assert_eq!(status, 200);
        assert_eq!(state["ok"], true);

        let (status, error) = http_json(
            &client,
            "POST",
            &format!("{base}/api/control"),
            Some(json!({ "action": "unknown" })),
        );
        assert_eq!(status, 400);
        assert_eq!(error["ok"], false);
    }

    #[test]
    fn http_layer_rejects_ip_outside_allowlist() {
        // 服务只监听回环地址，来源 127.0.0.1 不在白名单里，三个入口都应 403。
        let addr = spawn_test_server(AllowedIps::from_entries(&["192.168.1.20".to_string()]));
        let base = format!("http://{addr}");
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("测试客户端创建失败");

        let page = client.get(format!("{base}/")).send().expect("首页请求失败");
        assert_eq!(page.status().as_u16(), 403);
        let (state_status, state) = http_json(&client, "GET", &format!("{base}/api/state"), None);
        assert_eq!(state_status, 403);
        assert_eq!(state["ok"], false);
        let (control_status, _) = http_json(
            &client,
            "POST",
            &format!("{base}/api/control"),
            Some(json!({ "action": "playpause" })),
        );
        assert_eq!(control_status, 403);
    }
}
