//! 自动更新（M7）。
//!
//! 上游用 electron-updater，界面状态机在 `shared/appUpdate.ts`：
//! `status` ∈ idle / checking / available / not-available / downloading / downloaded / error；
//! 事件 `app-update:state` 把整个状态对象推给窗口，invoke 也返回同一个对象。
//! 这里按同样的字段名与状态机重写：
//!   - check：GitHub Releases API（`tag_name` / `body` / `published_at` / `assets`），
//!     失败再退回发布页的 `latest.json`（Tauri 更新清单格式）；
//!   - download：后台线程下载到 `appDataDir/updates`，进度按 `app-update:state` 推送；
//!   - quit-and-install：Tauri 版还没接安装器（需要 tauri-plugin-updater 与签名密钥），
//!     这里只把已下载路径写进状态并报错，让用户手动运行安装包。
//!
//! 注意：上游的 release 源是 AlgerMusicPlayer（Electron 版安装包）。
//! AMPtauri 自己的发布仓库定下来后，改 [`DEFAULT_REPO`] 一处即可；
//! 也可以先用配置 `set.appUpdateRepo` 覆盖，不用改代码。

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::AppHandle;

use crate::ipc_util;
use crate::AppState;

/// 发布仓库（GitHub owner/repo）。界面的「前往更新」也指向它。
///
/// AMPtauri 还没有自己的发布仓库，默认留空：此时检查更新直接返回「未配置更新源」，
/// 而不是去查上游 Electron 仓库（那会拿 5.x 的 Electron 安装包当成我们的更新）。
/// 发布仓库定下来后填这里，或用配置 `set.appUpdateRepo` 覆盖。
const DEFAULT_REPO: &str = "";
/// 检查更新的网络超时：接口很快，10 秒足够，也避免卡主线程太久。
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// 下载安装包的读块大小。
const DOWNLOAD_CHUNK: usize = 64 * 1024;
/// 下载进度推送节流。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// 单次下载上限，防呆。
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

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
    download_progress: f64,
    downloaded_bytes: u64,
    total_bytes: u64,
    bytes_per_second: f64,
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
            download_progress: 0.0,
            downloaded_bytes: 0,
            total_bytes: 0,
            bytes_per_second: 0.0,
            error_message: None,
            checked_at: None,
        }
    }
}

/// 候选安装包。
#[derive(Clone, Debug)]
struct PendingAsset {
    url: String,
    name: String,
    size: u64,
}

struct UpdateCtx {
    state: AppUpdateState,
    /// 检查到的新版本对应的安装包；下载完就留着给安装用。
    pending: Option<PendingAsset>,
    downloaded_path: Option<PathBuf>,
    /// 下载线程是否在跑
    download_running: bool,
    /// 检查线程是否在跑
    check_running: bool,
}

static CTX: OnceLock<Mutex<UpdateCtx>> = OnceLock::new();

