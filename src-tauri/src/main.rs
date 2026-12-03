#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api_server;
mod audio;
mod bootstrap;
mod webview_ext;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{json, Value};
use tauri::{Manager, State, WebviewUrl, WebviewWindowBuilder};

/// 进程级状态：配置的内存镜像 + 落盘路径。
///
/// 渲染层沿用上游 Electron 的 store 语义（`set-store-value` / `get-store-value`），
/// 这里保持同一份 JSON，后续里程碑再拆成更细的模块。
struct AppState {
    config: Mutex<Value>,
    config_path: PathBuf,
    /// 未实现通道只提示一次，避免刷屏。
    seen_unknown: Mutex<HashSet<String>>,
}

fn value_at<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .filter(|s| !s.is_empty())
        .try_fold(root, |cur, key| cur.get(key))
}

fn set_store_value(state: &AppState, key: &str, value: Value) {
    let snapshot = {
        let mut config = match state.config.lock() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[config] 锁异常: {e}");
                return;
            }
        };
        match key {
            "set" => config["set"] = value,
            "shortcuts" => config["shortcuts"] = value,
            other => {
                config[other] = value;
            }
        }
        config.clone()
    };

    if let Err(e) = bootstrap::write_atomic(&state.config_path, &snapshot) {
        eprintln!("[config] 写入失败: {e}");
    }
}

fn log_unknown(state: &AppState, kind: &str, channel: &str) {
    let mut seen = match state.seen_unknown.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let key = format!("{kind}:{channel}");
    if seen.insert(key) {
        println!("[ipc] 未实现（仅提示一次） {kind} {channel}");
    }
}

/// 枚举系统字体（注册表里的显示名，够字体选择器用）。
fn system_fonts() -> Vec<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;

    let paths = [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
        ),
    ];

    let mut names = std::collections::BTreeSet::new();
    for (root, path) in paths {
        if let Ok(key) = RegKey::predef(root).open_subkey_with_flags(path, KEY_READ) {
            for name in key.enum_keys().flatten() {
                let cleaned = clean_font_name(&name);
                if !cleaned.is_empty() {
                    names.insert(cleaned);
                }
            }
        }
    }
    names.into_iter().collect()
}

/// 去掉注册表字体名里的样式后缀与竖排标记。
fn clean_font_name(raw: &str) -> String {
    let name = raw.trim_start_matches('@');
    let base = name.split(" (").next().unwrap_or(name);
    base.trim().to_string()
}

/// 取本机对外 IPv4（远程控制页要展示给手机访问）。
fn local_ip_addresses() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("223.5.5.5:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                if let std::net::IpAddr::V4(v4) = addr.ip() {
                    if !v4.is_loopback() {
                        out.push(v4.to_string());
                    }
                }
            }
        }
    }
    out
}

fn disk_cache_config(config: &Value) -> Value {
    json!({
        "enabled": config.pointer("/set/enableDiskCache").cloned().unwrap_or(json!(true)),
        "directory": config.pointer("/set/diskCacheDir").cloned().unwrap_or(json!("")),
        "maxSizeMB": config.pointer("/set/diskCacheMaxSizeMB").cloned().unwrap_or(json!(4096)),
        "cleanupPolicy": config.pointer("/set/diskCacheCleanupPolicy").cloned().unwrap_or(json!("lru")),
    })
}

fn apply_disk_cache_config(state: &AppState, next: &Value) {
    let snapshot = {
        let mut config = match state.config.lock() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[config] 锁异常: {e}");
                return;
            }
        };
        if let Some(set) = config.get_mut("set").and_then(Value::as_object_mut) {
            if let Some(v) = next.get("enabled") {
                set.insert("enableDiskCache".into(), v.clone());
            }
            if let Some(v) = next.get("directory") {
                set.insert("diskCacheDir".into(), v.clone());
            }
            if let Some(v) = next.get("maxSizeMB") {
                set.insert("diskCacheMaxSizeMB".into(), v.clone());
            }
            if let Some(v) = next.get("cleanupPolicy") {
                set.insert("diskCacheCleanupPolicy".into(), v.clone());
            }
        }
        config.clone()
    };
    if let Err(e) = bootstrap::write_atomic(&state.config_path, &snapshot) {
        eprintln!("[config] 写入失败: {e}");
    }
}

