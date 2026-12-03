//! 下载、本地曲库与磁盘缓存（M6）。
//!
//! 通道处理入口固定在 [`handle_send`] / [`handle_invoke`]，由 `main.rs` 的
//! `ipc_send` / `ipc_invoke` 兜底分支调用；子模块按功能拆分，只在本目录内新增文件。

use serde_json::Value;
use tauri::AppHandle;

use crate::AppState;

/// 启动时初始化（下载目录、缓存目录、断点续传元数据等）。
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