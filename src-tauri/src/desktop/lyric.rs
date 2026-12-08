//! 原生桌面歌词的生命周期、设置与数据加载。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::{favorite, play_history, queue, sleep_timer};
#[path = "lyric_model.rs"]
mod model;
#[path = "lyric_native.rs"]
mod native;
pub use self::model::{Document, Line, Settings};
use crate::{audio::AudioEngine, ipc_util, AppState, MAIN_LABEL};

const SETTINGS_KEY: &str = "lyricSettings";
const CORRECTION_KEY: &str = "lyricCorrectionMap";
const BOUNDS_KEY: &str = "lyricWindowBounds";
const SAVE_THROTTLE: Duration = Duration::from_millis(700);
static LAST_SAVE: OnceLock<Mutex<Instant>> = OnceLock::new();
static LOCKED: AtomicBool = AtomicBool::new(false);

fn last_save() -> &'static Mutex<Instant> {
    LAST_SAVE.get_or_init(|| Mutex::new(Instant::now() - Duration::from_secs(1)))
}

pub fn init(app: &AppHandle) {
    let config = app.state::<AppState>().config_copy();
    let settings = Settings::from_config(&config);
    LOCKED.store(settings.is_lock, Ordering::SeqCst);
    let _ = app.manage(native::NativeState::default());
}
pub fn is_open(app: &AppHandle) -> bool {
    native::is_open(app)
}
pub fn is_locked() -> bool {
    LOCKED.load(Ordering::SeqCst)
}
pub fn unlock(app: &AppHandle) {
    set_locked(app, false);
}

pub fn open(app: &AppHandle) {
    if let Err(error) = native::open(app) {
        eprintln!("[lyric] 原生歌词窗口创建失败: {error}");
    }
    if is_open(app) {
        emit_main(app, "lyric-window-ready", Value::Null);
    }
    super::tray::refresh(app);
}

pub fn close(app: &AppHandle) {
    if !is_open(app) {
        super::tray::refresh(app);
        return;
    }
    native::close(app);
}

pub(crate) fn native_closed(app: &AppHandle) {
    emit_main(app, "lyric-window-closed", Value::Null);
    super::tray::refresh(app);
}

pub fn toggle(app: &AppHandle) {
    if is_open(app) {
        close(app)
    } else {
        open(app)
    }
}

pub fn handle_send(app: &AppHandle, _state: &AppState, channel: &str, args: &Value) -> bool {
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
            let mut settings = settings_snapshot(&app.state::<AppState>());
            settings["isTop"] = json!(ipc_util::bool_at(args, 0).unwrap_or(true));
            apply_settings(app, settings);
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
        "lyric:settings" => Some(settings_snapshot(state)),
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
                    native::update_correction(app, key, correction);
                    json!({"ok":true})
                }
                Err(error) => json!({"ok":false,"error":error}),
            })
        }
        "queue:state" => Some(queue::snapshot(app)),
        "lyric:state" => Some(json!({
            "song": state.now_playing.lock().ok().and_then(|slot| slot.clone()),
            "playing": state.playing.lock().map(|playing| *playing).unwrap_or(false),
            "rendererAvailable": crate::webview_ext::renderer_available(app)
        })),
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

fn settings_snapshot(state: &AppState) -> Value {
    serde_json::to_value(Settings::from_config(&state.config_copy())).unwrap_or_else(|_| json!({}))
}
fn apply_settings(app: &AppHandle, value: Value) {
    let Ok(mut settings) = serde_json::from_value::<Settings>(value) else {
        return;
    };
    settings.validate();
    let value = serde_json::to_value(&settings).unwrap_or_else(|_| json!({}));
    if let Err(error) = app
        .state::<AppState>()
        .try_mutate_config(|config| config[SETTINGS_KEY] = value)
    {
        eprintln!("[lyric] 歌词设置保存失败: {error}");
        return;
    }
    LOCKED.store(settings.is_lock, Ordering::SeqCst);
    native::update_settings(app, settings);
    super::tray::refresh(app);
}
fn set_locked(app: &AppHandle, locked: bool) {
    let mut settings = settings_snapshot(&app.state::<AppState>());
    settings["isLock"] = json!(locked);
    apply_settings(app, settings);
}
fn control_back(app: &AppHandle, args: &Value) {
    match ipc_util::str_at(args, 0) {
        Some("playpause") | Some("togglePlay") => super::dispatch_action(app, "togglePlay"),
        Some("prev") => super::dispatch_action(app, "previoustrack"),
        Some("next") => super::dispatch_action(app, "nexttrack"),
        _ => {}
    }
}

