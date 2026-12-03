#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bootstrap;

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

fn build_init_script(app: &tauri::AppHandle, config: &Value, app_data_dir: &str) -> String {
    let bootstrap = json!({
        "set": config.get("set").cloned().unwrap_or_else(|| json!({})),
        "shortcuts": config.get("shortcuts").cloned().unwrap_or_else(|| json!({})),
        // M1 起换成真实探活后的端口。
        "ports": { "api": 30488, "assets": 30490 },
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
            ipc_send, ipc_invoke, shim_ready, ui_probe, ui_error
        ])
        .setup(|app| {
            let (config, config_path) = bootstrap::load(app.handle())?;
            let app_data_dir = app
                .path()
                .app_data_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let script = build_init_script(app.handle(), &config, &app_data_dir);

            app.manage(AppState {
                config: Mutex::new(config),
                config_path: config_path.clone(),
                seen_unknown: Mutex::new(HashSet::new()),
            });

            let window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title("AMP Tauri")
                    .inner_size(1200.0, 780.0)
                    .min_inner_size(900.0, 600.0)
                    .decorations(false)
                    .center()
                    .visible(true)
                    .initialization_script(&script)
                    .additional_browser_args(
                        "--disable-background-timer-throttling \
                     --disable-backgrounding-occluded-windows \
                     --disable-renderer-backgrounding \
                     --autoplay-policy=no-user-gesture-required",
                    )
                    .on_page_load(|webview, payload| {
                        println!("[page-load] {} {}", webview.label(), payload.url());
                    })
                    .build()?;

            println!(
                "[amp] window={} config={}",
                window.label(),
                config_path.display()
            );
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("failed to run AMP Tauri");
}
