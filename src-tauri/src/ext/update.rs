//! 自动更新（M7）。
//!
//! 上游用 electron-updater，界面状态机在 `shared/appUpdate.ts`：
//! `status` ∈ idle / checking / available / not-available / error；
//! 事件 `app-update:state` 把整个状态对象推给窗口，invoke 也返回同一个对象。
//! 这里按同样的字段名与状态机重写：
//!   - check：GitHub Releases API（`tag_name` / `body` / `published_at`），
//!     失败再退回发布页的 `latest.json`（Tauri 更新清单格式）；
//!   - open-release-page：用系统默认浏览器打开发布页，安装包由用户自行下载安装。
//!
//! 注意：上游的 release 源是 AlgerMusicPlayer（Electron 版安装包）。
//! Auralis 自己的发布仓库定下来后，改 [`DEFAULT_REPO`] 一处即可；
//! 也可以先用配置 `set.appUpdateRepo` 覆盖，不用改代码。

use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::AppHandle;

use crate::ipc_util;
use crate::AppState;

/// 发布仓库（GitHub owner/repo）。界面的「前往更新」也指向它。
///
/// 不要留空，也不要填成上游的 Electron 仓库，否则会把上游 5.x 的 Electron 安装包
/// 当成我们的更新。留空时检查更新直接返回「未配置更新源」；配置 `set.appUpdateRepo`
/// 可覆盖这里。
const DEFAULT_REPO: &str = "BearBin1215/auralis";
/// 检查更新的网络超时：接口很快，10 秒足够，也避免卡主线程太久。
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// 与渲染层 `AppUpdateState` 字段一一对应（camelCase）。
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AppUpdateState {
    supported: bool,
    status: String,
    current_version: String,
    available_version: Option<String>,
    release_notes: String,
    release_date: Option<String>,
    release_page_url: String,
    error_message: Option<String>,
    checked_at: Option<u64>,
}

impl AppUpdateState {
    fn new(current_version: &str, release_page_url: &str) -> Self {
        Self {
            supported: true,
            status: "idle".to_string(),
            current_version: current_version.to_string(),
            available_version: None,
            release_notes: String::new(),
            release_date: None,
            release_page_url: release_page_url.to_string(),
            error_message: None,
            checked_at: None,
        }
    }
}

struct UpdateCtx {
    state: AppUpdateState,
    /// 检查线程是否在跑
    check_running: bool,
}

static CTX: OnceLock<Mutex<UpdateCtx>> = OnceLock::new();

fn ctx() -> MutexGuard<'static, UpdateCtx> {
    CTX.get_or_init(|| {
        Mutex::new(UpdateCtx {
            state: AppUpdateState::new("", &release_page_url(DEFAULT_REPO)),
            check_running: false,
        })
    })
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 启动时初始化：把当前版本号写进状态。
pub fn init(app: &AppHandle) {
    let version = app.package_info().version.to_string();
    let mut guard = ctx();
    guard.state.current_version = version;
    guard.state.supported = true;
}

fn release_page_url(repo: &str) -> String {
    if repo.trim().is_empty() {
        return String::new();
    }
    format!("https://github.com/{repo}/releases/latest")
}

fn snapshot_json(state: &AppUpdateState) -> Value {
    serde_json::to_value(state).unwrap_or(Value::Null)
}

