//! 全局快捷键：把上游的 Electron 加速器字符串翻译成 Win32 热键。
//!
//! 注册/注销必须发生在同一条线程上（`RegisterHotKey(NULL, …)` 把热键挂在线程消息队列），
//! 所以这里起一条自带消息泵的线程，主线程通过 mpsc 下发「重设列表」并拿回结果。

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter, Manager};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, WM_HOTKEY,
};

use super::{lyric, window};
use crate::AppState;

/// 与上游 `src/shared/shortcuts.ts` 保持一致的动作顺序。
const ACTIONS: [&str; 8] = [
    "togglePlay",
    "prevPlay",
    "nextPlay",
    "volumeUp",
    "volumeDown",
    "toggleFavorite",
    "toggleWindow",
    "toggleDesktopLyric",
];

const SHARED_RESERVED: [&str; 2] = ["CommandOrControl+Shift+I", "F5"];
const WIN_RESERVED: [&str; 1] = ["Alt+F4"];

fn default_key(action: &str) -> &'static str {
    match action {
        "togglePlay" => "CommandOrControl+Alt+P",
        "prevPlay" => "CommandOrControl+Alt+Left",
        "nextPlay" => "CommandOrControl+Alt+Right",
        "volumeUp" => "CommandOrControl+Alt+Up",
        "volumeDown" => "CommandOrControl+Alt+Down",
        "toggleFavorite" => "CommandOrControl+Alt+L",
        "toggleWindow" => "CommandOrControl+Alt+Shift+M",
        "toggleDesktopLyric" => "CommandOrControl+Alt+D",
        _ => "",
    }
}

fn default_scope(action: &str) -> &'static str {
    match action {
        "volumeUp" | "volumeDown" | "toggleFavorite" => "app",
        _ => "global",
    }
}

enum Cmd {
    Apply {
        entries: Vec<Entry>,
        reply: Sender<Vec<Option<String>>>,
    },
    Clear,
}

#[derive(Clone)]
struct Entry {
    action: String,
    mods: u32,
    vk: u32,
}

static CHANNEL: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();

/// 启动热键线程，并按配置注册一次。
pub fn init(app: &AppHandle) {
    let (tx, rx) = mpsc::channel::<Cmd>();
    let _ = CHANNEL.set(Mutex::new(tx));
    let app_handle = app.clone();
    thread::Builder::new()
        .name("auralis-hotkeys".into())
        .spawn(move || run(app_handle, rx))
        .expect("热键线程启动失败");
    thread::sleep(Duration::from_millis(60));
    let failures = apply_config(app);
    let total = normalize_config(&stored_shortcuts(app))
        .iter()
        .filter(|(_, config)| {
            config
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true)
                && config.get("scope").and_then(Value::as_str) == Some("global")
        })
        .count();
    println!(
        "[shortcuts] 全局快捷键 期望 {total} 条，失败 {} 条 {failures:?}",
        failures.len()
    );
}