fn ctx() -> MutexGuard<'static, UpdateCtx> {
    CTX.get_or_init(|| {
        Mutex::new(UpdateCtx {
            state: AppUpdateState::new("", &release_page_url(DEFAULT_REPO)),
            pending: None,
            downloaded_path: None,
            download_running: false,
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
        // 已经有结论（可更新/下载中/已下载）就不再重复检查，与上游一致。
        if guard.check_running
            || matches!(
                guard.state.status.as_str(),
                "available" | "downloading" | "downloaded"
            )
        {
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
                guard.pending = release.asset;
            } else {
                guard.state.status = "not-available".to_string();
                guard.state.available_version = None;
                guard.state.release_notes = String::new();
                guard.state.release_date = None;
                guard.pending = None;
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

/// 处理 `app-update:download`：起后台线程下载，进度按事件推送。
pub fn handle_download(app: &AppHandle, state: &AppState) -> Value {
    let updates_dir = updates_dir(state);

    let (asset, snapshot) = {
        let mut guard = ctx();
        if guard.download_running {
            return snapshot_json(&guard.state);
        }
        if guard.state.status == "downloaded" {
            return snapshot_json(&guard.state);
        }
        if guard.state.status != "available" {
            guard.state.status = "error".to_string();
            guard.state.error_message = Some("当前没有可下载的更新".to_string());
            let snapshot = guard.state.clone();
            drop(guard);
            broadcast(app, &snapshot);
            return snapshot_json(&snapshot);
        }
        let Some(asset) = guard.pending.clone() else {
            guard.state.status = "error".to_string();
            guard.state.error_message = Some("缺少安装包地址，请重新检查更新".to_string());
            let snapshot = guard.state.clone();
            drop(guard);
            broadcast(app, &snapshot);
            return snapshot_json(&snapshot);
        };
        guard.download_running = true;
        guard.state.status = "downloading".to_string();
        guard.state.download_progress = 0.0;
        guard.state.downloaded_bytes = 0;
        guard.state.total_bytes = asset.size;
        guard.state.bytes_per_second = 0.0;
        guard.state.error_message = None;
        guard.state.checked_at = Some(now_ms());
        (asset, guard.state.clone())
    };

    broadcast(app, &snapshot);
    let app_handle = app.clone();
    let spawn = std::thread::Builder::new()
        .name("app-update-download".into())
        .spawn(move || download_worker(app_handle, asset, updates_dir));
    if let Err(err) = spawn {
        let mut guard = ctx();
        guard.download_running = false;
        guard.state.status = "error".to_string();
        guard.state.error_message = Some(format!("下载线程启动失败: {err}"));
        let snapshot = guard.state.clone();
        drop(guard);
        broadcast(app, &snapshot);
    }
    snapshot_json(&snapshot)
}

/// 处理 `app-update:quit-and-install`。
///
/// 最小实现：Tauri 侧还没有安装器，这里明确报错并告知安装包路径；
/// 不偷偷启动一个来源不明的安装包（上游源是 Electron 版，装了会变成另一个应用）。
pub fn handle_quit_and_install(app: &AppHandle) -> Value {
    let (path, mut state) = {
        let guard = ctx();
        (guard.downloaded_path.clone(), guard.state.clone())
    };
    let message = match path {
        Some(path) if path.exists() => {
            format!(
                "自动安装尚未接入（需要 tauri-plugin-updater 与更新签名），请手动运行已下载的安装包：{}",
                path.display()
            )
        }
        _ => "还没有下载完成的安装包，请先下载更新".to_string(),
    };
    eprintln!("[update] quit-and-install: {message}");
    state.status = "error".to_string();
    state.error_message = Some(message);
    broadcast(app, &state);
    snapshot_json(&state)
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

/// 处理 `app-update:get-state`。
///
/// main.rs 目前对这个通道有硬编码的 `{status:"idle"}` 分支，走不到这里；
/// 这里按真实状态实现，等 lead 把分支删掉即可生效。
pub fn handle_get_state() -> Value {
    let guard = ctx();
    snapshot_json(&guard.state)
}

/// 后台下载线程。
fn download_worker(app: AppHandle, asset: PendingAsset, dir: Option<PathBuf>) {
    let result = match dir {
        Some(dir) => download_to_dir(&app, &asset, &dir),
        None => Err("拿不到 appDataDir，无法保存安装包".to_string()),
    };

    let mut guard = ctx();
    guard.download_running = false;
    match result {
        Ok(path) => {
            guard.state.status = "downloaded".to_string();
            guard.state.download_progress = 100.0;
            guard.state.downloaded_bytes = guard.state.total_bytes;
            guard.state.bytes_per_second = 0.0;
            guard.state.error_message = None;
            guard.state.checked_at = Some(now_ms());
            guard.downloaded_path = Some(path);
        }
        Err(message) => {
            eprintln!("[update] 下载失败: {message}");
            guard.state.status = "error".to_string();
            guard.state.error_message = Some(message);
            guard.state.checked_at = Some(now_ms());
        }
    }
    let snapshot = guard.state.clone();
    drop(guard);
    broadcast(&app, &snapshot);
}

fn updates_dir(state: &AppState) -> Option<PathBuf> {
    if state.app_data_dir.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(&state.app_data_dir).join("updates"))
}

fn download_to_dir(app: &AppHandle, asset: &PendingAsset, dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|err| format!("创建更新目录失败: {err}"))?;
    let file_name = sanitize_file_name(&asset.name);
    let target = dir.join(&file_name);
    let temp = dir.join(format!("{file_name}.part"));

    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(1800))
        .build()
        .map_err(|err| format!("HTTP 客户端创建失败: {err}"))?;
    let mut response = client
        .get(&asset.url)
        .header(reqwest::header::USER_AGENT, "AMP-Tauri")
        .send()
        .map_err(|err| format!("下载请求失败: {err}"))?;
    if !response.status().is_success() {
        return Err(format!("下载请求失败: HTTP {}", response.status().as_u16()));
    }

    let total = response.content_length().unwrap_or(asset.size);
    if total > MAX_DOWNLOAD_BYTES {
        return Err("安装包超过 512 MB 上限".to_string());
    }
    let mut file = fs::File::create(&temp).map_err(|err| format!("创建安装包文件失败: {err}"))?;
    let started = Instant::now();
    let mut last_emit = Instant::now();
    let mut downloaded: u64 = 0;
    let mut chunk = vec![0u8; DOWNLOAD_CHUNK];

    loop {
        let read = response
            .read(&mut chunk)
            .map_err(|err| format!("读取安装包失败: {err}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&chunk[..read])
            .map_err(|err| format!("写入安装包失败: {err}"))?;
        downloaded += read as u64;
        if downloaded > MAX_DOWNLOAD_BYTES {
            let _ = fs::remove_file(&temp);
            return Err("安装包超过 512 MB 上限".to_string());
        }

        if last_emit.elapsed() >= PROGRESS_INTERVAL {
            last_emit = Instant::now();
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            let mut guard = ctx();
            guard.state.status = "downloading".to_string();
            guard.state.downloaded_bytes = downloaded;
            guard.state.total_bytes = total;
            guard.state.download_progress = if total > 0 {
                (downloaded as f64 / total as f64 * 100.0).min(100.0)
            } else {
                0.0
            };
            guard.state.bytes_per_second = downloaded as f64 / elapsed;
            let snapshot = guard.state.clone();
            drop(guard);
            broadcast(app, &snapshot);
        }
    }

    file.flush()
        .map_err(|err| format!("写入安装包失败: {err}"))?;
    drop(file);
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&temp, &target).map_err(|err| format!("保存安装包失败: {err}"))?;
    println!("[update] 安装包已下载: {}", target.display());
    Ok(target)
}

/// 只留文件名，挡住资产名里的路径片段。
fn sanitize_file_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').to_string();
    if trimmed.is_empty() {
        "update-download".to_string()
    } else {
        trimmed
    }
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
    asset: Option<PendingAsset>,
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
        .header(reqwest::header::USER_AGENT, "AMP-Tauri")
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
        .header(reqwest::header::USER_AGENT, "AMP-Tauri")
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
        asset: pick_asset(body.get("assets")),
    })
}

/// 从 release 资产里挑 Windows 安装包；挑不到就退回第一个资产。
fn pick_asset(assets: Option<&Value>) -> Option<PendingAsset> {
    let list = assets?.as_array()?;
    let mut candidates: Vec<(i32, &Value)> = Vec::new();
    for asset in list {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(url) = asset.get("browser_download_url").and_then(Value::as_str) else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let is_archive = [
            ".exe",
            ".msi",
            ".zip",
            ".7z",
            ".tar.gz",
            ".dmg",
            ".appimage",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext));
        if !is_archive {
            continue;
        }
        let mut score = 0;
        if lower.contains("win") || lower.contains("windows") {
            score += 4;
        }
        if lower.contains("x64") || lower.contains("amd64") || lower.contains("x86_64") {
            score += 2;
        }
        if lower.contains("setup") || lower.contains("installer") {
            score += 1;
        }
        if lower.ends_with(".exe") || lower.ends_with(".msi") {
            score += 1;
        }
        candidates.push((score, asset));
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    let asset = candidates[0].1;
    Some(PendingAsset {
        url: asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        name: asset
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("update-download")
            .to_string(),
        size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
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
    let platform = body.get("platforms").and_then(|platforms| {
        platforms
            .get("windows-x86_64")
            .or_else(|| platforms.get("windows-aarch64"))
            .or_else(|| platforms.as_object().and_then(|map| map.values().next()))
    });
    let asset = platform.and_then(|entry| {
        let url = entry.get("url").and_then(Value::as_str)?.to_string();
        if url.is_empty() {
            return None;
        }
        Some(PendingAsset {
            name: url
                .rsplit('/')
                .next()
                .unwrap_or("update-download")
                .to_string(),
            url,
            size: entry.get("size").and_then(Value::as_u64).unwrap_or(0),
        })
    });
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
        asset,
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
            "published_at": "2026-01-01T00:00:00Z",
            "assets": [
                {"name": "app-linux.AppImage", "browser_download_url": "https://x/app.AppImage", "size": 10},
                {"name": "AlgerMusicPlayer-5.1.0-win-x64-setup.exe", "browser_download_url": "https://x/setup.exe", "size": 20}
            ]
        });
        let release = parse_github_release(&body).expect("应能解析");
        assert_eq!(release.version, "5.1.0");
        assert_eq!(release.notes, "更新说明");
        assert_eq!(release.date.as_deref(), Some("2026-01-01T00:00:00Z"));
        let asset = release.asset.expect("应选中 Windows 安装包");
        assert_eq!(asset.name, "AlgerMusicPlayer-5.1.0-win-x64-setup.exe");
        assert_eq!(asset.size, 20);
    }

    #[test]
    fn latest_json_is_parsed() {
        let body = json!({
            "version": "0.2.0",
            "notes": "notes",
            "pub_date": "2026-02-02T00:00:00Z",
            "platforms": {
                "windows-x86_64": {"url": "https://x/AMPtauri_0.2.0_x64-setup.exe", "size": 123}
            }
        });
        let release = parse_latest_json(&body).expect("应能解析");
        assert_eq!(release.version, "0.2.0");
        assert_eq!(release.notes, "notes");
        let asset = release.asset.expect("应有安装包");
        assert_eq!(asset.name, "AMPtauri_0.2.0_x64-setup.exe");
        assert_eq!(asset.size, 123);
    }

    #[test]
    fn missing_tag_is_an_error() {
        assert!(parse_github_release(&json!({})).is_err());
        assert!(parse_latest_json(&json!({})).is_err());
    }

    #[test]
    fn asset_name_is_sanitized() {
        assert_eq!(sanitize_file_name("../../evil.exe"), "evil.exe");
        assert_eq!(sanitize_file_name("C:\\tmp\\a b.exe"), "a_b.exe");
        assert_eq!(sanitize_file_name(""), "update-download");
    }
}