fn broadcast(app: &AppHandle, state: &AppUpdateState) {
    ipc_util::emit_to(
        app,
        ipc_util::main_label(),
        "app-update:state",
        snapshot_json(state),
    );
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 处理 `app-update:check`（`args[0]` 是「是否用户手动点击」）。
///
/// 网络检查放到后台线程：`ipc_invoke` 是同步命令、跑在主线程上，
/// 如果这里直接等 GitHub 接口（还要 latest.json 兜底），界面会僵住十几秒。
/// 所以这里只把状态切到 `checking` 并立刻返回，结果用 `app-update:state` 事件推给界面。
pub fn handle_check(app: &AppHandle, state: &AppState, args: &Value) -> Value {
    let manual = ipc_util::bool_at(args, 0).unwrap_or(false);
    let config = state.config_copy();
    let repo = config
        .pointer("/set/appUpdateRepo")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|repo| repo.contains('/'))
        .or_else(|| {
            let fallback = DEFAULT_REPO.trim().to_string();
            (!fallback.is_empty()).then_some(fallback)
        })
        .unwrap_or_default();

    // 没有配置发布仓库时直接给出可读结论，别去查一个不属于本项目的仓库。
    if repo.is_empty() {
        let snapshot = {
            let mut guard = ctx();
            guard.check_running = false;
            guard.state.status = "error".to_string();
            guard.state.error_message =
                Some("未配置更新源：请在设置里填写更新仓库（owner/repo）".to_string());
            guard.state.checked_at = Some(now_ms());
            guard.state.clone()
        };
        broadcast(app, &snapshot);
        return snapshot_json(&snapshot);
    }

    let snapshot = {
        let mut guard = ctx();
        // 已经有结论（可更新）就不再重复检查，与上游一致。
        if guard.check_running || guard.state.status == "available" {
            return snapshot_json(&guard.state);
        }
        guard.check_running = true;
        guard.state.status = "checking".to_string();
        guard.state.error_message = None;
        guard.state.release_page_url = release_page_url(&repo);
        guard.state.checked_at = Some(now_ms());
        guard.state.clone()
    };
    broadcast(app, &snapshot);

    let app_handle = app.clone();
    let spawn = std::thread::Builder::new()
        .name("app-update-check".into())
        .spawn(move || check_worker(app_handle, repo, manual));
    if let Err(err) = spawn {
        let mut guard = ctx();
        guard.check_running = false;
        guard.state.status = "error".to_string();
        guard.state.error_message = Some(format!("检查更新线程启动失败: {err}"));
        let snapshot = guard.state.clone();
        drop(guard);
        broadcast(app, &snapshot);
    }
    snapshot_json(&snapshot)
}

/// 检查更新的后台线程。
fn check_worker(app: AppHandle, repo: String, manual: bool) {
    let current_version = {
        let guard = ctx();
        if guard.state.current_version.is_empty() {
            app.package_info().version.to_string()
        } else {
            guard.state.current_version.clone()
        }
    };

    let result = fetch_latest_release(&repo);
    let mut guard = ctx();
    guard.check_running = false;
    match result {
        Ok(release) => {
            let newer = is_newer_version(&release.version, &current_version);
            println!(
                "[update] release={} 当前={current_version} 有更新={newer}",
                release.version
            );
            guard.state.checked_at = Some(now_ms());
            guard.state.error_message = None;
            if newer {
                guard.state.status = "available".to_string();
                guard.state.available_version = Some(release.version);
                guard.state.release_notes = release.notes;
                guard.state.release_date = release.date;
            } else {
                guard.state.status = "not-available".to_string();
                guard.state.available_version = None;
                guard.state.release_notes = String::new();
                guard.state.release_date = None;
            }
        }
        Err(message) => {
            eprintln!("[update] 检查更新失败: {message}");
            guard.state.status = "error".to_string();
            guard.state.error_message = Some(if manual {
                message
            } else {
                format!("检查更新失败: {message}")
            });
            guard.state.checked_at = Some(now_ms());
        }
    }
    let snapshot = guard.state.clone();
    drop(guard);
    broadcast(&app, &snapshot);
}

/// 处理 `app-update:open-release-page`：用系统默认浏览器打开发布页。
pub fn handle_open_release_page() -> Value {
    let url = {
        let guard = ctx();
        let url = guard.state.release_page_url.clone();
        if url.is_empty() {
            release_page_url(DEFAULT_REPO)
        } else {
            url
        }
    };
    match open_in_browser(&url) {
        Ok(()) => json!(true),
        Err(err) => {
            eprintln!("[update] 打开发布页失败: {err}");
            json!(false)
        }
    }
}

/// 处理 `app-update:get-state`：返回当前状态快照。
pub fn handle_get_state() -> Value {
    let guard = ctx();
    snapshot_json(&guard.state)
}

fn open_in_browser(url: &str) -> std::io::Result<()> {
    // rundll32 的 FileProtocolHandler 是 Windows 上最省事的外部打开方式，
    // 不需要给 Cargo.toml 增加 shell 相关特性。
    std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
        .map(|_| ())
}

// ---------------------------------------------------------------------------
// 检查更新：GitHub API 优先，latest.json 兜底
// ---------------------------------------------------------------------------

struct ReleaseInfo {
    version: String,
    notes: String,
    date: Option<String>,
}