#[tauri::command]
fn ipc_send(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    channel: String,
    args: Option<Value>,
) {
    let args = args.unwrap_or(Value::Null);
    match channel.as_str() {
        "set-store-value" => {
            let arr = args.as_array().cloned().unwrap_or_default();
            if let (Some(key), Some(value)) = (arr.first(), arr.get(1)) {
                if let Some(key) = key.as_str() {
                    set_store_value(&state, key, value.clone());
                }
            }
        }
        "minimize-window" => {
            let _ = window.minimize();
        }
        "maximize-window" => toggle_maximize(&window),
        "close-window" => {
            let _ = window.close();
        }
        "quit-app" => window.app_handle().exit(0),
        "mini-tray" => {
            // M0 还没有托盘，先最小化；M4 换成隐藏到托盘。
            let _ = window.minimize();
        }
        "restore-window" => {
            let _ = window.show();
            let _ = window.set_focus();
        }
        "update-play-state" | "update-current-song" | "set-ignore-mouse" => {
            // 播放状态、歌词窗鼠标穿透：M2/M5 接。
            log_unknown(&state, "send", channel.as_str());
        }
        other => log_unknown(&state, "send", other),
    }
}

#[tauri::command]
fn ipc_invoke(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    channel: String,
    args: Option<Value>,
) -> Value {
    let args = args.unwrap_or(Value::Null);
    match channel.as_str() {
        "is-window-maximized" => json!(window.is_maximized().unwrap_or(false)),
        "is-fullscreen" => json!(window.is_fullscreen().unwrap_or(false)),
        "toggle-fullscreen" => {
            let next = !window.is_fullscreen().unwrap_or(false);
            let _ = window.set_fullscreen(next);
            json!(next)
        }
        "get-store-value" => {
            let key = args
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("");
            let config = state
                .config
                .lock()
                .map(|c| c.clone())
                .unwrap_or(Value::Null);
            value_at(&config, key).cloned().unwrap_or(Value::Null)
        }
        "shortcuts:get-config" => {
            let config = state
                .config
                .lock()
                .map(|c| c.clone())
                .unwrap_or(Value::Null);
            config
                .get("shortcuts")
                .cloned()
                .unwrap_or_else(|| json!({}))
        }
        "app-update:get-state" => json!({ "status": "idle" }),
        "get-system-fonts" => json!(system_fonts()),
        "get-local-ip-addresses" => json!(local_ip_addresses()),
        "get-content-zoom" => {
            let config = state
                .config
                .lock()
                .map(|c| c.clone())
                .unwrap_or(Value::Null);
            config
                .pointer("/set/contentZoomFactor")
                .cloned()
                .unwrap_or(json!(1))
        }
        "get-disk-cache-config" => {
            let config = state
                .config
                .lock()
                .map(|c| c.clone())
                .unwrap_or(Value::Null);
            disk_cache_config(&config)
        }
        "set-disk-cache-config" => {
            if let Some(next) = args.as_array().and_then(|a| a.first()).cloned() {
                apply_disk_cache_config(&state, &next);
            }
            Value::Null
        }
        "get-remote-control-config" => Value::Null,
        other => {
            log_unknown(&state, "invoke", other);
            Value::Null
        }
    }
}

#[tauri::command]
fn shim_ready(payload: Option<Value>) {
    println!("[shim] ready {payload:?}");
}

/// 渲染层自检：Vue 挂载情况与首屏规模，用来在无截图环境下确认界面确实渲染了。
#[tauri::command]
fn ui_probe(probe: Option<Value>) {
    println!("[ui] probe {probe:?}");
}

#[tauri::command]
fn ui_error(err: Option<Value>) {
    println!("[ui] error {err:?}");
}

fn toggle_maximize(window: &tauri::WebviewWindow) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    } else {
        let _ = window.maximize();
    }
}

