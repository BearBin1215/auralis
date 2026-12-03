//! 本地 NCM API 服务：把 Rust 版网易云接口以 HTTP 暴露给渲染层。
//!
//! 上游渲染层约定 `baseURL = http://127.0.0.1:<musicApiPort>`，本模块负责：
//! 1. 端口探活（被占用就顺延，最多试 10 个）；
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

const MAX_PORT_TRIES: u16 = 10;

/// 启动 API 服务，返回实际监听端口。
pub fn start(config: &Value) -> Result<u16, String> {
    let preferred = config
        .pointer("/set/musicApiPort")
        .and_then(Value::as_u64)
        .unwrap_or(30488) as u16;

    let (listener, port) = bind_available(preferred)?;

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
        .route("/song/url/v1", get(song_url_v1).layer(cors))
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
fn bind_available(preferred: u16) -> Result<(TcpListener, u16), String> {
    let mut last_err = None;
    for offset in 0..MAX_PORT_TRIES {
        let port = preferred.saturating_add(offset);
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => {
                listener
                    .set_nonblocking(true)
                    .map_err(|e| format!("设置非阻塞失败: {e}"))?;
                if offset > 0 {
                    println!("[api] 端口 {preferred} 被占用，改用 {port}");
                }
                return Ok((listener, port));
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(format!(
        "端口 {preferred} 起连续 {MAX_PORT_TRIES} 个都被占用: {:?}",
        last_err
    ))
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
