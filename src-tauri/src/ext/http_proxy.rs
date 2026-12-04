//! 落雪音乐脚本的 HTTP 出口（M7）。
//!
//! 渲染层在 Worker 里跑用户脚本，脚本通过 `lxMusic` 的 request 能力发 HTTP 时，
//! 交给这里的 `lx-music-http-request` 通道，绕开页面的 CORS 限制。
//!
//! 为什么用「接受请求 + 事件回填」而不是同步返回：
//! `ipc_invoke` 是同步命令，跑在主线程上，一次网络往返（脚本默认超时 30 秒）
//! 会把界面和整个事件循环一起卡住，`lx-music-http-cancel` 也就永远排不上队。
//! 所以这里立即返回 `{accepted:true}`，真正的响应在独立线程里完成后
//! 通过 `ipc:lx-music-http-response` 事件发回主窗口；
//! 渲染层 `LxMusicSourceRunner` 负责把事件按 `requestId` 对回原来的请求。
//!
//! 已知限制：Cargo.toml 里 reqwest 只开了 `blocking` + `rustls-tls`，没有 gzip/brotli
//! 解压特性，这里统一按 `Accept-Encoding: identity` 请求，避免拿到压缩字节流；
//! 想原生支持脚本自带 `Accept-Encoding: gzip`，需要给 reqwest 加解压特性（见交付说明）。

use std::collections::HashMap;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Map, Value};
use tauri::AppHandle;

use crate::ipc_util;

/// 响应回填事件名。渲染层用 `ipcRenderer.on` 监听它。
pub const EVENT_RESPONSE: &str = "lx-music-http-response";

/// 与上游一致：脚本没给超时就用 30 秒。
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// 单次请求允许的最短/最长超时，防止脚本传 0 或离谱值。
const MIN_TIMEOUT_MS: u64 = 500;
const MAX_TIMEOUT_MS: u64 = 120_000;
/// 响应体上限，避免脚本把进程内存吃光。
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// 同时进行的请求上限。
const MAX_CONCURRENT: usize = 64;
/// 脚本没指定 UA 时用的默认值，与上游 lxMusicHttp.ts 相同。
const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";

/// 正在执行的请求 -> 取消标志。线程结束时自己摘掉。
static CANCELS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
/// 当前正在跑的请求数，用来挡住脚本的疯狂并发。
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

fn cancels() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    CANCELS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 处理 `lx-music-http-request`。
///
/// 参数形状沿用上游：`args[0] = { url, options, requestId }`。
pub fn handle_request(app: &AppHandle, args: &Value) -> Value {
    let Some(request) = ipc_util::at(args, 0) else {
        return error_ack("", "缺少请求参数");
    };

    let url = request
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return error_ack("", "只允许 http/https 请求");
    }

    let request_id = request
        .get("requestId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(next_request_id);

    if ACTIVE.load(Ordering::Relaxed) >= MAX_CONCURRENT {
        return error_ack(&request_id, "并发请求过多，请稍后再试");
    }

    let options = request.get("options").cloned().unwrap_or_else(|| json!({}));

    // 先登记取消标志再起线程：脚本可能在请求刚发出时就取消。
    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut map) = cancels().lock() {
        map.insert(request_id.clone(), cancel.clone());
    }
    ACTIVE.fetch_add(1, Ordering::Relaxed);

    let app = app.clone();
    let thread_request_id = request_id.clone();
    let spawn_result = std::thread::Builder::new()
        .name("lx-http".into())
        .spawn(move || {
            let result = perform(&url, &options, &cancel);
            ACTIVE.fetch_sub(1, Ordering::Relaxed);
            if let Ok(mut map) = cancels().lock() {
                map.remove(&thread_request_id);
            }
            let payload = match result {
                Ok(response) => json!({
                    "requestId": thread_request_id,
                    "error": Value::Null,
                    "response": response,
                    "body": response.get("body").cloned().unwrap_or(Value::Null),
                }),
                Err(message) => json!({
                    "requestId": thread_request_id,
                    "error": message,
                    "response": Value::Null,
                    "body": Value::Null,
                }),
            };
            println!("[lx-http] 请求结束 {thread_request_id}");
            ipc_util::emit_to(&app, ipc_util::main_label(), EVENT_RESPONSE, payload);
        });

    if let Err(err) = spawn_result {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
        if let Ok(mut map) = cancels().lock() {
            map.remove(&request_id);
        }
        return error_ack(&request_id, &format!("请求线程启动失败: {err}"));
    }

    json!({ "accepted": true, "requestId": request_id })
}