fn run(app: AppHandle, rx: mpsc::Receiver<Cmd>) {
    let mut current: HashMap<i32, String> = HashMap::new();
    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::Apply { entries, reply } => {
                    for id in current.keys() {
                        unsafe {
                            let _ = UnregisterHotKey(None, *id);
                        }
                    }
                    current.clear();

                    let mut failed = vec![None; entries.len()];
                    for (index, entry) in entries.iter().enumerate() {
                        let id = index as i32 + 1;
                        let mods = HOT_KEY_MODIFIERS(entry.mods | MOD_NOREPEAT.0);
                        let result = unsafe { RegisterHotKey(None, id, mods, entry.vk) };
                        match result {
                            Ok(()) => {
                                current.insert(id, entry.action.clone());
                            }
                            Err(_) => failed[index] = Some("occupied".to_string()),
                        }
                    }
                    let _ = reply.send(failed);
                }
                Cmd::Clear => {
                    for id in current.keys() {
                        unsafe {
                            let _ = UnregisterHotKey(None, *id);
                        }
                    }
                    current.clear();
                }
            }
        }

        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY {
                    let id = msg.wParam.0 as i32;
                    if let Some(action) = current.get(&id).cloned() {
                        dispatch(&app, &action);
                    }
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn dispatch(app: &AppHandle, action: &str) {
    match action {
        "toggleWindow" => window::toggle_main_window(app),
        "toggleDesktopLyric" => lyric::toggle(app),
        _ => super::dispatch_action(app, action),
    }
}

fn send_apply(entries: Vec<Entry>) -> Vec<Option<String>> {
    let Some(channel) = CHANNEL.get() else {
        return Vec::new();
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    let Ok(guard) = channel.lock() else {
        return Vec::new();
    };
    if guard
        .send(Cmd::Apply {
            entries,
            reply: reply_tx,
        })
        .is_err()
    {
        return Vec::new();
    }
    drop(guard);
    reply_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default()
}

/// 把当前配置里的全局快捷键注册一遍，返回失败列表。
pub fn apply_config(app: &AppHandle) -> Vec<Value> {
    reapply(app)
}

/// 真正下发注册并返回失败项。
fn reapply(app: &AppHandle) -> Vec<Value> {
    let normalized = normalize_config(&stored_shortcuts(app));
    let mut entries = Vec::new();
    let mut meta: Vec<(String, String)> = Vec::new();
    for action in ACTIONS {
        let Some(config) = normalized.get(action) else {
            continue;
        };
        let enabled = config
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let scope = config
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("global");
        if !enabled || scope != "global" {
            continue;
        }
        let key = config.get("key").and_then(Value::as_str).unwrap_or("");
        if let Some((mods, vk)) = parse_accelerator(key) {
            entries.push(Entry {
                action: action.to_string(),
                mods,
                vk,
            });
            meta.push((action.to_string(), key.to_string()));
        }
    }

    let failed = send_apply(entries);
    failed
        .iter()
        .enumerate()
        .filter_map(|(index, reason)| {
            let reason = reason.as_ref()?;
            let (action, key) = meta.get(index)?;
            Some(json!({
                "action": action,
                "key": key,
                "reason": reason,
            }))
        })
        .collect()
}

/// 关闭全部全局快捷键（设置页打开时调用，避免和录制按键冲突）。
pub fn disable() {
    if let Some(channel) = CHANNEL.get() {
        if let Ok(guard) = channel.lock() {
            let _ = guard.send(Cmd::Clear);
        }
    }
}

/// 重新按配置启用。
pub fn enable(app: &AppHandle) {
    let _ = reapply(app);
}

/// 读取配置里的 shortcuts 并补全默认值（与上游 normalizeShortcutsConfig 等价）。
fn stored_shortcuts(app: &AppHandle) -> Value {
    let state = app.state::<AppState>();
    let config = state.config_copy();
    let raw = config.get("shortcuts").cloned().unwrap_or(Value::Null);
    let normalized = normalize_config(&raw);
    let normalized_value = Value::Object(normalized.clone());
    if normalized_value != raw {
        state.mutate_config(|cfg| {
            cfg["shortcuts"] = normalized_value;
        });
    }
    Value::Object(normalized)
}

fn normalize_config(raw: &Value) -> Map<String, Value> {
    let mut result = Map::new();
    let incoming = raw.as_object();
    for action in ACTIONS {
        let value = incoming.and_then(|map| map.get(action));
        let (key, enabled, scope) = match value {
            Some(Value::String(key)) => (key.clone(), true, default_scope(action).to_string()),
            Some(Value::Object(object)) => (
                object
                    .get("key")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| default_key(action).to_string()),
                object
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                object
                    .get("scope")
                    .and_then(Value::as_str)
                    .filter(|s| *s == "global" || *s == "app")
                    .unwrap_or_else(|| default_scope(action))
                    .to_string(),
            ),
            _ => (
                default_key(action).to_string(),
                true,
                default_scope(action).to_string(),
            ),
        };
        result.insert(
            action.to_string(),
            json!({ "key": key, "enabled": enabled, "scope": scope }),
        );
    }
    result
}

/// 校验一份快捷键配置，形状与上游 `ShortcutValidationResult` 一致。
pub fn validate(raw: &Value) -> Value {
    let normalized = normalize_config(raw);
    let mut issues: Vec<Value> = Vec::new();

    for action in ACTIONS {
        let config = normalized.get(action).cloned().unwrap_or(Value::Null);
        let key = config.get("key").and_then(Value::as_str).unwrap_or("");
        let scope = config
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("global");
        if parse_accelerator(key).is_none() {
            issues.push(json!({
                "action": action,
                "key": key,
                "scope": scope,
                "reason": "invalid",
            }));
        }
    }

    // 冲突：同一 scope 下同一个键绑了多个动作。
    let mut buckets: HashMap<String, Vec<&'static str>> = HashMap::new();
    for action in ACTIONS {
        let config = normalized.get(action).cloned().unwrap_or(Value::Null);
        if !config
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            continue;
        }
        let key = config.get("key").and_then(Value::as_str).unwrap_or("");
        let scope = config
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("global");
        if key.is_empty() {
            continue;
        }
        buckets
            .entry(format!("{scope}::{key}"))
            .or_default()
            .push(action);
    }
    for (bucket, actions) in buckets {
        if actions.len() < 2 {
            continue;
        }
        let (scope, key) = bucket.split_once("::").unwrap_or(("global", ""));
        for (index, action) in actions.iter().enumerate() {
            let conflict_with = actions[(index + 1) % actions.len()];
            issues.push(json!({
                "action": action,
                "key": key,
                "scope": scope,
                "reason": "conflict",
                "conflictWith": conflict_with,
            }));
        }
    }

    // 系统保留键。
    for action in ACTIONS {
        let config = normalized.get(action).cloned().unwrap_or(Value::Null);
        let enabled = config
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let scope = config
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("global");
        if !enabled || scope != "global" {
            continue;
        }
        let key = config.get("key").and_then(Value::as_str).unwrap_or("");
        let reserved = SHARED_RESERVED
            .iter()
            .chain(WIN_RESERVED.iter())
            .any(|item| item.eq_ignore_ascii_case(key));
        if reserved {
            issues.push(json!({
                "action": action,
                "key": key,
                "scope": scope,
                "reason": "reserved",
            }));
        }
    }

    json!({
        "shortcuts": Value::Object(normalized),
        "hasBlockingIssue": !issues.is_empty(),
        "issues": issues,
    })
}

