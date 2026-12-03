//! 本地 NCM API 服务：把 Rust 版网易云接口以 HTTP 暴露给渲染层。
//!
//! 上游渲染层约定 `baseURL = http://127.0.0.1:<musicApiPort>`，本模块负责：
//! 1. 端口探活（被占用就顺延，最多试 10 个；全都不行返回 0，不拖垮应用启动）；
//! 2. 只监听回环地址；
//! 3. CORS：允许任意来源且不带凭据（渲染层登录态走 query 里的 cookie）；
//! 4. 在 Tauri 的异步运行时里起 axum 服务；
//! 5. 覆盖少数在 Rust 版实现里不可用的接口（见下）。

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;

use axum::extract::{Extension, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ncm_api_rs::server::ServerConfig;
use ncm_api_rs::{create_client, ApiClient, Query};
use serde_json::{json, Value};
use tower_http::cors::{Any, CorsLayer};

/// 只监听回环地址，来源不做限制（本地服务，认证靠 query 里的 cookie）。
const CORS_ORIGIN: Option<&str> = None;

/// 配置里缺端口时的默认值（与历史行为一致）。
const DEFAULT_API_PORT: u16 = 30488;

const MAX_PORT_TRIES: u16 = 10;

/// 端口回绕区间的下界：1024 以下是系统保留端口，不去碰。
const MIN_CANDIDATE_PORT: u16 = 1024;

/// 算从 `preferred` 起第 `offset` 个候选端口，超过 65535 后回绕到 1024。
///
/// 抽成纯函数是为了单测能覆盖「preferred 接近 65535」的溢出场景：
/// 直接写 `preferred + offset` 在 debug 构建会 panic，用 `saturating_add`
/// 又会让 65535 反复试同一个端口、其余候选全被浪费。
fn candidate_port(preferred: u16, offset: u16) -> u16 {
    let start = preferred.max(MIN_CANDIDATE_PORT);
    // 区间长度 = 65535 - 1024 + 1；用 u32 累加，最后取模回绕，u16 不会溢出。
    let span = u32::from(u16::MAX - MIN_CANDIDATE_PORT) + 1;
    let steps = u32::from(start - MIN_CANDIDATE_PORT) + u32::from(offset);
    (u32::from(MIN_CANDIDATE_PORT) + steps % span) as u16
}

/// 启动 API 服务，返回实际监听端口。
///
/// 端口全部不可用时返回 `Ok(0)`：本地 API 只是在线曲库/登录/下载取地址的辅助服务，
/// 它起不来不应该阻止应用启动（调用方把 0 当作「本次没有本地 API」处理）。
pub fn start(config: &Value) -> Result<u16, String> {
    let preferred = config
        .pointer("/set/musicApiPort")
        .and_then(Value::as_u64)
        .map(|value| value.clamp(u64::from(MIN_CANDIDATE_PORT), u64::from(u16::MAX)) as u16)
        .unwrap_or(DEFAULT_API_PORT);

    let Some((listener, port)) = bind_available(preferred) else {
        return Ok(0);
    };

    let server_config = ServerConfig {
        host: "127.0.0.1".to_string(),
        port,
        // ncm-api-rs 的 CORS 实现不能在开启 credentials 的同时允许任意请求头，
        // 渲染层也不需要浏览器 cookie，所以用「允许任意来源 + 不带凭据」。
        cors_origin: CORS_ORIGIN.map(str::to_string),
        rate_limit: 0,
        rate_limit_window: 60,
    };

    let client = Arc::new(create_client(None));
    let upstream = ncm_api_rs::server::build_app_with_config((*client).clone(), &server_config);

    // 上游 app 自带 CORS 层，外层覆盖路由必须自己加一份，否则浏览器会拒绝
    // （实测症状：/song/url/v1 在渲染层报 Network Error，curl 正常）。
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = Router::new()
        .route("/song/url/v1", get(song_url_v1).layer(cors.clone()))
        // 扫码登录三个接口：Rust 版返回结构与渲染层期望的 Node 版不一致，这里补齐
        .route("/login/qr/key", get(login_qr_key).layer(cors.clone()))
        .route("/login/qr/create", get(login_qr_create).layer(cors.clone()))
        .route("/login/qr/check", get(login_qr_check).layer(cors))
        .fallback_service(upstream)
        .layer(Extension(client));

    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::from_std(listener) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[api] 监听器转换失败: {e}");
                return;
            }
        };
        println!("[api] listening on http://127.0.0.1:{port}");
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("[api] 服务退出: {e}");
        }
    });

    Ok(port)
}

