#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api_server;
mod audio;
mod bootstrap;
mod desktop;
mod ext;
mod ipc_util;
mod media;
mod source;
mod webview_ext;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use audio::AudioEngine;
use serde_json::{json, Value};
use tauri::{Manager, State};

/// 主窗口 label，重创/查找都靠它。
pub(crate) const MAIN_LABEL: &str = "main";

/// 进程级状态：配置的内存镜像 + 落盘路径 + 桌面外壳用到的运行时状态。
///
/// 渲染层沿用上游 Electron 的 store 语义（`set-store-value` / `get-store-value`），
/// 这里保持同一份 JSON。
pub(crate) struct AppState {
    pub config: Mutex<Value>,
    pub config_path: PathBuf,
    /// 未实现通道只提示一次，避免刷屏。
    pub seen_unknown: Mutex<HashSet<String>>,
    /// 渲染层 `update-current-song` 推上来的歌曲信息，托盘菜单与提示用。
    pub now_playing: Mutex<Option<Value>>,
    /// 渲染层 `update-play-state` 推上来的播放状态。
    pub playing: Mutex<bool>,
    /// 是否正在退出：退出时不再拦截窗口关闭。
    pub quitting: AtomicBool,
    /// 是否处于迷你播放条模式。
    pub mini_mode: AtomicBool,
    /// 进入迷你模式前的窗口状态。
    pub pre_mini: Mutex<Option<desktop::window::WindowState>>,
    /// 窗口状态落盘节流。
    pub last_window_save: Mutex<Instant>,
    pub api_port: u16,
    pub app_data_dir: String,
}

impl AppState {
    pub fn config_copy(&self) -> Value {
        self.config.lock().map(|c| c.clone()).unwrap_or(Value::Null)
    }

    /// 改内存里的配置并立刻写盘。
    pub fn mutate_config(&self, mutate: impl FnOnce(&mut Value)) {
        let snapshot = {
            let Ok(mut config) = self.config.lock() else {
                eprintln!("[config] 锁异常");
                return;
            };
            mutate(&mut config);
            config.clone()
        };
        if let Err(err) = bootstrap::write_atomic(&self.config_path, &snapshot) {
            eprintln!("[config] 写入失败: {err}");
        }
    }