/// 保存快捷键配置：校验 → 落盘 → 重新注册，返回结构与上游一致。
pub fn save(app: &AppHandle, raw: Value) -> Value {
    let validation = validate(&raw);
    let blocking = validation
        .get("hasBlockingIssue")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if blocking {
        return json!({
            "ok": false,
            "validation": validation,
            "registration": { "success": false, "failed": [] },
        });
    }

    let shortcuts = validation
        .get("shortcuts")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let state = app.state::<AppState>();
    state.mutate_config(|config| {
        config["shortcuts"] = shortcuts.clone();
    });

    let failed = reapply(app);
    let registration = json!({
        "success": failed.is_empty(),
        "failed": failed,
    });

    let _ = app.emit("ipc:update-app-shortcuts", shortcuts.clone());
    let _ = app.emit(
        "ipc:shortcuts-updated",
        json!([shortcuts, registration.clone()]),
    );

    json!({
        "ok": true,
        "validation": validation,
        "registration": registration,
    })
}

/// Electron 加速器 → (Win32 修饰键, 虚拟键码)。
pub fn parse_accelerator(raw: &str) -> Option<(u32, u32)> {
    if raw.trim().is_empty() {
        return None;
    }
    let mut mods = 0u32;
    let mut main_key: Option<u32> = None;

    for segment in raw.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match segment.to_ascii_lowercase().as_str() {
            "commandorcontrol" | "cmdorctrl" | "cmd" | "command" | "control" | "ctrl" | "meta"
            | "super" | "win" | "windows" => mods |= MOD_CONTROL.0,
            "alt" | "option" => mods |= MOD_ALT.0,
            "shift" => mods |= MOD_SHIFT.0,
            _ => {
                if main_key.is_some() {
                    return None;
                }
                main_key = Some(key_code(segment)?);
            }
        }
    }

    main_key.map(|vk| (mods, vk))
}