fn fetch_latest_release(repo: &str) -> Result<ReleaseInfo, String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(CHECK_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|err| format!("HTTP 客户端创建失败: {err}"))?;

    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let api_error = match client
        .get(&api_url)
        .header(reqwest::header::USER_AGENT, "Auralis")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
    {
        Ok(response) if response.status().is_success() => {
            let body: Value = response
                .json()
                .map_err(|err| format!("解析 release 失败: {err}"))?;
            return parse_github_release(&body);
        }
        Ok(response) => format!("GitHub API 返回 HTTP {}", response.status().as_u16()),
        Err(err) => format!("GitHub API 请求失败: {err}"),
    };
    eprintln!("[update] {api_error}，尝试 latest.json 兜底");

    let manifest_url = format!("https://github.com/{repo}/releases/latest/download/latest.json");
    match client
        .get(&manifest_url)
        .header(reqwest::header::USER_AGENT, "Auralis")
        .send()
    {
        Ok(response) if response.status().is_success() => {
            let body: Value = response
                .json()
                .map_err(|err| format!("解析 latest.json 失败: {err}"))?;
            parse_latest_json(&body)
        }
        Ok(response) => Err(format!(
            "{api_error}; latest.json 也返回 HTTP {}",
            response.status().as_u16()
        )),
        Err(err) => Err(format!("{api_error}; latest.json 请求失败: {err}")),
    }
}

fn parse_github_release(body: &Value) -> Result<ReleaseInfo, String> {
    let tag = body
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "release 缺少 tag_name".to_string())?;
    let version = normalize_version(tag);
    if version.is_empty() {
        return Err(format!("无法解析版本号: {tag}"));
    }
    Ok(ReleaseInfo {
        version,
        notes: body
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        date: body
            .get("published_at")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// Tauri 更新清单（`latest.json`）兜底解析。
fn parse_latest_json(body: &Value) -> Result<ReleaseInfo, String> {
    let version = normalize_version(
        body.get("version")
            .and_then(Value::as_str)
            .ok_or_else(|| "latest.json 缺少 version".to_string())?,
    );
    if version.is_empty() {
        return Err("latest.json 的 version 无法解析".to_string());
    }
    Ok(ReleaseInfo {
        version,
        notes: body
            .get("notes")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        date: body
            .get("pub_date")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// `v5.1.0` -> `5.1.0`。
fn normalize_version(tag: &str) -> String {
    tag.trim().trim_start_matches(['v', 'V']).trim().to_string()
}

/// 远程版本是否比当前版本新。按点分数字逐段比较，非数字段只看数字前缀。
fn is_newer_version(remote: &str, current: &str) -> bool {
    let remote_parts = version_parts(remote);
    let current_parts = version_parts(current);
    let len = remote_parts.len().max(current_parts.len());
    for index in 0..len {
        let remote_part = remote_parts.get(index).copied().unwrap_or(0);
        let current_part = current_parts.get(index).copied().unwrap_or(0);
        if remote_part != current_part {
            return remote_part > current_part;
        }
    }
    false
}

fn version_parts(version: &str) -> Vec<u64> {
    let normalized = normalize_version(version);
    // 预发布后缀（-beta.1 / +build）不参与比较，只取主体版本号。
    let core = normalized.split(['-', '+']).next().unwrap_or("");
    core.split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_version_is_detected() {
        assert!(is_newer_version("5.1.0", "0.1.0"));
        assert!(is_newer_version("0.2.0", "0.1.9"));
        assert!(is_newer_version("v1.0.0", "0.9.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.0.9", "0.1.0"));
    }

    #[test]
    fn version_parts_ignore_suffixes() {
        assert_eq!(version_parts("v1.2.3-beta.1"), vec![1, 2, 3]);
        assert_eq!(version_parts("1.0"), vec![1, 0]);
    }

    #[test]
    fn github_release_is_parsed() {
        let body = json!({
            "tag_name": "v5.1.0",
            "body": "更新说明",
            "published_at": "2026-01-01T00:00:00Z"
        });
        let release = parse_github_release(&body).expect("应能解析");
        assert_eq!(release.version, "5.1.0");
        assert_eq!(release.notes, "更新说明");
        assert_eq!(release.date.as_deref(), Some("2026-01-01T00:00:00Z"));
    }

    #[test]
    fn latest_json_is_parsed() {
        let body = json!({
            "version": "0.2.0",
            "notes": "notes",
            "pub_date": "2026-02-02T00:00:00Z"
        });
        let release = parse_latest_json(&body).expect("应能解析");
        assert_eq!(release.version, "0.2.0");
        assert_eq!(release.notes, "notes");
        assert_eq!(release.date.as_deref(), Some("2026-02-02T00:00:00Z"));
    }

    #[test]
    fn missing_tag_is_an_error() {
        assert!(parse_github_release(&json!({})).is_err());
        assert!(parse_latest_json(&json!({})).is_err());
    }
}