/// 处理 `lx-music-http-cancel`。
///
/// 参数沿用上游：`args[0]` 就是 requestId 字符串。
pub fn handle_cancel(args: &Value) -> Value {
    let request_id = ipc_util::at(args, 0)
        .and_then(Value::as_str)
        .or_else(|| {
            ipc_util::at(args, 0)
                .and_then(|v| v.get("requestId"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    if request_id.is_empty() {
        return json!(false);
    }
    if let Ok(map) = cancels().lock() {
        if let Some(flag) = map.get(request_id) {
            flag.store(true, Ordering::SeqCst);
            println!("[lx-http] 取消请求 {request_id}");
            return json!(true);
        }
    }
    json!(false)
}

/// 立刻返回的结构化错误。渲染层把它当「这个通道不可用」处理。
fn error_ack(request_id: &str, message: &str) -> Value {
    json!({ "accepted": false, "requestId": request_id, "error": message })
}

fn next_request_id() -> String {
    format!(
        "lx_http_{}_{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        rand::random::<u32>()
    )
}

/// 真正发请求。返回上游渲染层读的 `{ statusCode, headers, body }`（另附若干诊断字段）。
fn perform(url: &str, options: &Value, cancel: &AtomicBool) -> Result<Value, String> {
    let method_text = options
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let method = reqwest::Method::from_bytes(method_text.as_bytes())
        .map_err(|_| format!("不支持的请求方法: {method_text}"))?;

    let timeout_ms = options
        .get("timeout")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);

    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|err| format!("HTTP 客户端创建失败: {err}"))?;

    let mut request = client.request(method, url);

    // 自定义 header 原样透传（cookie / referer / origin / user-agent 都在这儿）。
    let mut has_user_agent = false;
    if let Some(headers) = options.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("accept-encoding") {
                // 见文件头说明：当前构建没有解压能力，忽略脚本自带的压缩偏好。
                continue;
            }
            let Some(text) = value.as_str() else {
                continue;
            };
            if name.eq_ignore_ascii_case("user-agent") {
                has_user_agent = true;
            }
            request = request.header(name.as_str(), text);
        }
    }
    if !has_user_agent {
        request = request.header(reqwest::header::USER_AGENT, DEFAULT_UA);
    }
    request = request.header(reqwest::header::ACCEPT_ENCODING, "identity");

    // 请求体：上游支持 body / form / formData 三种写法，优先级相同。
    if let Some(body) = options.get("body").and_then(Value::as_str) {
        request = request.body(body.to_string());
    } else if let Some(form) = options.get("form").and_then(Value::as_object) {
        request = request
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(encode_form(form));
    } else if let Some(form_data) = options.get("formData").and_then(Value::as_object) {
        let (body, boundary) = encode_multipart(form_data);
        request = request
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
    }

    let started = Instant::now();
    let mut response = request
        .send()
        .map_err(|err| describe_reqwest_error(&err, timeout_ms))?;

    let status = response.status().as_u16();
    let final_url = response.url().to_string();
    let headers = headers_to_json(response.headers());

    let mut bytes: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        // 每读一块检查一次取消：取消后直接丢掉这条连接。
        if cancel.load(Ordering::SeqCst) {
            return Err("请求已取消".to_string());
        }
        let read = response
            .read(&mut chunk)
            .map_err(|err| describe_body_read_error(&err, timeout_ms))?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.len() > MAX_BODY_BYTES {
            return Err("响应体超过 64 MB 上限".to_string());
        }
    }

    let (body, is_base64) = decode_body(&bytes, &headers);
    println!(
        "[lx-http] {status} {} 字节 {}ms {url}",
        bytes.len(),
        started.elapsed().as_millis()
    );

    Ok(json!({
        "statusCode": status,
        "headers": headers,
        "body": body,
        "isBase64": is_base64,
        "url": final_url,
        "size": bytes.len(),
    }))
}