fn key_code(token: &str) -> Option<u32> {
    if token.len() == 1 {
        let ch = token.chars().next()?.to_ascii_uppercase();
        if ch.is_ascii_alphanumeric() {
            return Some(ch as u32);
        }
    }

    if let Some(rest) = token.strip_prefix('F').or_else(|| token.strip_prefix('f')) {
        if let Ok(index) = rest.parse::<u32>() {
            if (1..=24).contains(&index) {
                return Some(0x70 + index - 1);
            }
        }
    }

    let code = match token.to_ascii_lowercase().as_str() {
        "left" | "arrowleft" => 0x25,
        "up" | "arrowup" => 0x26,
        "right" | "arrowright" => 0x27,
        "down" | "arrowdown" => 0x28,
        "esc" | "escape" => 0x1B,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "space" | "spacebar" | "" => 0x20,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "plus" | "equal" | "=" | "+" => 0xBB,
        "minus" | "-" => 0xBD,
        "mediaplaypause" | "mediaplay" => 0xB3,
        "medianexttrack" => 0xB0,
        "mediaprevioustrack" => 0xB1,
        "mediastop" => 0xB2,
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::{normalize_config, parse_accelerator, validate};
    use serde_json::json;

    #[test]
    fn adds_desktop_lyric_shortcut_to_legacy_config_without_changing_custom_bindings() {
        let custom = json!({
            "key": "Alt+F8",
            "enabled": false,
            "scope": "app",
        });
        let normalized = normalize_config(&json!({"togglePlay": custom}));
        assert_eq!(normalized["togglePlay"], custom);
        assert_eq!(
            normalized["toggleDesktopLyric"],
            json!({
                "key": "CommandOrControl+Alt+D",
                "enabled": true,
                "scope": "global",
            })
        );
    }

    #[test]
    fn detects_conflicts_with_desktop_lyric_shortcut() {
        let validation = validate(&json!({
            "toggleWindow": "CommandOrControl+Alt+D",
        }));
        assert_eq!(validation["hasBlockingIssue"], true);
        let issues = validation["issues"].as_array().unwrap();
        assert!(issues.iter().any(|issue| {
            issue["action"] == "toggleDesktopLyric"
                && issue["reason"] == "conflict"
                && issue["conflictWith"] == "toggleWindow"
        }));
    }

    #[test]
    fn parses_upstream_defaults() {
        // CommandOrControl+Alt → MOD_CONTROL(2) | MOD_ALT(1)
        assert_eq!(parse_accelerator("CommandOrControl+Alt+P"), Some((3, 0x50)));
        assert_eq!(
            parse_accelerator("CommandOrControl+Alt+Left"),
            Some((3, 0x25))
        );
        assert_eq!(
            parse_accelerator("CommandOrControl+Alt+Shift+M"),
            Some((7, 0x4D))
        );
        assert_eq!(parse_accelerator("Alt+F4"), Some((1, 0x73)));
        assert_eq!(parse_accelerator("F12"), Some((0, 0x7B)));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse_accelerator(""), None);
        assert_eq!(parse_accelerator("Control+Alt"), None);
        assert_eq!(parse_accelerator("Ctrl+Alt+A+B"), None);
        assert_eq!(parse_accelerator("Hyper+Q"), None);
    }
}