pub fn toggle_pause(app: &AppHandle) {
    control_back(app, &json!(["playpause"]));
}
pub fn cycle_mode(app: &AppHandle) {
    let mut s = settings_snapshot(&app.state::<AppState>());
    s["displayMode"] = match s["displayMode"].as_str().unwrap_or("scroll") {
        "scroll" => json!("single"),
        "single" => json!("double"),
        _ => json!("scroll"),
    };
    apply_settings(app, s);
}
pub fn adjust_font_size(app: &AppHandle, delta: f32) {
    let mut s = settings_snapshot(&app.state::<AppState>());
    s["fontSize"] =
        json!((s["fontSize"].as_f64().unwrap_or(24.0) as f32 + delta).clamp(12.0, 48.0));
    apply_settings(app, s);
}
pub fn cycle_theme(app: &AppHandle) {
    let mut s = settings_snapshot(&app.state::<AppState>());
    s["theme"] = if s["theme"].as_str() == Some("light") {
        json!("dark")
    } else {
        json!("light")
    };
    apply_settings(app, s);
}
pub fn toggle_translation(app: &AppHandle) {
    let mut s = settings_snapshot(&app.state::<AppState>());
    s["showTranslation"] = json!(!s["showTranslation"].as_bool().unwrap_or(true));
    apply_settings(app, s);
}
pub fn toggle_lock(app: &AppHandle) {
    set_locked(app, !is_locked());
}
pub fn choose_color(app: &AppHandle) {
    if let Some(color) = native::choose_color(app) {
        let mut s = settings_snapshot(&app.state::<AppState>());
        s["highlightColor"] = json!(color);
        apply_settings(app, s);
    }
}
pub fn on_song_changed(app: &AppHandle, song: &Value) {
    native::on_song_changed(app, song.clone());
}
pub fn on_playback_changed(app: &AppHandle, status: &Value) {
    native::on_playback_changed(app, status.clone());
}
pub fn on_audio_progress(app: &AppHandle, status: &Value) {
    if is_open(app) {
        native::on_playback_changed(app, status.clone());
    }
}

fn migrate_legacy_settings(
    app: &AppHandle,
    legacy: Value,
    font_size: Option<f32>,
    corrections: Value,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state
        .config_copy()
        .get("lyricSettingsVersion")
        .and_then(Value::as_u64)
        == Some(1)
    {
        return Ok(());
    }
    state.try_mutate_config(|config| {
        model::migrate_config(config, legacy, font_size, corrections)
    })?;
    if let Ok(settings) = serde_json::from_value::<Settings>(settings_snapshot(&state)) {
        LOCKED.store(settings.is_lock, Ordering::SeqCst);
        native::update_settings(app, settings);
    }
    Ok(())
}

fn migrate_legacy_snapshot(app: &AppHandle, legacy: &Value) -> Result<(), String> {
    if app
        .state::<AppState>()
        .config_copy()
        .get("lyricSettingsVersion")
        .and_then(Value::as_u64)
        == Some(1)
    {
        return Ok(());
    }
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

pub fn save_native_bounds(app: &AppHandle, force: bool) {
    if !force {
        let Ok(mut last) = last_save().lock() else {
            return;
        };
        if last.elapsed() < SAVE_THROTTLE {
            return;
        }
        *last = Instant::now();
    }
    if let Some(bounds) = native::capture_bounds(app) {
        crate::save_native_config(app, BOUNDS_KEY, bounds);
    }
}

fn emit_main(app: &AppHandle, channel: &str, payload: Value) {
    if app.get_webview_window(MAIN_LABEL).is_some() {
        ipc_util::emit_to(app, MAIN_LABEL, channel, payload);
    }
}

pub(crate) fn audio_engine(app: &AppHandle) -> Option<Arc<AudioEngine>> {
    app.try_state::<Arc<AudioEngine>>()
        .map(|engine| engine.inner().clone())
}
