//! IPC 参数解析与事件发送的小工具，几个功能域共用。
//!
//! `ipc_send` / `ipc_invoke` 收到的 `args` 就是 Electron 那边的 `...args` 数组；
//! 渲染层 shim 把 `ipcRenderer.on(channel)` 转成 Tauri 事件 `ipc:<channel>`，
//! 所以 Rust 发事件时统一带 `ipc:` 前缀。

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

/// 取参数数组；不是数组时返回空切片。
pub fn list(args: &Value) -> &[Value] {
    args.as_array().map(Vec::as_slice).unwrap_or(&[])
}

pub fn at(args: &Value, index: usize) -> Option<&Value> {
    list(args).get(index)
}

pub fn str_at(args: &Value, index: usize) -> Option<&str> {
    at(args, index).and_then(Value::as_str)
}

pub fn bool_at(args: &Value, index: usize) -> Option<bool> {
    at(args, index).and_then(Value::as_bool)
}

#[allow(dead_code)]
pub fn f64_at(args: &Value, index: usize) -> Option<f64> {
    at(args, index).and_then(Value::as_f64)
}

#[allow(dead_code)]
pub fn u64_at(args: &Value, index: usize) -> Option<u64> {
    at(args, index).and_then(Value::as_u64)
}

/// 发给指定窗口（窗口不在就静默丢弃，后台策略下属于正常情况）。
pub fn emit_to<S: Serialize + Clone>(app: &AppHandle, label: &str, channel: &str, payload: S) {
    if let Err(err) = app.emit_to(label, &format!("ipc:{channel}"), payload) {
        eprintln!("[ipc] 发事件失败 {channel} -> {label}: {err}");
    }
}

/// 发给所有窗口。
pub fn emit_all<S: Serialize + Clone>(app: &AppHandle, channel: &str, payload: S) {
    if let Err(err) = app.emit(&format!("ipc:{channel}"), payload) {
        eprintln!("[ipc] 发事件失败 {channel}: {err}");
    }
}

/// 主窗口标签，省得每处都写 `crate::MAIN_LABEL`。
pub fn main_label() -> &'static str {
    crate::MAIN_LABEL
}
