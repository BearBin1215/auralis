pub mod device_watch;
pub mod favorite;
pub mod lyric;
pub mod play_history;
pub mod queue;
pub mod shortcuts;
pub mod sleep_timer;
pub mod smtc;
pub mod tray;
pub mod window;

use std::sync::Arc;

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use crate::audio::AudioEngine;
use crate::AppState;

/// 把桌面动作（托盘菜单 / 系统媒体键 / 全局快捷键 / 歌词窗控制按钮）分发给渲染层。
///
/// 渲染层不可用时没有接收者：`destroy` 策略下 WebView 已销毁，`suspend` 策略下
/// 窗口还在但 JS 被冻结（emit 过去没人接，托盘就会「点了没反应」）。两种情况都走
/// 内核直控：播放/暂停直接操作内核，上一首/下一首用 [`queue`] 里镜像的播放队列推进
/// 并自己解析播放地址，音量直接改内核，其余动作丢弃。
pub fn dispatch_action(app: &AppHandle, action: &str) {
    // 注意不能只判窗口是否存在：suspend 模式保留窗口但挂起渲染，必须一起看挂起标志。
    if crate::webview_ext::renderer_available(app) {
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
        "volumeUp" => step_kernel_volume(app, VOLUME_STEP),
        "volumeDown" => step_kernel_volume(app, -VOLUME_STEP),
        // 收藏依赖渲染层登录态与「是否已收藏」判断；界面不在时由 Rust 维护镜像集合
        // （渲染层通过 favorite:sync 同步），并直接调本地 API /like。
        "toggleFavorite" => favorite::toggle(app),
        other => println!("[desktop] 界面不在，忽略动作 {other}"),
    }
}

/// 与渲染层快捷键一致的音量步长。
const VOLUME_STEP: f32 = 0.1;

/// 界面不在时直接调内核音量；窗口重建后渲染层会以内核快照为准恢复滑块。
fn step_kernel_volume(app: &AppHandle, step: f32) {
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    let next = (engine.volume().unwrap_or(1.0) + step).clamp(0.0, 1.0);
    engine.set_volume(next);
    println!(
        "[desktop] 界面不在，内核音量调整为 {}%",
        (next * 100.0).round() as i32
    );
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