/// 从期望端口开始找第一个可绑定的端口。
///
/// 全部候选都不可用时返回 `None`（由 `start` 转成 `Ok(0)`），不会再往上抛 Err。
fn bind_available(preferred: u16) -> Option<(TcpListener, u16)> {
    let first = candidate_port(preferred, 0);
    let mut last_error = None;
    for offset in 0..MAX_PORT_TRIES {
        let port = candidate_port(preferred, offset);
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => match listener.set_nonblocking(true) {
                Ok(()) => {
                    if offset > 0 {
                        println!("[api] 端口 {first} 被占用，改用 {port}");
                    }
                    return Some((listener, port));
                }
                // 单个端口设置失败也继续试下一个，别让启动直接失败。
                Err(err) => {
                    last_error = Some(format!("端口 {port} 设置非阻塞失败: {err}"));
                }
            },
            Err(err) => {
                last_error = Some(format!("端口 {port} 绑定失败: {err}"));
            }
        }
    }
    eprintln!(
        "[api] 从 {first} 起连续 {MAX_PORT_TRIES} 个端口都不可用: {}；本地 API 不启动，应用继续运行（在线曲库/登录/下载取地址会失败）",
        last_error.as_deref().unwrap_or("未知原因")
    );
    None
}

/// 音质等级换算成 v0 接口需要的码率。
fn br_for_level(level: &str) -> i64 {
    match level {
        "standard" => 128_000,
        "higher" => 192_000,
        "exhigh" => 320_000,
        "lossless" => 999_000,
        // hires / jyeffect / jymaster / sky 都按最高码率要
        _ => 1_900_000,
    }
}

/// 把 query string 解析成 `ncm-api-rs` 的 Query（cookie 单独摘出来）。
fn query_from(raw: &Option<String>) -> Query {
    let params: HashMap<String, String> = raw
        .as_deref()
        .and_then(|q| serde_urlencoded::from_str(q).ok())
        .unwrap_or_default();
    let mut query = Query::new();
    for (k, v) in &params {
        query.params.insert(k.clone(), v.clone());
    }
    if let Some(cookie) = params.get("cookie") {
        query.cookie = Some(cookie.clone());
    }
    query
}

/// 覆盖 `/login/qr/key`。
///
/// 网易云原始接口返回平铺的 `{code, unikey}`，而渲染层照 Node 版写的是
/// `response.data.data.unikey`，这里补一层 `data` 包装。
async fn login_qr_key(
    Extension(client): Extension<Arc<ApiClient>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = query_from(&raw);
    match client.login_qr_key(&query).await {
        Ok(resp) => {
            let unikey = resp.body.get("unikey").cloned().unwrap_or(Value::Null);
            let code = resp.body.get("code").cloned().unwrap_or(json!(200));
            (
                StatusCode::OK,
                Json(json!({ "code": code, "data": { "unikey": unikey } })),
            )
                .into_response()
        }
        Err(e) => {
            eprintln!("[api] /login/qr/key 失败: {e}");
            (
                StatusCode::OK,
                Json(json!({ "code": 500, "msg": e.to_string() })),
            )
                .into_response()
        }
    }
}

