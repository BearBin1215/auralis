//! 落雪音乐脚本的 HTTP 出口（M7）。
//!
//! 由 LX 专用线程调用，不经过页面 IPC。
//! 请求 Accept-Encoding: identity，响应体受大小上限约束。

use std::io::Read as _;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Map, Value};

/// 与上游一致：脚本没给超时就用 30 秒。
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// 单次请求允许的最短/最长超时，防止脚本传 0 或离谱值。
const MIN_TIMEOUT_MS: u64 = 500;
const MAX_TIMEOUT_MS: u64 = 120_000;
/// 响应体上限，避免脚本把进程内存吃光。
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// 脚本没指定 UA 时用的默认值，与上游 lxMusicHttp.ts 相同。
const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";

/// 真正发请求。返回上游渲染层读的 `{ statusCode, headers, body }`（另附若干诊断字段）。
pub(crate) fn perform(url: &str, options: &Value) -> Result<Value, String> {
    let parsed = tauri::Url::parse(url).map_err(|_| "请求地址无效")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("只允许 http/https 请求".into());
    }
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
        "[lx-http] {status} {} 字节 {}ms",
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
        "连接失败".into()
    } else {
        "请求失败".into()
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
    let boundary = format!("----AuralisBoundary{:016x}", rand::random::<u64>());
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
        form.insert("name".into(), json!("auralis"));
        let (body, boundary) = encode_multipart(&form);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains(&format!("--{boundary}")));
        assert!(text.contains("name=\"name\""));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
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
            let body = r#"{"ok":true,"name":"auralis"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).expect("应能写回响应");
            stream.flush().expect("应能刷新");
            request
        });

        let options = json!({
            "method": "GET",
            "headers": {
                "Cookie": "MUSIC_U=abc",
                "Referer": "https://music.163.com/",
                "User-Agent": "lx-script/1.0"
            }
        });
        let response = perform(&format!("http://{addr}/hello"), &options).expect("本机请求应成功");

        assert_eq!(response["statusCode"], json!(200));
        assert_eq!(response["body"]["ok"], json!(true));
        assert_eq!(response["body"]["name"], json!("auralis"));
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
}
