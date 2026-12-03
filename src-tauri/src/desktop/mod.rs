pub mod lyric;
pub mod queue;
pub mod shortcuts;
pub mod smtc;
pub mod tray;
pub mod window;

use std::sync::Arc;

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use crate::audio::AudioEngine;
use crate::{AppState, MAIN_LABEL};

/// 把桌面动作（托盘菜单 / 系统媒体键 / 歌词窗控制按钮）分发给渲染层。
///
/// 界面被后台策略销毁后没有接收者：播放/暂停直接操作内核，上一首/下一首用
/// [`queue`] 里镜像的播放队列推进并自己解析播放地址，其余动作丢弃。
pub fn dispatch_action(app: &AppHandle, action: &str) {
    let has_window = app.get_webview_window(MAIN_LABEL).is_some();
    if has_window {
        if let Err(err) = app.emit("ipc:global-shortcut", json!(action)) {
            eprintln!("[desktop] 发送快捷键动作失败: {err}");
        }
        return;
    }

    match action {
        "togglePlay" => toggle_kernel_playback(app),
        "toggleWindow" => window::toggle_main_window(app),
        // 托盘与 SMTC 用 nextPlay/prevPlay，歌词窗控制按钮用 nexttrack/previoustrack，两者等价。
        "nextPlay" | "nexttrack" => queue::play_relative(app, 1),
        "prevPlay" | "previoustrack" => queue::play_relative(app, -1),
        // 收藏依赖渲染层登录态与「是否已收藏」判断，界面不在时做不了，跳过并留一行日志。
        "toggleFavorite" => println!("[desktop] 界面不在，收藏动作需要渲染层状态，跳过"),
        other => println!("[desktop] 界面不在，忽略动作 {other}"),
    }
}

/// 界面不在时用内核直接播放/暂停，并同步托盘状态。
fn toggle_kernel_playback(app: &AppHandle) {
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    let status = engine.status();
    let playing = status
        .get("playing")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if playing {
        if let Err(err) = engine.pause() {
            eprintln!("[desktop] 暂停失败: {err}");
        }
    } else if let Err(err) = engine.resume() {
        eprintln!("[desktop] 恢复播放失败: {err}");
    }
    let state = app.state::<AppState>();
    if let Ok(mut slot) = state.playing.lock() {
        *slot = !playing;
    }
    tray::refresh(app);
}
