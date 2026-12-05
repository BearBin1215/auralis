//! 后台输出设备变化监测。
//!
//! 渲染层用 `navigator.mediaDevices.devicechange` 处理「选的设备没了就回退默认」，
//! 界面被销毁/挂起后这层监听不在；内核只在**打开输出流**的那一刻做一次回退，
//! 播放中途拔掉耳机/蓝牙断开可能一直在往不存在的端点写数据（表现为没声音）。
//!
//! 这里在界面不可用时定期检查：使用系统默认设备时只读默认设备名（代价小，每 15 秒）；
//! 用户指定了设备时才枚举端点（每 30 秒，枚举会激活端点，尽量少做）。命中变化才由内核
//! 在**新的输出流**上重建解码链（失败时旧流保留），避免误判导致的无谓重启。

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tauri::AppHandle;

use crate::audio::AudioEngine;

/// 检查间隔：只在后台、且确实在播放时才检查。
const CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// 指定设备每几次检查才枚举一次（15s × 2 = 30s）。
const SPECIFIC_CHECK_TICKS: u32 = 2;
/// 重建失败后的冷却：避免反复尝试同一个打不开的设备。
const RETRY_COOLDOWN: Duration = Duration::from_secs(30);

pub fn init(app: &AppHandle, engine: Arc<AudioEngine>) {
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("amp-device-watch".into())
        .spawn(move || {
            let mut last_attempt = Instant::now() - RETRY_COOLDOWN;
            let mut ticks: u32 = 0;
            loop {
                std::thread::sleep(CHECK_INTERVAL);
                // 界面在时交给渲染层的 devicechange，别两边抢着重建输出流。
                if crate::webview_ext::renderer_available(&app) {
                    continue;
                }
                let status = engine.status();
                let playing = status
                    .get("playing")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let paused = status
                    .get("paused")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !playing || paused {
                    continue;
                }
                let Some(current) = status
                    .get("deviceName")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                else {
                    continue;
                };
                let specific = status
                    .get("deviceId")
                    .and_then(Value::as_str)
                    .unwrap_or("default");

                // 默认设备：只读默认设备名，变了才重建。
                // 指定设备：隔一次（30 秒）枚举一次，确认选中的那台还在。
                let needs_restart = if specific.is_empty() || specific == "default" {
                    match engine.probe_default_device() {
                        Ok(probe) => {
                            let default = probe
                                .get("defaultName")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            !default.is_empty() && default != current
                        }
                        Err(err) => {
                            eprintln!("[device] 读取默认输出设备失败: {err}");
                            false
                        }
                    }
                } else {
                    ticks = ticks.wrapping_add(1);
                    if ticks % SPECIFIC_CHECK_TICKS != 0 {
                        continue;
                    }
                    matches!(engine.has_output_device(specific), Ok(false))
                };
                if !needs_restart {
                    continue;
                }
                if last_attempt.elapsed() < RETRY_COOLDOWN {
                    continue;
                }
                last_attempt = Instant::now();
                println!(
                    "[device] 后台输出设备变化（当前={current}，指定={specific}），重建输出流"
                );
                if let Err(err) = engine.restart_output() {
                    eprintln!("[device] 重建输出流失败（保持原状，稍后重试）: {err}");
                }
            }
        });
    if let Err(err) = spawned {
        eprintln!("[device] 设备监测线程启动失败: {err}");
    }
}
