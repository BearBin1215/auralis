//! 语言切换、系统通知、GPU 加速、重启与远程控制配置（M7）。
//!
//! 这些都是「一行就够」的通道，但行为要和上游对得上：
//!   - `change-language`：落配置 + 重建托盘菜单 + 广播 `language-changed`；
//!   - `show-notification`：Tauri 没有内置系统通知（要额外插件），先降级成托盘提示；
//!   - `update-gpu-acceleration`：只落配置并发 `gpu-acceleration-updated`，
//!     真正生效要下次启动时给 WebView2 加 `--disable-gpu` 参数（需 lead 在 main.rs 早期接线）；
//!   - `update-remote-control-config`：落配置并让远程控制服务按新配置重启/停止；
//!   - `restart`：调 Tauri 的 restart（重开进程）。

use std::time::Duration;

use serde_json::{json, Value};
use tauri::AppHandle;

use crate::ipc_util;
use crate::AppState;

/// 托盘 icon 的 id，见 `desktop/tray.rs` 的 TRAY_ID。
const TRAY_ID: &str = "auralis-tray";
/// 降级通知在托盘上停留的时长。
const NOTIFY_TOOLTIP_MS: u64 = 6_000;

/// 处理 `ipcRenderer.send` 类通道；返回 `true` 表示已认领。
pub fn handle_send(app: &AppHandle, state: &AppState, channel: &str, args: &Value) -> bool {
    match channel {
        "change-language" => {
            let locale = ipc_util::str_at(args, 0).unwrap_or("").trim().to_string();
            if !locale.is_empty() {
                state.mutate_config(|config| {
                    config["set"]["language"] = json!(locale);
                });
                // 托盘菜单里的语言勾选与菜单文字要跟着换。
                crate::desktop::tray::refresh(app);
                ipc_util::emit_all(app, "language-changed", json!(locale));
                println!("[ext] 语言已切换: {locale}");
            }
            true
        }

        "show-notification" => {
            show_notification(app, args);
            true
        }

        "update-gpu-acceleration" => {
            let enabled = ipc_util::bool_at(args, 0).unwrap_or(false);
            state.mutate_config(|config| {
                config["set"]["enableGpuAcceleration"] = json!(enabled);
            });
            // mutate_config 内部把错误吞成日志，这里回读一次确认真的落盘了；
            // 失败时按上游语义发 gpu-acceleration-update-error。
            let applied = state
                .config_copy()
                .pointer("/set/enableGpuAcceleration")
                .and_then(Value::as_bool)
                == Some(enabled);
            if applied {
                // 和上游一样：只回「已保存」，重启后才生效。
                ipc_util::emit_to(
                    app,
                    ipc_util::main_label(),
                    "gpu-acceleration-updated",
                    json!(enabled),
                );
                println!("[ext] GPU 加速开关已保存为 {enabled}（重启后生效）");
            } else {
                ipc_util::emit_to(
                    app,
                    ipc_util::main_label(),
                    "gpu-acceleration-update-error",
                    json!("GPU 加速设置写入配置失败"),
                );
                eprintln!("[ext] GPU 加速设置写入失败");
            }
            true
        }

        "update-remote-control-config" => {
            if let Some(config) = ipc_util::at(args, 0).cloned() {
                state.mutate_config(|current| {
                    current["remoteControl"] = config;
                });
                // 配置落盘后立刻按新配置重启/停止服务（端口冲突只写日志，不影响保存结果）。
                let latest = state.config_copy();
                crate::ext::remote::apply(app, &latest);
                println!("[ext] 远程控制配置已保存");
            }
            true
        }

        "restart" => restart(app, state),

        _ => false,
    }
}

/// 重启应用。
///
/// `restart` 在 shim 里有两个入口：`window.api.restart()`（invoke）和
/// `ipcRenderer.send('restart')`（send），两边都走这个函数。
/// 返回 `!` 表示调用后不会再回到调用方。
pub fn restart(app: &AppHandle, state: &AppState) -> ! {
    println!("[ext] 收到重启请求");
    // 先置退出标志，避免 RunEvent::ExitRequested 里的托盘常驻逻辑拦住退出。
    state.set_quitting();
    app.restart();
}

/// 处理 `get-remote-control-config`。
///
/// 配置不存在时返回默认值，保证设置页首次打开也能拿到完整形状。
pub fn remote_control_config(state: &AppState) -> Value {
    let config = state.config_copy();
    config
        .get("remoteControl")
        .cloned()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "enabled": false, "port": 31888, "allowedIps": [] }))
}

/// 系统通知的降级实现。
///
/// 上游 `new Notification({title, body}).show()` 在 Tauri 里要么装
/// tauri-plugin-notification 要么自己调 WinRT，代价都超出「最小实现」；
/// 这里改成托盘 tooltip 显示 6 秒（`desktop::tray::refresh` 会把它恢复成
/// 正常的「正在播放」提示），同时在控制台留一行。缺口写进交付说明。
fn show_notification(app: &AppHandle, args: &Value) {
    let payload = ipc_util::at(args, 0).cloned().unwrap_or(Value::Null);
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Auralis");
    let body = payload.get("body").and_then(Value::as_str).unwrap_or("");
    notify(app, title, body);
}

/// 后台事件（下载完成、定时关闭、收藏切换）的提示入口。
///
/// 与渲染层主动调 `show-notification` 走同一套降级：托盘 tooltip 停 6 秒再刷新回
/// 「正在播放」，另外在控制台留一行，便于无界面时排障。
pub fn notify(app: &AppHandle, title: &str, body: &str) {
    println!("[ext] 通知: {title} {body}");

    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let text = if body.is_empty() {
        title.to_string()
    } else {
        format!("{title}：{body}")
    };
    let _ = tray.set_tooltip(Some(text));

    let app_handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("notify-restore".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(NOTIFY_TOOLTIP_MS));
            crate::desktop::tray::refresh(&app_handle);
        });
    if let Err(err) = spawned {
        eprintln!("[ext] 通知提示恢复线程启动失败: {err}");
    }
}