    pub fn set_quitting(&self) {
        self.quitting.store(true, Ordering::SeqCst);
    }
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
        // 上游 Windows 语义：close = 退出（托盘常驻走 mini-tray）。
        "close-window" => {
            state.set_quitting();
            window.app_handle().exit(0);
        }
        "quit-app" => {
            state.set_quitting();
            window.app_handle().exit(0);
        }
        "mini-tray" => {
            desktop::window::hide_to_tray(&window.app_handle().clone());
        }
        "restore-window" => {
            let app = window.app_handle().clone();
            desktop::window::exit_mini_mode(&app);
        }
        "mini-window" => {
            desktop::window::enter_mini_mode(&window.app_handle().clone());
        }
        "resize-window" => {
            let arr = args.as_array().cloned().unwrap_or_default();
            let width = arr.first().and_then(Value::as_f64).unwrap_or(1200.0);
            let height = arr.get(1).and_then(Value::as_f64).unwrap_or(780.0);
            desktop::window::resize_window(&window.app_handle().clone(), width, height);
        }
        "resize-mini-window" => {
            let show_playlist = args
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_bool)
                .unwrap_or(false);
            desktop::window::resize_mini_window(&window.app_handle().clone(), show_playlist);
        }
        "update-play-state" => {
            let playing = args
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Ok(mut slot) = state.playing.lock() {
                *slot = playing;
            }
            desktop::tray::refresh(&window.app_handle().clone());
        }
        "update-current-song" => {
            let song = args.as_array().and_then(|a| a.first()).cloned();
            if let Ok(mut slot) = state.now_playing.lock() {
                *slot = song;
            }
            desktop::tray::refresh(&window.app_handle().clone());
        }
        "disable-shortcuts" => desktop::shortcuts::disable(),
        "enable-shortcuts" => desktop::shortcuts::enable(&window.app_handle().clone()),
        // 其余通道交给各功能域自己认领（歌词窗 / 下载与曲库 / 扩展能力）。
        other => {
            let app = window.app_handle().clone();
            let handled = desktop::lyric::handle_send(&app, state.inner(), other, &args)
                || media::handle_send(&app, state.inner(), other, &args)
                || ext::handle_send(&app, state.inner(), other, &args)
                || source::handle_send(&app, state.inner(), other, &args);
            if !handled {
                log_unknown(&state, "send", other);
            }
        }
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
            let config = state.config_copy();
            config
                .get("shortcuts")
                .cloned()
                .unwrap_or_else(|| json!({}))
        }
        "shortcuts:validate" => {
            let payload = args
                .as_array()
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            desktop::shortcuts::validate(&payload)
        }
        "shortcuts:save" => {
            let payload = args
                .as_array()
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(Value::Null);
            desktop::shortcuts::save(&window.app_handle().clone(), payload)
        }
        "get-window-state" => {
            let config = state.config_copy();
            config.get("windowState").cloned().unwrap_or(Value::Null)
        }
        "reset-window-state" => {
            state.mutate_config(|config| {
                if let Some(object) = config.as_object_mut() {
                    object.remove("windowState");
                }
            });
            Value::Null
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
        // 其余通道交给各功能域自己认领（歌词窗 / 下载与曲库 / 扩展能力）。
        other => {
            let app = window.app_handle().clone();
            let result = desktop::lyric::handle_invoke(&app, state.inner(), other, &args)
                .or_else(|| media::handle_invoke(&app, state.inner(), other, &args))
                .or_else(|| ext::handle_invoke(&app, state.inner(), other, &args))
                .or_else(|| source::handle_invoke(&app, state.inner(), other, &args));
            match result {
                Some(value) => value,
                None => {
                    log_unknown(&state, "invoke", other);
                    Value::Null
                }
            }
        }
    }
}

