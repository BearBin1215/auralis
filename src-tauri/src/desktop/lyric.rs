//! 原生桌面歌词的生命周期、设置与数据加载。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::{favorite, play_history, queue, sleep_timer};
#[path = "lyric_model.rs"]
mod model;
#[path = "lyric_native.rs"]
mod native;
use self::model::Settings;
use crate::{ipc_util, AppState, MAIN_LABEL};

const SETTINGS_KEY: &str = "lyricSettings";
const CORRECTION_KEY: &str = "lyricCorrectionMap";
const BOUNDS_KEY: &str = "lyricWindowBounds";

pub fn init(app: &AppHandle) {
    let _ = app.manage(native::NativeState::default());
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

pub fn open(app: &AppHandle) {
    native::set_visibility(app, Some(true));
}

pub fn close(app: &AppHandle) {
    native::set_visibility(app, Some(false));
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

pub fn toggle(app: &AppHandle) {
    native::set_visibility(app, None);
}

pub fn handle_send(app: &AppHandle, channel: &str, args: &Value) -> bool {
    match channel {
        "open-lyric" => open(app),
        "toggle-lyric" => toggle(app),
        "send-lyric" => {
            if let Some((document, song)) =
                ipc_util::at(args, 0).and_then(model::parse_host_payload)
            {
                native::set_document(app, document, song);
            }
        }
        "close-lyric" => close(app),
        "top-lyric" => {
            update_settings(app, |s| {
                s.is_top = ipc_util::bool_at(args, 0).unwrap_or(true)
            });
        }
        "lyric-lock-state" => set_locked(app, ipc_util::bool_at(args, 0).unwrap_or(false)),
        "control-back" => control_back(app, args),
        "sleep-timer:sync" => {
            sleep_timer::handle_sync(app, ipc_util::at(args, 0).unwrap_or(&Value::Null))
        }
        "favorite:sync" => favorite::handle_sync(ipc_util::at(args, 0).unwrap_or(&Value::Null)),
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
        "lyric:settings" => Some(json!(read_settings(app))),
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
        "queue:state" => Some(queue::snapshot(app)),
        "lyric-legacy-migrate" => {
            let value = ipc_util::at(args, 0).unwrap_or(&Value::Null);
            Some(match migrate_legacy_snapshot(app, value) {
                Ok(()) => json!({"ok": true}),
                Err(error) => json!({"ok": false, "error": error}),
            })
        }
        "favorite:take-changes" => Some(favorite::take_changes(app)),
        "background-history:take" => Some(play_history::take(app)),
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
fn control_back(app: &AppHandle, args: &Value) {
    match ipc_util::str_at(args, 0) {
        Some("playpause") | Some("togglePlay") => super::dispatch_action(app, "togglePlay"),
        Some("prev") => super::dispatch_action(app, "previoustrack"),
        Some("next") => super::dispatch_action(app, "nexttrack"),
        _ => {}
    }
}

pub fn cycle_mode(app: &AppHandle) {
    update_settings(app, |s| {
        s.display_mode = match s.display_mode.as_str() {
            "scroll" => "single",
            "single" => "double",
            _ => "scroll",
        }
        .into();
    });
}
pub fn adjust_font_size(app: &AppHandle, delta: f32) {
    update_settings(app, |s| s.font_size += delta);
}
pub fn cycle_theme(app: &AppHandle) {
    update_settings(app, |s| {
        s.theme = if s.theme == "light" { "dark" } else { "light" }.into();
    });
}
pub fn toggle_translation(app: &AppHandle) {
    update_settings(app, |s| s.show_translation = !s.show_translation);
}
pub fn toggle_lock(app: &AppHandle) {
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
    if state
        .config
        .lock()
        .is_ok_and(|config| config["lyricSettingsVersion"].as_u64() == Some(1))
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
