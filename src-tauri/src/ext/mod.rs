//! 扩展能力：扩展音源（unblock / lx music / 自定义 API 插件）、登录窗口、自动更新、
//! 远程控制与通知（M7）。
//!
//! 通道处理入口固定在 [`handle_send`] / [`handle_invoke`]，由 `main.rs` 的兜底分支调用。

use serde_json::Value;
use tauri::AppHandle;

use crate::AppState;

/// 启动时初始化（更新检查状态、扩展脚本目录、HTTP 代理客户端等）。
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