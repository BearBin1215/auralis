//! 外挂音源解析（unblock）：拿不到播放地址的歌曲，去其它音乐平台找同名曲目并解析直链。
//!
//! 对应上游 `main/unblockMusic.ts`（Electron 里依赖 npm 包 `@unblockneteasemusic/server`）。
//! 这里用 Rust 直连各平台接口，对渲染层暴露同一个通道 `unblock-music`。
//!
//! 通道处理入口固定在 [`handle_invoke`]，由 `main.rs` 的兜底分支调用。

use serde_json::Value;
use tauri::AppHandle;

use crate::AppState;

/// 启动时初始化（HTTP 客户端、平台开关）。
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