fn build_init_script(
    app: &tauri::AppHandle,
    config: &Value,
    app_data_dir: &str,
    api_port: u16,
) -> String {
    let bootstrap = json!({
        "set": config.get("set").cloned().unwrap_or_else(|| json!({})),
        "shortcuts": config.get("shortcuts").cloned().unwrap_or_else(|| json!({})),
        "ports": { "api": api_port, "assets": 0 },
        "version": app.package_info().version.to_string(),
        "platform": std::env::consts::OS,
        "isDev": cfg!(debug_assertions),
        "appDataDir": app_data_dir,
    });

    format!(
        "window.__AMP_BOOTSTRAP__ = {};\n{}",
        serde_json::to_string(&bootstrap).unwrap_or_else(|_| "{}".into()),
        include_str!("../assets/preload_shim.js")
    )
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            ipc_send,
            ipc_invoke,
            shim_ready,
            ui_probe,
            ui_error,
            audio::engine::audio_probe,
            audio::engine::audio_play,
            audio::engine::audio_pause,
            audio::engine::audio_resume,
            audio::engine::audio_stop,
            audio::engine::audio_seek,
            audio::engine::audio_set_volume,
            audio::engine::audio_set_rate,
            audio::engine::audio_set_eq,
            audio::engine::audio_devices,
            audio::engine::audio_set_device,
            audio::engine::audio_status
        ])
        .setup(|app| {
            let (mut config, config_path) = bootstrap::load(app.handle())?;
            let app_data_dir = app
                .path()
                .app_data_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();

            // 起本地 NCM API 服务；端口被占用时顺延并写回配置。
            let api_port = api_server::start(&config)?;
            let saved_port = config
                .pointer("/set/musicApiPort")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u16;
            if api_port != saved_port {
                config["set"]["musicApiPort"] = json!(api_port);
                if let Err(e) = bootstrap::write_atomic(&config_path, &config) {
                    eprintln!("[config] 回写端口失败: {e}");
                }
            }

            let script = build_init_script(app.handle(), &config, &app_data_dir, api_port);

            app.manage(AppState {
                config: Mutex::new(config),
                config_path: config_path.clone(),
                seen_unknown: Mutex::new(HashSet::new()),
            });

            // 原生播放内核：独立音频线程，窗口隐藏/WebView 挂起都不影响播放。
            let audio_engine = std::sync::Arc::new(audio::AudioEngine::start(app.handle().clone()));
            app.manage(audio_engine.clone());

            // 排障用自检：AMP_AUDIO_SELFTEST=1 时自动走一遍真实播放链路。
            if std::env::var("AMP_AUDIO_SELFTEST")
                .map(|v| v == "1")
                .unwrap_or(false)
            {
                let engine = audio_engine.clone();
                std::thread::spawn(move || audio::selftest::run(engine, api_port));
            }

            let window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title("AMP Tauri")
                    .inner_size(1200.0, 780.0)
                    .min_inner_size(900.0, 600.0)
                    .decorations(false)
                    .center()
                    .visible(true)
                    .initialization_script(&script)
                    .on_page_load(|webview, payload| {
                        println!("[page-load] {} {}", webview.label(), payload.url());
                    })
                    .build()?;

            println!(
                "[amp] window={} config={} api_port={}",
                window.label(),
                config_path.display(),
                api_port
            );

            // 性能实验用：AMP_PERF_HIDE_SECS=5 启动 5 秒后隐藏窗口；
            // 再加 AMP_PERF_SUSPEND=1 会在隐藏后调用 WebView2 的 TrySuspend。
            if let Ok(secs) = std::env::var("AMP_PERF_HIDE_SECS") {
                if let Ok(secs) = secs.parse::<u64>() {
                    let win = window.clone();
                    let suspend = std::env::var("AMP_PERF_SUSPEND")
                        .map(|v| v == "1")
                        .unwrap_or(false);
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(secs));
                        let _ = win.hide();
                        println!("[perf] 已隐藏窗口（{secs}s 后）");
                        if suspend {
                            std::thread::sleep(std::time::Duration::from_millis(1200));
                            let ok = webview_ext::try_suspend(&win);
                            println!("[perf] try_suspend 已发起={ok}");
                        }
                    });
                }
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("failed to run AMP Tauri");
}
