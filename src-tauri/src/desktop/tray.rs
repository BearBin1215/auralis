//! 系统托盘：菜单、提示文字、点击切换窗口。
//!
//! 菜单里的播放/收藏动作沿用上游做法——先发 `global-shortcut` 事件给渲染层；
//! 界面被后台策略销毁后由 `dispatch_action` 接管（播放/暂停操作内核，
//! 上一首/下一首用 `queue` 镜像的队列推进）。
//! 「显示主窗口」「桌面歌词」「退出」由 Rust 直接处理，歌词项是勾选菜单，状态跟着
//! 歌词窗是否真的存在走。

use serde_json::{json, Value};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

use super::{lyric, window};
use crate::AppState;

const TRAY_ID: &str = "auralis-tray";

const LANGUAGES: [(&str, &str); 5] = [
    ("zh-CN", "简体中文"),
    ("zh-Hant", "繁體中文"),
    ("en-US", "English"),
    ("ja-JP", "日本語"),
    ("ko-KR", "한국어"),
];

struct Labels {
    show: &'static str,
    quit: &'static str,
    play: &'static str,
    pause: &'static str,
    prev: &'static str,
    next: &'static str,
    favorite: &'static str,
    language: &'static str,
    lyric: &'static str,
    unlock_lyric: &'static str,
}

fn labels(language: &str) -> Labels {
    if language.starts_with("zh") {
        Labels {
            show: "显示主窗口",
            quit: "退出",
            play: "播放",
            pause: "暂停",
            prev: "上一首",
            next: "下一首",
            favorite: "收藏",
            language: "语言",
            lyric: "桌面歌词",
            unlock_lyric: "解锁桌面歌词（拖动调整位置）",
        }
    } else {
        Labels {
            show: "Show window",
            quit: "Quit",
            play: "Play",
            pause: "Pause",
            prev: "Previous",
            next: "Next",
            favorite: "Favorite",
            language: "Language",
            lyric: "Desktop lyrics",
            unlock_lyric: "Unlock desktop lyrics to move",
        }
    }
}

/// 启动时创建托盘。
pub fn init(app: &AppHandle) -> tauri::Result<()> {
    let menu = build_menu(app)?;
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(tooltip(app))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| handle_menu(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                window::toggle_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    println!("[tray] 托盘已创建");
    Ok(())
}

/// 播放状态 / 当前歌曲 / 语言变化后刷新菜单与提示文字。
pub fn refresh(app: &AppHandle) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if let Ok(menu) = build_menu(app) {
        let _ = tray.set_menu(Some(menu));
    }
    let _ = tray.set_tooltip(Some(tooltip(app)));
}

fn build_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let language = current_language(app);
    let labels = labels(&language);

    let playing = app
        .state::<AppState>()
        .playing
        .lock()
        .map(|p| *p)
        .unwrap_or(false);

    let menu = Menu::new(app)?;

    if let Some(title) = now_playing_title(app) {
        let item = MenuItem::with_id(app, "now-playing", title, false, None::<&str>)?;
        menu.append(&item)?;
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }

    menu.append(&MenuItem::with_id(
        app,
        "show",
        labels.show,
        true,
        None::<&str>,
    )?)?;
    // 桌面歌词开关：勾选状态跟着「歌词窗是否真的存在」走，关闭后由 lyric::close 触发重建菜单。
    let lyric_item = CheckMenuItem::with_id(
        app,
        "toggle-lyric",
        labels.lyric,
        true,
        lyric::is_open(app),
        None::<&str>,
    )?;
    menu.append(&lyric_item)?;
    menu.append(&MenuItem::with_id(
        app,
        "unlock-lyric",
        labels.unlock_lyric,
        lyric::is_open(app) && lyric::is_locked(),
        None::<&str>,
    )?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(
        app,
        "prev",
        labels.prev,
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        "toggle-play",
        if playing { labels.pause } else { labels.play },
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        "next",
        labels.next,
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        "favorite",
        labels.favorite,
        true,
        None::<&str>,
    )?)?;

    menu.append(&PredefinedMenuItem::separator(app)?)?;
    let language_menu = Submenu::new(app, labels.language, true)?;
    for (code, label) in LANGUAGES {
        let text = if code == language {
            format!("✓ {label}")
        } else {
            label.to_string()
        };
        language_menu.append(&MenuItem::with_id(
            app,
            format!("language:{code}"),
            text,
            true,
            None::<&str>,
        )?)?;
    }
    menu.append(&language_menu)?;

    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(
        app,
        "quit",
        labels.quit,
        true,
        None::<&str>,
    )?)?;

    Ok(menu)
}

fn handle_menu(app: &AppHandle, id: &str) {
    match id {
        "show" => window::show_main_window(app),
        "toggle-lyric" => lyric::toggle(app),
        "unlock-lyric" => lyric::unlock(app),
        "prev" => emit_shortcut(app, "prevPlay"),
        "next" => emit_shortcut(app, "nextPlay"),
        "toggle-play" => emit_shortcut(app, "togglePlay"),
        "favorite" => emit_shortcut(app, "toggleFavorite"),
        "quit" => {
            let state = app.state::<AppState>();
            state
                .quitting
                .store(true, std::sync::atomic::Ordering::SeqCst);
            app.exit(0);
        }
        other if other.starts_with("language:") => {
            let code = other.trim_start_matches("language:").to_string();
            let state = app.state::<AppState>();
            state.mutate_config(|config| {
                config["set"]["language"] = json!(code);
            });
            let _ = app.emit("ipc:language-changed", json!(code));
            refresh(app);
        }
        _ => {}
    }
}

fn emit_shortcut(app: &AppHandle, action: &str) {
    super::dispatch_action(app, action);
}

fn current_language(app: &AppHandle) -> String {
    let state = app.state::<AppState>();
    let config = state.config_copy();
    config
        .pointer("/set/language")
        .and_then(Value::as_str)
        .unwrap_or("zh-CN")
        .to_string()
}

/// 当前歌曲的「歌名 - 歌手」，没有播放时返回 None。
fn now_playing_title(app: &AppHandle) -> Option<String> {
    let state = app.state::<AppState>();
    let song = state.now_playing.lock().ok()?.clone()?;
    let name = song
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name.is_empty() {
        return None;
    }
    let artists: Vec<String> = song
        .get("ar")
        .and_then(Value::as_array)
        .or_else(|| song.pointer("/song/artists").and_then(Value::as_array))
        .map(|list| {
            list.iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    if artists.is_empty() {
        Some(name.to_string())
    } else {
        Some(format!("{name} - {}", artists.join(" / ")))
    }
}

fn tooltip(app: &AppHandle) -> String {
    match now_playing_title(app) {
        Some(title) => {
            let title: String = title.chars().take(48).collect();
            format!("Auralis · {title}")
        }
        None => "Auralis".to_string(),
    }
}
