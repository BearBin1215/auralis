//! 桌面歌词窗（M5）。
//!
//! 独立窗口，透明 + 置顶 + 不占任务栏，路由固定 `#/lyric`；主窗口被后台策略
//! 销毁后歌词窗仍可独立存活，因此歌词数据与播放进度都以 Rust 内核为准。
//!
//! 通道处理入口固定在 [`handle_send`] / [`handle_invoke`]，由 `main.rs` 的兜底分支调用。

use serde_json::Value;
use tauri::AppHandle;

use crate::AppState;

/// 歌词窗 label。
pub const LYRIC_LABEL: &str = "lyric";

/// 启动时初始化（恢复上次歌词窗位置、绑定窗口事件）。
pub fn init(_app: &AppHandle) {}

/// 处理 `ipcRenderer.send` 类通道；返回 `true` 表示已处理。
pub fn handle_send(_app: &AppHandle, _state: &AppState, _channel: &str, _args: &Value) -> bool {
    false
}

/// 处理 `ipcRenderer.invoke` 类通道；返回 `Some` 表示已处理。
pub fn handle_invoke(
    _app: &AppHandle,
    _state: &AppState,
    _channel: &str,
    _args: &Value,
) -> Option<Value> {
    None
}