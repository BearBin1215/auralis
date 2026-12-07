//! 内部网易云 API：复用上游 Axum 路由，在进程内分发，不启动 HTTP 监听。
//! 页面通过受限 Tauri 命令请求，登录凭据和代理由原生端补齐。

use std::collections::HashMap;
use std::sync::Arc;
use tauri::Manager;

use axum::extract::{Extension, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ncm_api_rs::server::ServerConfig;
use ncm_api_rs::{create_client, ApiClient, Query};
use serde_json::{json, Value};

pub struct ApiService {
    router: Router,
}

fn router() -> Router {
    let client = Arc::new(create_client(None));
    let config = ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        cors_origin: None,
        rate_limit: 0,
        rate_limit_window: 60,
    };
    Router::new()
        .route("/song/url/v1", get(song_url_v1))
        .route("/login/qr/key", get(login_qr_key))
        .route("/login/qr/create", get(login_qr_create))
        .route("/login/qr/check", get(login_qr_check))
        .fallback_service(ncm_api_rs::server::build_app_with_config(
            (*client).clone(),
            &config,
        ))
        .layer(Extension(client))
}

pub fn init(app: &tauri::AppHandle) {
    app.manage(ApiService { router: router() });
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRequest {
    path: String,
    #[serde(default = "get_method")]
    method: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    timeout_ms: Option<u64>,
}
fn get_method() -> String {
    "GET".into()
}

fn validate_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b))
    {
        return Err("只允许应用内网易云 API 路径".into());
    }
    Ok(())
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        _ => value.to_string(),
    }
}

pub async fn request(app: &tauri::AppHandle, request: ApiRequest) -> Result<Value, String> {
    use tauri::Manager;
    use tower::ServiceExt;
    validate_path(&request.path)?;
    let mut params = HashMap::<String, String>::new();
    for value in [&request.params, &request.data] {
        if let Some(fields) = value.as_object() {
            for (key, value) in fields {
                params.insert(key.clone(), scalar(value));
            }
        }
    }
    // 页面只能提交业务参数，登录态和代理始终由原生服务补齐。
    params.remove("cookie");
    params.remove("proxy");
    if let Some(cookie) = crate::session::cookie(app) {
        params.insert("cookie".into(), cookie);
    }
    let config = app.state::<crate::AppState>().config_copy();
    if config
        .pointer("/set/proxyConfig/enable")
        .and_then(Value::as_bool)
        == Some(true)
    {
        if let (Some(protocol), Some(host), Some(port)) = (
            config
                .pointer("/set/proxyConfig/protocol")
                .and_then(Value::as_str),
            config
                .pointer("/set/proxyConfig/host")
                .and_then(Value::as_str),
            config
                .pointer("/set/proxyConfig/port")
                .and_then(Value::as_u64),
        ) {
            if matches!(protocol, "http" | "https") {
                params.insert("proxy".into(), format!("{protocol}://{host}:{port}"));
            }
        }
    }
    if config.pointer("/set/enableRealIP").and_then(Value::as_bool) == Some(true) {
        if let Some(ip) = config.pointer("/set/realIP").and_then(Value::as_str) {
            params.insert("realIP".into(), ip.into());
        }
    }
    let method = request.method.to_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE") {
        return Err("不支持的请求方法".into());
    }
    let encoded = serde_urlencoded::to_string(params).map_err(|_| "API 参数编码失败")?;
    let builder = axum::http::Request::builder().method(method.as_str());
    let http_request = if method == "GET" {
        builder
            .uri(format!("{}?{encoded}", request.path))
            .body(axum::body::Body::empty())
    } else {
        builder
            .uri(&request.path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(encoded))
    }
    .map_err(|_| "API 请求构造失败")?;
    let router = app.state::<ApiService>().router.clone();
    let response = tokio::time::timeout(
        std::time::Duration::from_millis(request.timeout_ms.unwrap_or(15_000).clamp(500, 120_000)),
        router.oneshot(http_request),
    )
    .await
    .map_err(|_| "网易云 API 请求超时")?
    .map_err(|_| "网易云 API 请求失败")?;
    let status = response.status().as_u16();
    let login_cookie = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .filter(|value| value.contains('='))
        .collect::<Vec<_>>()
        .join("; ");
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|_| "API 响应过大或读取失败")?;
    let mut body: Value = serde_json::from_slice(&bytes).map_err(|_| "API 响应格式错误")?;
    if matches!(
        request.path.as_str(),
        "/login/qr/check" | "/login/cellphone"
    ) {
        if let Some(cookie) = body
            .get("cookie")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .or_else(|| (!login_cookie.is_empty()).then_some(login_cookie.as_str()))
            .filter(|_| matches!(body.get("code").and_then(Value::as_i64), Some(200 | 803)))
        {
            let save_app = app.clone();
            let cookie = cookie.to_string();
            tauri::async_runtime::spawn_blocking(move || {
                save_app
                    .state::<crate::session::Session>()
                    .set(Some(cookie))
            })
            .await
            .map_err(|_| "保存登录状态失败")??;
            crate::ipc_util::emit_all(app, "session:changed", true);
        }
    }
    if let Some(body) = body.as_object_mut() {
        body.remove("cookie");
    }
    if request.path == "/logout" {
        let save_app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            save_app.state::<crate::session::Session>().set(None)
        })
        .await
        .map_err(|_| "清除登录状态失败")??;
        crate::ipc_util::emit_all(app, "session:changed", false);
    }
    Ok(json!({ "status": status, "data": body }))
}

pub fn request_blocking(
    app: &tauri::AppHandle,
    path: &str,
    params: Value,
) -> Result<Value, String> {
    tauri::async_runtime::block_on(request(
        app,
        ApiRequest {
            path: path.into(),
            method: "GET".into(),
            params,
            data: Value::Null,
            timeout_ms: Some(8000),
        },
    ))
    .map(|value| value["data"].clone())
}

#[tauri::command]
pub async fn ncm_request(app: tauri::AppHandle, request: ApiRequest) -> Result<Value, String> {
    self::request(&app, request).await
}

#[tauri::command]
pub async fn lyric_ncm_request(
    app: tauri::AppHandle,
    request: ApiRequest,
) -> Result<Value, String> {
    if !matches!(request.path.as_str(), "/lyric" | "/lyric/new")
        || !request.method.eq_ignore_ascii_case("GET")
    {
        return Err("歌词窗口只能读取歌词接口".into());
    }
    self::request(&app, request).await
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
    query.proxy = params.get("proxy").cloned();
    query.real_ip = params.get("realIP").cloned();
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

    query.proxy = params.get("proxy").cloned();
    query.real_ip = params.get("realIP").cloned();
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
    use super::*;
    #[test]
    fn rejects_external_urls_and_path_traversal() {
        for path in [
            "https://example.com",
            "//example.com",
            "/../secret",
            "/song?cookie=secret",
            "/song#x",
            "/%2e%2e",
        ] {
            assert!(validate_path(path).is_err());
        }
        assert!(validate_path("/song/url/v1").is_ok());
        assert!(validate_path("/personal_fm").is_ok());
    }
}