/// 排障用：查系统里当前媒体会话，确认 SMTC 是否上屏。
#[tauri::command]
fn smtc_debug() -> Value {
    desktop::smtc::debug_current_session()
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

fn build_init_script(app: &tauri::AppHandle, state: &AppState) -> String {
    let config = state.config_copy();
    let now_playing = state.now_playing.lock().ok().and_then(|slot| slot.clone());
    let playing = state.playing.lock().map(|p| *p).unwrap_or(false);
    let audio = app
        .try_state::<std::sync::Arc<AudioEngine>>()
        .map(|engine| engine.status())
        .unwrap_or(Value::Null);

    let bootstrap = json!({
        "set": config.get("set").cloned().unwrap_or_else(|| json!({})),
        "shortcuts": config.get("shortcuts").cloned().unwrap_or_else(|| json!({})),
        "ports": { "api": state.api_port, "assets": 0 },
        "version": app.package_info().version.to_string(),
        "platform": std::env::consts::OS,
        "isDev": cfg!(debug_assertions),
        "appDataDir": state.app_data_dir,
        // 窗口被销毁重建时，渲染层据此接上仍在播放的内核状态。
        "audio": audio,
        "nowPlaying": now_playing,
        "playing": playing,
    });

    format!(
        "window.__AMP_BOOTSTRAP__ = {};\n{}",
        serde_json::to_string(&bootstrap).unwrap_or_else(|_| "{}".into()),
        include_str!("../assets/preload_shim.js")
    )
}

fn main() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // 第二次启动：把已有窗口叫出来。
            println!("[single-instance] 已有实例在运行，唤起主窗口");
            desktop::window::show_main_window(app);
        }))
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
            audio::engine::audio_status,
            smtc_debug
        ]);

    let app = builder
        .setup(|app| {
            let handle = app.handle().clone();
            let (mut config, config_path) = bootstrap::load(&handle)?;
            let app_data_dir = handle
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

            app.manage(AppState {
                config: Mutex::new(config),
                config_path: config_path.clone(),
                seen_unknown: Mutex::new(HashSet::new()),
                now_playing: Mutex::new(None),
                playing: Mutex::new(false),
                quitting: AtomicBool::new(false),
                mini_mode: AtomicBool::new(false),
                pre_mini: Mutex::new(None),
                last_window_save: Mutex::new(Instant::now() - std::time::Duration::from_secs(1)),
                api_port,
                app_data_dir,
            });

            // 原生播放内核：独立音频线程，窗口隐藏/销毁都不影响播放。
            let audio_engine = std::sync::Arc::new(AudioEngine::start(handle.clone()));
            app.manage(audio_engine.clone());

            // 系统媒体控制（SMTC）线程，窗口创建后由 window 模块绑定 HWND。
            desktop::smtc::init(&handle, audio_engine.clone());

            // 托盘、全局快捷键、主窗口。
            if let Err(err) = desktop::tray::init(&handle) {
                eprintln!("[tray] 初始化失败: {err}");
            }
            desktop::shortcuts::init(&handle);
            // 各功能域的初始化：歌词窗事件、下载/曲库目录、扩展与更新状态。
            desktop::lyric::init(&handle);
            media::init(&handle);
            ext::init(&handle);
            source::init(&handle);
            desktop::window::create_main_window(&handle)?;

            println!(
                "[amp] config={} api_port={}",
                config_path.display(),
                api_port
            );

            // 排障用：AMP_SMTC_DEBUG=1 时定期打印系统媒体会话，确认 SMTC 是否上屏。
            if std::env::var("AMP_SMTC_DEBUG")
                .map(|v| v == "1")
                .unwrap_or(false)
            {
                let handle = handle.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    if handle.get_webview_window(MAIN_LABEL).is_none() {
                        println!("[smtc-debug] 界面已销毁");
                    }
                    println!("[smtc-debug] {:?}", desktop::smtc::debug_current_session());
                });
            }

            // 排障用自检：AMP_AUDIO_SELFTEST=1 时自动走一遍真实播放链路。
            if std::env::var("AMP_AUDIO_SELFTEST")
                .map(|v| v == "1")
                .unwrap_or(false)
            {
                let engine = audio_engine.clone();
                std::thread::spawn(move || audio::selftest::run(engine, api_port));
            }

            // 性能实验用：AMP_PERF_HIDE_SECS=5 启动 5 秒后隐藏窗口；
            // 再加 AMP_PERF_SUSPEND=1 会在隐藏后调用 WebView2 的 TrySuspend。
            if let Ok(secs) = std::env::var("AMP_PERF_HIDE_SECS") {
                if let Ok(secs) = secs.parse::<u64>() {
                    let handle = handle.clone();
                    let suspend = std::env::var("AMP_PERF_SUSPEND")
                        .map(|v| v == "1")
                        .unwrap_or(false);
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(secs));
                        desktop::window::hide_to_tray(&handle);
                        println!("[perf] 已隐藏窗口（{secs}s 后）");
                        if suspend {
                            std::thread::sleep(std::time::Duration::from_millis(1200));
                            if let Some(win) = handle.get_webview_window(MAIN_LABEL) {
                                let ok = webview_ext::try_suspend(&win);
                                println!("[perf] try_suspend 已发起={ok}");
                            }
                        }
                    });
                }
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build AMP Tauri");

    app.run(|handle, event| {
        if let tauri::RunEvent::ExitRequested { api, code, .. } = &event {
            let state = handle.state::<AppState>();
            // 窗口关掉不等于退出：托盘还在，播放内核还要继续跑。
            if code.is_none() && !state.quitting.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
    });
}