/// 覆盖 `/login/qr/create`：Rust 版只给登录 URL、`qrimg` 是空字符串，
/// 这里用 qrcode 把 URL 画成 SVG data URL 塞回 `data.qrimg`，渲染层直接当图片用。
async fn login_qr_create(
    Extension(client): Extension<Arc<ApiClient>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = query_from(&raw);
    match client.login_qr_create(&query).await {
        Ok(resp) => {
            let mut body = resp.body.clone();
            let qrurl = body
                .pointer("/data/qrurl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(data) = body.get_mut("data").and_then(Value::as_object_mut) {
                data.insert("qrimg".to_string(), json!(qr_data_url(&qrurl)));
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(e) => {
            eprintln!("[api] /login/qr/create 失败: {e}");
            (
                StatusCode::OK,
                Json(json!({ "code": 500, "data": { "qrimg": "", "qrurl": "" } })),
            )
                .into_response()
        }
    }
}

/// 覆盖 `/login/qr/check`：`ncm-api-rs` 把登录 cookie 放在响应的 `cookie` 字段里，
/// 渲染层读的是响应体里的 `cookie`，这里合并进 body（803 才算登录成功，带 cookie）。
async fn login_qr_check(
    Extension(client): Extension<Arc<ApiClient>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = query_from(&raw);
    match client.login_qr_check(&query).await {
        Ok(resp) => {
            let mut body = resp.body.clone();
            if !resp.cookie.is_empty() {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("cookie".to_string(), json!(resp.cookie.join("; ")));
                }
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(e) => {
            eprintln!("[api] /login/qr/check 失败: {e}");
            (
                StatusCode::OK,
                Json(json!({ "code": 500, "msg": e.to_string() })),
            )
                .into_response()
        }
    }
}

/// 把登录 URL 画成二维码（SVG data URL，足够清晰且不用引入位图编码依赖）。
fn qr_data_url(text: &str) -> String {
    use base64::Engine as _;
    if text.is_empty() {
        return String::new();
    }
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else {
        return String::new();
    };
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(240, 240)
        .quiet_zone(true)
        .build();
    format!(
        "data:image/svg+xml;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(svg)
    )
}

/// 覆盖 `/song/url/v1`。
///
/// 上游 Rust 版实现用 eapi 调 `/api/song/enhance/player/url/v1`，实测返回 400；
/// v0 的 `/api/song/enhance/player/url` 正常。这里把 level 换算成 br 走 v0，
/// 并把响应补成 v1 的形状（带 level/encodeType），渲染层无需改动。
async fn song_url_v1(
    Extension(client): Extension<Arc<ApiClient>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let params: HashMap<String, String> = raw
        .and_then(|q| serde_urlencoded::from_str(&q).ok())
        .unwrap_or_default();

    let level = params
        .get("level")
        .cloned()
        .unwrap_or_else(|| "standard".to_string());

    let mut query = Query::new();
    for (k, v) in &params {
        query.params.insert(k.clone(), v.clone());
    }
    query.params.remove("level");
    query.params.remove("encodeType");
    query
        .params
        .insert("br".to_string(), br_for_level(&level).to_string());
    if let Some(cookie) = params.get("cookie") {
        query.cookie = Some(cookie.clone());
    }

    match client.song_url(&query).await {
        Ok(mut resp) => {
            if let Some(items) = resp.body.get_mut("data").and_then(Value::as_array_mut) {
                for item in items.iter_mut() {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("level".to_string(), json!(level));
                        obj.entry("encodeType").or_insert_with(|| json!("flac"));
                    }
                }
            }
            (StatusCode::OK, Json(resp.body)).into_response()
        }
        Err(e) => {
            eprintln!("[api] /song/url/v1 失败: {e}");
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "code": 400, "msg": e.to_string() })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::candidate_port;

    /// 常规路径：从配置端口开始逐个顺延。
    #[test]
    fn candidate_ports_increment_from_preferred() {
        assert_eq!(candidate_port(30488, 0), 30488);
        assert_eq!(candidate_port(30488, 9), 30497);
    }

    /// 接近 u16 上限时必须回绕，不能 panic、也不能反复试同一个端口。
    #[test]
    fn candidate_ports_wrap_near_u16_max() {
        assert_eq!(candidate_port(65535, 0), 65535);
        assert_eq!(candidate_port(65535, 1), 1024);
        assert_eq!(candidate_port(65535, 2), 1025);
        // 配置里填了 0 或低端口（历史上 `as u16` 会截断），也只从 1024 起试。
        assert_eq!(candidate_port(0, 0), 1024);
        assert_eq!(candidate_port(80, 5), 1029);
    }
}
