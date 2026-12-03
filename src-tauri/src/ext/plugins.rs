//! 自定义音源插件与落雪音源脚本的导入（M7）。
//!
//! 返回形状照上游 `fileManager.ts` 的 `import-custom-api-plugin` /
//! `import-lx-music-script`：
//!   - 自定义 API 插件 → `{ name, content }`，`content` 是 JSON 原文；
//!   - 落雪音源脚本   → `{ name, content }`，`content` 是脚本文本。
//!
//! 用户取消选择时返回 `null`（上游语义）。
//! 校验或读写失败时返回 `{ error }`——shim 的 invoke 会把 Rust 侧异常吞成 null，
//! 渲染层就没有任何提示了，所以错误必须放进返回值里。
//!
//! 除返回内容外，还会把文件另存一份到 `appDataDir/musicSource`（JSON 插件）或
//! `appDataDir/lxMusicScript`（落雪脚本），方便用户自己管理、下次按文件重新导入。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::ipc_util;
use crate::AppState;

/// 自定义 API 插件目录名（相对 appDataDir）。
const MUSIC_SOURCE_DIR: &str = "musicSource";
/// 落雪音源脚本目录名（相对 appDataDir）。
const LX_SCRIPT_DIR: &str = "lxMusicScript";
/// 单文件上限：插件/脚本都远用不到这么大，挡住误选大文件。
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// 远程拉取插件的超时。
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Windows 不允许用作文件名的设备名。
const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 导入自定义 API 插件（`import-custom-api-plugin`）。
pub fn handle_import_custom_api(app: &AppHandle, state: &AppState) -> Value {
    let Some(path) = pick_file(app, "选择自定义音源配置文件", &["json"]) else {
        return Value::Null;
    };
    let content = match read_text_file(&path) {
        Ok(text) => text,
        Err(message) => return error_payload(&message),
    };
    if let Err(message) = validate_custom_api_plugin(&content) {
        return error_payload(&message);
    }
    let name = plugin_name(&content, &path);
    let dir = dir_of(state, MUSIC_SOURCE_DIR);
    let saved = dir
        .as_ref()
        .and_then(|dir| save_copy(dir, &name, "json", &content));
    success_payload(&name, &content, saved, "custom-api", dir)
}

/// 导入落雪音源脚本（`import-lx-music-script`）。
pub fn handle_import_lx_script(app: &AppHandle, state: &AppState) -> Value {
    let Some(path) = pick_file(app, "选择落雪音源脚本文件", &["js"]) else {
        return Value::Null;
    };
    let content = match read_text_file(&path) {
        Ok(text) => text,
        Err(message) => return error_payload(&message),
    };
    if let Err(message) = validate_lx_script(&content) {
        return error_payload(&message);
    }
    let name = lx_script_name(&content, &path);
    let dir = dir_of(state, LX_SCRIPT_DIR);
    let saved = dir
        .as_ref()
        .and_then(|dir| save_copy(dir, &name, "js", &content));
    success_payload(&name, &content, saved, "lx-script", dir)
}

/// 导入「音源插件」（`import-music-source-plugin`）。
///
/// 这个通道名在上游 v5.1.0 里已经不再调用，但 shim 仍暴露了这个方法；
/// 这里按文件后缀分派：`.json` 走自定义 API 插件，`.js` 走落雪脚本。
pub fn handle_import_music_source_plugin(app: &AppHandle, state: &AppState) -> Value {
    let Some(path) = pick_file(app, "选择音源插件文件", &["json", "js"]) else {
        return Value::Null;
    };
    let content = match read_text_file(&path) {
        Ok(text) => text,
        Err(message) => return error_payload(&message),
    };
    import_by_content(state, &path, &content)
}

/// 从 URL 拉取音源插件（`fetch-music-source-plugin`）。
///
/// 参数沿用 shim：`args[0]` 是 URL 字符串。
pub fn handle_fetch_music_source_plugin(state: &AppState, args: &Value) -> Value {
    let url = ipc_util::str_at(args, 0).unwrap_or("").trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return error_payload("只允许 http/https 地址");
    }
    let client = match reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(FETCH_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(err) => return error_payload(&format!("HTTP 客户端创建失败: {err}")),
    };
    let response = match client
        .get(url)
        .header(reqwest::header::USER_AGENT, "AMP-Tauri")
        .send()
    {
        Ok(response) => response,
        Err(err) => return error_payload(&format!("下载插件失败: {err}")),
    };
    if !response.status().is_success() {
        return error_payload(&format!(
            "下载插件失败: HTTP {}",
            response.status().as_u16()
        ));
    }
    let text = match response.text() {
        Ok(text) => text,
        Err(err) => return error_payload(&format!("读取插件内容失败: {err}")),
    };
    if text.len() as u64 > MAX_FILE_BYTES {
        return error_payload("插件内容超过 4 MB 上限");
    }
    // 从 URL 里取文件名，用来判断类型和兜底命名。
    let file_name = url
        .rsplit('/')
        .next()
        .unwrap_or("plugin")
        .split('?')
        .next()
        .unwrap_or("plugin");
    let is_script = file_name.ends_with(".js") || text.contains("globalThis.lx");
    let path = PathBuf::from(if is_script {
        "plugin.js"
    } else {
        "plugin.json"
    });
    import_with_hint(state, &path, &text, is_script)
}

