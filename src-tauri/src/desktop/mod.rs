pub mod favorite;
pub mod lyric;
pub mod open_files;
pub mod play_history;
pub mod playback;
pub mod queue;
mod resolver;
pub mod shortcuts;
pub mod sleep_timer;
pub mod smtc;
pub mod tray;
pub mod window;

use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};

use crate::audio::AudioEngine;

/// 后台能力镜像通道。这些通道与歌词、媒体通道共用 `ipc_send` 工作队列，
/// 保证同一类全量镜像按到达顺序落盘。
pub fn handle_send(app: &AppHandle, channel: &str, args: &Value) -> bool {
    match channel {
        "sleep-timer:sync" => {
            sleep_timer::handle_sync(app, crate::ipc_util::at(args, 0).unwrap_or(&Value::Null))
        }
        "favorite:sync" => {
            favorite::handle_sync(crate::ipc_util::at(args, 0).unwrap_or(&Value::Null))
        }
        _ => return false,
    }
    true
}

/// 桌面切歌与播放控制直接操作原生队列/内核；收藏与音量沿用界面 store，后台由 Rust 处理。
pub fn dispatch_action(app: &AppHandle, action: &str) {
    // 收藏集合和音量滑块由现有 store 更新；切歌始终交给原生队列。
    if matches!(action, "toggleFavorite" | "volumeUp" | "volumeDown")
        && crate::webview_ext::renderer_available(app)
    {
        let _ = app.emit_to(
            crate::MAIN_LABEL,
            "ipc:global-shortcut",
            serde_json::json!(action),
        );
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
        // 界面不在时由 Rust 维护收藏镜像集合，凭据从原生会话读取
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

/// 界面不在时用内核直接播放/暂停。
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
}
