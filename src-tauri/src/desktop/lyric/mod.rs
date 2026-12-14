//! 原生桌面歌词的生命周期、设置与数据加载。
//!
//! native 负责线程与取词调度，window 负责 Win32 输入，render 负责绘制，
//! model 负责歌词解析。此模块统一提供桌面歌词的应用入口。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

#[cfg(debug_assertions)]
mod diagnostics;
mod model;
mod native;
mod raw_mouse;
mod render;
mod window;
use self::model::{DisplayMode, Settings, CORRECTION_KEY, SETTINGS_KEY, SETTINGS_VERSION_KEY};
use self::native::VisibilityRequest;
use crate::{ipc_util, AppState, MAIN_LABEL};

const BOUNDS_KEY: &str = "lyricWindowBounds";

pub fn init(app: &AppHandle) {
    let _ = app.manage(native::NativeState::default());
}

pub fn restore(app: &AppHandle) {
    if app
        .state::<AppState>()
        .config
        .lock()
        .is_ok_and(|config| model::should_restore_window(&config))
    {
        native::set_visibility(app, VisibilityRequest::Restore);
    }
}

pub fn is_open(app: &AppHandle) -> bool {
    native::is_open(app)
}
pub fn is_locked(app: &AppHandle) -> bool {
    read_settings(app).is_lock
}
pub fn unlock(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || set_locked(&app, false));
}

pub fn toggle(app: &AppHandle) {
    native::set_visibility(app, VisibilityRequest::Toggle);
}

fn notify_window_state(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let channel = if is_open(&handle) {
            "lyric-window-ready"
        } else {
            "lyric-window-closed"
        };
        if handle.get_webview_window(MAIN_LABEL).is_some() {
            ipc_util::emit_to(&handle, MAIN_LABEL, channel, Value::Null);
        }
        super::tray::refresh(&handle);
    });
}

pub fn handle_send(app: &AppHandle, channel: &str, args: &Value) -> bool {
    match channel {
        "open-lyric" => native::set_visibility(app, VisibilityRequest::Open),
        "close-lyric" => native::set_visibility(app, VisibilityRequest::Close),
        "toggle-lyric" => toggle(app),
        "send-lyric" => {
            if let Some((document, song)) =
                ipc_util::at(args, 0).and_then(model::parse_host_payload)
            {
                native::set_document(app, document, song);
            }
        }
        #[cfg(debug_assertions)]
        "debug-lyric-lock" if crate::debug_ipc_enabled() => {
            if let Some(locked) = ipc_util::bool_at(args, 0) {
                set_locked(app, locked);
            }
        }
        _ => return false,
    }
    true
}

pub fn handle_invoke(
    app: &AppHandle,
    state: &AppState,
    channel: &str,
    args: &Value,
) -> Option<Value> {
    match channel {
        "lyric:is-open" => Some(json!(is_open(app))),
        "lyric:correction" => {
            let id = ipc_util::at(args, 0)?;
            let correction = ipc_util::at(args, 1)?.as_f64()?.clamp(-10.0, 10.0);
            let key = model::song_key(id);
            let result = state.try_mutate_config(|config| {
                if !config[CORRECTION_KEY].is_object() {
                    config[CORRECTION_KEY] = json!({});
                }
                config[CORRECTION_KEY][&key] = json!(correction);
            });
            Some(match result {
                Ok(_) => {
                    native::update_correction(app);
                    json!({"ok":true})
                }
                Err(error) => json!({"ok":false,"error":error}),
            })
        }
        "lyric-legacy-migrate" => {
            let value = ipc_util::at(args, 0).unwrap_or(&Value::Null);
            Some(match migrate_legacy_snapshot(app, value) {
                Ok(()) => json!({"ok": true}),
                Err(error) => json!({"ok": false, "error": error}),
            })
        }
        _ => None,
    }
}

fn read_settings(app: &AppHandle) -> Settings {
    app.state::<AppState>()
        .config
        .lock()
        .map(|config| Settings::from_config(&config))
        .unwrap_or_default()
}

fn update_settings(app: &AppHandle, update: impl FnOnce(&mut Settings)) {
    if let Err(error) = app.state::<AppState>().try_mutate_config(|config| {
        let mut settings = Settings::from_config(config);
        update(&mut settings);
        settings.validate();
        config[SETTINGS_KEY] = json!(settings);
    }) {
        eprintln!("[lyric] 歌词设置保存失败: {error}");
        return;
    }
    settings_changed(app);
}

fn settings_changed(app: &AppHandle) {
    native::settings_changed(app);
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || super::tray::refresh(&handle));
}

fn set_locked(app: &AppHandle, locked: bool) {
    update_settings(app, |s| s.is_lock = locked);
}

fn cycle_mode(app: &AppHandle) {
    update_settings(app, |s| {
        s.display_mode = match s.display_mode {
            DisplayMode::Scroll => DisplayMode::Single,
            DisplayMode::Single => DisplayMode::Double,
            DisplayMode::Double => DisplayMode::Scroll,
        };
    });
}
fn adjust_font_size(app: &AppHandle, delta: f32) {
    update_settings(app, |s| s.font_size += delta);
}
fn set_text_color(app: &AppHandle, color: String) {
    update_settings(app, |s| s.text_color = color);
}
fn toggle_translation(app: &AppHandle) {
    update_settings(app, |s| s.show_translation = !s.show_translation);
}
fn toggle_lock(app: &AppHandle) {
    update_settings(app, |s| s.is_lock = !s.is_lock);
}
fn set_color(app: &AppHandle, color: String) {
    update_settings(app, |s| s.highlight_color = color);
}
pub fn on_song_changed(app: &AppHandle) {
    native::on_song_changed(app);
}
pub fn on_playback_changed(app: &AppHandle, status: &Value) {
    native::on_playback_changed(app, status);
}

fn migrate_legacy_settings(
    app: &AppHandle,
    legacy: Value,
    font_size: Option<f32>,
    corrections: Value,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    // 迁移只发生一次；先读版本号，避免每次界面重建都为无改动的迁移写盘。
    if state
        .config
        .lock()
        .is_ok_and(|config| config[SETTINGS_VERSION_KEY].as_u64() == Some(1))
    {
        return Ok(());
    }
    state.try_mutate_config(|config| {
        model::migrate_config(config, legacy, font_size, corrections)
    })?;
    settings_changed(app);
    native::update_correction(app);
    Ok(())
}

fn migrate_legacy_snapshot(app: &AppHandle, legacy: &Value) -> Result<(), String> {
    let settings = legacy.get("settings").cloned().unwrap_or_else(|| json!({}));
    let font_size = legacy
        .get("fontSize")
        .and_then(Value::as_f64)
        .map(|size| size as f32);
    let corrections = legacy
        .get("corrections")
        .cloned()
        .unwrap_or_else(|| json!({}));
    migrate_legacy_settings(app, settings, font_size, corrections)
}