/// 按内容判定类型后导入并落盘。
fn import_by_content(state: &AppState, path: &Path, content: &str) -> Value {
    let is_script = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("js"))
        .unwrap_or(false)
        || content.contains("globalThis.lx");
    import_with_hint(state, path, content, is_script)
}

fn import_with_hint(state: &AppState, path: &Path, content: &str, is_script: bool) -> Value {
    if is_script {
        if let Err(message) = validate_lx_script(content) {
            return error_payload(&message);
        }
        let name = lx_script_name(content, path);
        let dir = dir_of(state, LX_SCRIPT_DIR);
        let saved = dir
            .as_ref()
            .and_then(|dir| save_copy(dir, &name, "js", content));
        return success_payload(&name, content, saved, "lx-script", dir);
    }

    if let Err(message) = validate_custom_api_plugin(content) {
        return error_payload(&message);
    }
    let name = plugin_name(content, path);
    let dir = dir_of(state, MUSIC_SOURCE_DIR);
    let saved = dir
        .as_ref()
        .and_then(|dir| save_copy(dir, &name, "json", content));
    success_payload(&name, content, saved, "custom-api", dir)
}

fn success_payload(
    name: &str,
    content: &str,
    saved: Option<PathBuf>,
    kind: &str,
    dir: Option<PathBuf>,
) -> Value {
    json!({
        "name": name,
        "content": content,
        "type": kind,
        "path": saved.map(|p| p.to_string_lossy().to_string()),
        // 目录里已有的同类插件：留给后续「已导入列表」用，当前渲染层忽略。
        "files": dir.map(|d| list_files(&d)).unwrap_or_default(),
    })
}

fn error_payload(message: &str) -> Value {
    eprintln!("[ext] 导入音源失败: {message}");
    json!({ "error": message })
}

fn pick_file(app: &AppHandle, title: &str, extensions: &[&str]) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_title(title)
        .add_filter("支持的文件", extensions);
    // 挂到主窗口上，对话框才会跟着应用窗口走，而不是飘在桌面角落。
    if let Some(window) = app.get_webview_window(crate::MAIN_LABEL) {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_file()
}

fn read_text_file(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|err| format!("读取文件信息失败: {err}"))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err("文件超过 4 MB 上限".to_string());
    }
    fs::read_to_string(path).map_err(|err| format!("读取文件失败: {err}"))
}

/// 自定义 API 插件的最小校验，与上游一致：必须是合法 JSON 且带 name / apiUrl。
fn validate_custom_api_plugin(content: &str) -> Result<(), String> {
    let data: Value =
        serde_json::from_str(content).map_err(|err| format!("不是合法的 JSON 文件: {err}"))?;
    let name = data.get("name").and_then(Value::as_str).unwrap_or("");
    let api_url = data.get("apiUrl").and_then(Value::as_str).unwrap_or("");
    if name.trim().is_empty() {
        return Err("插件缺少 name 字段".to_string());
    }
    if api_url.trim().is_empty() {
        return Err("插件缺少 apiUrl 字段".to_string());
    }
    Ok(())
}

/// 落雪脚本校验，与上游一致：必须出现 lx 相关入口代码。
fn validate_lx_script(content: &str) -> Result<(), String> {
    if !(content.contains("globalThis.lx")
        || content.contains("lx.on")
        || content.contains("EVENT_NAMES"))
    {
        return Err("不是有效的落雪音源脚本：找不到 globalThis.lx 相关代码".to_string());
    }
    if !content.contains("@name") {
        // 上游只是警告，不阻断导入。
        println!("[ext] 落雪脚本缺少 @name 元信息，名称用文件名兜底");
    }
    Ok(())
}

fn plugin_name(content: &str, path: &Path) -> String {
    serde_json::from_str::<Value>(content)
        .ok()
        .and_then(|data| data.get("name").and_then(Value::as_str).map(str::to_string))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| file_stem(path))
}