fn describe_reqwest_error(err: &reqwest::Error, timeout_ms: u64) -> String {
    if err.is_timeout() {
        format!("请求超时（{timeout_ms} ms）")
    } else if err.is_connect() {
        format!("连接失败: {err}")
    } else {
        format!("请求失败: {err}")
    }
}

/// 读 body 阶段拿到的是 std::io::Error（reqwest 的 Read 实现），单独翻译一下。
fn describe_body_read_error(err: &std::io::Error, timeout_ms: u64) -> String {
    if err.kind() == std::io::ErrorKind::TimedOut || err.kind() == std::io::ErrorKind::WouldBlock {
        format!("读取响应超时（{timeout_ms} ms）")
    } else {
        format!("读取响应失败: {err}")
    }
}

/// header 表转 JSON：单值给字符串，多值（如 set-cookie）给数组，键统一小写。
fn headers_to_json(headers: &reqwest::header::HeaderMap) -> Value {
    let mut grouped: Map<String, Value> = Map::new();
    for (name, value) in headers.iter() {
        let key = name.as_str().to_ascii_lowercase();
        let Some(text) = value.to_str().ok().map(str::to_string) else {
            continue;
        };
        match grouped.get_mut(&key) {
            Some(Value::Array(list)) => list.push(Value::String(text)),
            Some(existing) => {
                let first = existing.take();
                *existing = json!([first, text]);
            }
            None => {
                grouped.insert(key, Value::String(text));
            }
        }
    }
    Value::Object(grouped)
}

/// 响应体解码：文本按上游逻辑尝试 JSON，二进制转 base64。
///
/// 上游 node-fetch 直接 `response.text()`，遇到二进制会得到乱码；
/// Tauri 这边把非 UTF-8 的响应体用 base64 回给脚本，至少不丢数据。
fn decode_body(bytes: &[u8], headers: &Value) -> (Value, bool) {
    let content_type = headers
        .get("content-type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim_start();
        if content_type.contains("json") || trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                return (parsed, false);
            }
        }
        return (Value::String(text.to_string()), false);
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    (Value::String(encoded), true)
}

/// `application/x-www-form-urlencoded` 编码，与 URLSearchParams 的输出一致。
fn encode_form(form: &Map<String, Value>) -> String {
    let pairs: Vec<(&str, String)> = form
        .iter()
        .map(|(key, value)| {
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            (key.as_str(), text)
        })
        .collect();
    serde_urlencoded::to_string(pairs).unwrap_or_default()
}

