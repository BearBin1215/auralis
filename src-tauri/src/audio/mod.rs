//! 原生播放内核。
//!
//! 结构：
//! - `http_stream`：HTTP Range 流式读取（给解码器当 Read + Seek 数据源）
//! - `eq`：10 段均衡器（biquad 级联，播放中可调）
//! - `engine`：rodio 输出、播放状态机、Tauri 命令与事件

pub mod engine;
pub mod eq;
pub mod http_stream;
pub mod selftest;

pub use engine::AudioEngine;