fn lx_script_name(content: &str, path: &Path) -> String {
    header_field(content, "@name").unwrap_or_else(|| file_stem(path))
}

/// 从脚本头部注释里取 `@xxx` 字段，和渲染层 parseScriptInfo 的规则保持一致。
fn header_field(content: &str, tag: &str) -> Option<String> {
    let header_end = content.find("*/")?;
    let header = &content[..header_end + 2];
    for line in header.lines() {
        let trimmed = line.trim().trim_start_matches('*').trim();
        if let Some(rest) = trimmed.strip_prefix(tag) {
            let value = rest.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| "plugin".to_string())
}

fn dir_of(state: &AppState, name: &str) -> Option<PathBuf> {
    // appDataDir 拿不到时宁可只返回内容，也不往当前工作目录乱写。
    if state.app_data_dir.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(&state.app_data_dir).join(name))
}

/// 把内容另存一份到目标目录；文件名做安全化并去重。失败不影响导入本身。
fn save_copy(dir: &Path, name: &str, extension: &str, content: &str) -> Option<PathBuf> {
    if let Err(err) = fs::create_dir_all(dir) {
        eprintln!("[ext] 创建目录失败 {}: {err}", dir.display());
        return None;
    }
    let stem = sanitize_file_stem(name);
    let mut path = dir.join(format!("{stem}.{extension}"));
    let mut index = 1;
    while path.exists() && index < 100 {
        path = dir.join(format!("{stem}-{index}.{extension}"));
        index += 1;
    }
    match fs::write(&path, content) {
        Ok(()) => Some(path),
        Err(err) => {
            eprintln!("[ext] 保存副本失败 {}: {err}", path.display());
            None
        }
    }
}

/// 去掉文件名里 Windows 不接受的字符，并限制长度。
fn sanitize_file_stem(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | '(' | ')') {
            out.push(ch);
        } else {
            out.push('_');
        }
        if out.chars().count() >= 80 {
            break;
        }
    }
    let trimmed = out.trim_matches(['.', ' ', '_']).to_string();
    if trimmed.is_empty() {
        return "plugin".to_string();
    }
    if RESERVED_NAMES
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(&trimmed))
    {
        return format!("file-{trimmed}");
    }
    trimmed
}

/// 列出目录里已有的音源文件（渲染层暂时没用到，留给后续「已导入列表」）。
fn list_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_api_plugin_requires_name_and_api_url() {
        assert!(validate_custom_api_plugin(r#"{"name":"x","apiUrl":"https://a"}"#).is_ok());
        assert!(validate_custom_api_plugin(r#"{"name":"x"}"#).is_err());
        assert!(validate_custom_api_plugin(r#"{"apiUrl":"https://a"}"#).is_err());
        assert!(validate_custom_api_plugin("not json").is_err());
    }

    #[test]
    fn lx_script_requires_lx_marker() {
        assert!(validate_lx_script("globalThis.lx = {}").is_ok());
        assert!(validate_lx_script("lx.on('request', () => {})").is_ok());
        assert!(validate_lx_script("console.log(1)").is_err());
    }

    #[test]
    fn script_name_comes_from_header() {
        let script = "/*\n * @name 我的音源\n * @version 1.0.0\n */\nglobalThis.lx = {}";
        assert_eq!(lx_script_name(script, Path::new("fallback.js")), "我的音源");
    }

    #[test]
    fn script_name_falls_back_to_file_stem() {
        let script = "globalThis.lx = {}";
        assert_eq!(lx_script_name(script, Path::new("abc.js")), "abc");
    }

    #[test]
    fn plugin_name_falls_back_to_file_stem() {
        let content = r#"{"name":"","apiUrl":"https://a"}"#;
        assert_eq!(plugin_name(content, Path::new("plug.json")), "plug");
    }

    #[test]
    fn file_stem_is_sanitized() {
        assert_eq!(sanitize_file_stem("a/b:c*d"), "a_b_c_d");
        assert_eq!(sanitize_file_stem(".."), "plugin");
        assert_eq!(sanitize_file_stem("我的音源"), "我的音源");
        assert_eq!(sanitize_file_stem("CON"), "file-CON");
        assert!(sanitize_file_stem(&"x".repeat(200)).chars().count() <= 80);
    }

    #[test]
    fn header_field_reads_only_header_block() {
        let script = "/*\n * @name A\n */\nglobalThis.lx = {}";
        assert_eq!(header_field(script, "@name"), Some("A".to_string()));
        assert_eq!(header_field("globalThis.lx = {}", "@name"), None);
    }
}