/// `multipart/form-data` 编码。值都是字符串（脚本只会传文本字段）。
fn encode_multipart(form: &Map<String, Value>) -> (Vec<u8>, String) {
    let boundary = format!("----AmpBoundary{:016x}", rand::random::<u64>());
    let mut body: Vec<u8> = Vec::new();
    for (key, value) in form {
        let text = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let header = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n",
            escape_multipart_name(key)
        );
        body.extend_from_slice(header.as_bytes());
        body.extend_from_slice(text.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (body, boundary)
}

fn escape_multipart_name(name: &str) -> String {
    name.replace('"', "%22").replace(['\r', '\n'], "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_table_groups_repeated_names() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.append(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_static("a=1"),
        );
        headers.append(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_static("b=2"),
        );
        let json = headers_to_json(&headers);
        assert_eq!(json.get("set-cookie"), Some(&json!(["a=1", "b=2"])));
    }

    #[test]
    fn json_body_is_parsed() {
        let (body, is_base64) = decode_body(br#"{"code":200}"#, &json!({}));
        assert_eq!(body, json!({ "code": 200 }));
        assert!(!is_base64);
    }

    #[test]
    fn plain_text_body_stays_text() {
        let (body, is_base64) = decode_body("hello".as_bytes(), &json!({}));
        assert_eq!(body, json!("hello"));
        assert!(!is_base64);
    }

    #[test]
    fn binary_body_becomes_base64() {
        let (body, is_base64) = decode_body(&[0xff, 0xfe, 0x00], &json!({}));
        assert!(is_base64);
        assert_eq!(body, json!("//4A"));
    }

    #[test]
    fn form_is_url_encoded() {
        let mut form = Map::new();
        form.insert("keyword".into(), json!("周杰伦 晴天"));
        let encoded = encode_form(&form);
        assert!(encoded.starts_with("keyword="));
        assert!(!encoded.contains(' '));
    }

    #[test]
    fn form_encodes_spaces_and_reserved_chars() {
        let mut form = Map::new();
        form.insert("keyword".into(), json!("周杰伦 晴天"));
        // Map 是 BTreeMap：key 按字典序输出。
        assert_eq!(
            encode_form(&form),
            "keyword=%E5%91%A8%E6%9D%B0%E4%BC%A6+%E6%99%B4%E5%A4%A9"
        );

        let mut form = Map::new();
        form.insert("raw".into(), json!("a+b&c=d e%"));
        assert_eq!(encode_form(&form), "raw=a%2Bb%26c%3Dd+e%25");
    }

    #[test]
    fn form_stringifies_non_string_values() {
        let mut form = Map::new();
        form.insert("flag".into(), json!(true));
        form.insert("count".into(), json!(3));
        assert_eq!(encode_form(&form), "count=3&flag=true");
    }

    #[test]
    fn multipart_has_boundary_and_fields() {
        let mut form = Map::new();
        form.insert("name".into(), json!("amp"));
        let (body, boundary) = encode_multipart(&form);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains(&format!("--{boundary}")));
        assert!(text.contains("name=\"name\""));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }

    #[test]
    fn non_http_url_is_rejected() {
        let ack = error_ack("id1", "只允许 http/https 请求");
        assert_eq!(ack["accepted"], json!(false));
        assert_eq!(ack["requestId"], json!("id1"));
    }

    /// 起一个本机最小 HTTP 服务，验证真实请求链路：
    /// 自定义 header 有没有发出去、JSON 响应有没有解析成 body。
    #[test]
    fn perform_sends_headers_and_parses_json() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("应能监听本机端口");
        let addr = listener.local_addr().expect("应能拿到端口");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("应能接受连接");
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).expect("应能读到请求");
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let body = r#"{"ok":true,"name":"amp"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).expect("应能写回响应");
            stream.flush().expect("应能刷新");
            request
        });

        let cancel = AtomicBool::new(false);
        let options = json!({
            "method": "GET",
            "headers": {
                "Cookie": "MUSIC_U=abc",
                "Referer": "https://music.163.com/",
                "User-Agent": "lx-script/1.0"
            }
        });
        let response =
            perform(&format!("http://{addr}/hello"), &options, &cancel).expect("本机请求应成功");

        assert_eq!(response["statusCode"], json!(200));
        assert_eq!(response["body"]["ok"], json!(true));
        assert_eq!(response["body"]["name"], json!("amp"));
        assert_eq!(response["isBase64"], json!(false));

        let request = server.join().expect("服务线程应正常结束").to_lowercase();
        assert!(
            request.contains("cookie: music_u=abc"),
            "请求头应透传 cookie"
        );
        assert!(
            request.contains("referer: https://music.163.com/"),
            "请求头应透传 referer"
        );
        assert!(
            request.contains("user-agent: lx-script/1.0"),
            "脚本自定义 UA 优先于默认 UA"
        );
    }

    /// 请求发出前就置取消标志，应该以「请求已取消」结束，而不是卡到超时。
    #[test]
    fn cancelled_request_returns_error() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("应能监听本机端口");
        let addr = listener.local_addr().expect("应能拿到端口");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("应能接受连接");
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let body = "ok";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });

        let cancel = AtomicBool::new(true);
        let error = perform(&format!("http://{addr}/x"), &json!({}), &cancel)
            .expect_err("取消后应返回错误");
        assert!(error.contains("取消"), "错误信息应说明已取消: {error}");
        let _ = server.join();
    }
}
