//! WebView2 的生命周期控制（Windows）。
//!
//! 隐藏到托盘后，仅 `hide()` 只是把 WebView2 设为不可见，Chromium 会自行降频，
//! 但内存回收有限；调用 `ICoreWebView2_3::TrySuspend` 可以进一步挂起渲染，
//! 恢复时用 `Resume`。这两步是「后台低占用」方案的关键动作。

use std::sync::atomic::{AtomicBool, Ordering};

/// 进程级「渲染层已被挂起」标志：TrySuspend 成功后置位，窗口显示 / Resume 后清空。
///
/// 为什么要进程级：suspend 模式只隐藏不销毁窗口，挂起后窗口对象仍然存在，
/// `get_webview_window().is_some()` 分不清「JS 在跑」和「JS 被冻结」；而托盘、
/// 系统媒体键和后台连播的判断分散在别的线程里，拿不到窗口的挂起状态，只能读这里。
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// 进程级「渲染层已接管播放」标志：主窗口调 `renderer:ready` 接管成功后置位，
/// 建窗、挂起、销毁时清回 false。
static RENDERER_READY: AtomicBool = AtomicBool::new(false);

/// 写入渲染层接管状态。接管成功前由 Rust 后台队列继续推进播放。
pub fn set_renderer_ready(ready: bool) {
    RENDERER_READY.store(ready, Ordering::SeqCst);
}

/// 渲染层是否已被挂起（JS 冻结，收不到 IPC 与 `ipc:*` 事件）。
pub fn is_suspended() -> bool {
    SUSPENDED.load(Ordering::SeqCst)
}

/// 写入挂起标志。恢复、重建窗口等「界面重新可用」的路径把它清回 false。
pub fn set_suspended(suspended: bool) {
    SUSPENDED.store(suspended, Ordering::SeqCst);
}

/// 渲染层现在能不能接动作：窗口还在、WebView 没被挂起，且主窗口已完成接管。
///
/// 为什么不能只看窗口：suspend 模式保留窗口但冻结 JS，把托盘动作 emit 进去
/// 没人接，用户看到的就是「点了没反应」；后台连播也会误以为渲染层会自己推进。
/// 为什么还要看接管：窗口重建后 JS 要先读完快照才能响应动作，这期间仍由 Rust
/// 后台队列推进；`renderer:ready` 确认接管成功后，推进权才交回渲染层。
pub fn renderer_available(app: &tauri::AppHandle) -> bool {
    use tauri::Manager;
    RENDERER_READY.load(Ordering::SeqCst)
        && app.get_webview_window(crate::MAIN_LABEL).is_some()
        && !is_suspended()
}

#[cfg(windows)]
pub fn try_suspend(window: &tauri::WebviewWindow) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3;
    use webview2_com::TrySuspendCompletedHandler;
    use windows::core::Interface;

    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let suspend_window = window.clone();
    let result = window.with_webview(move |webview| unsafe {
        if suspend_window.is_visible().unwrap_or(false) {
            return;
        }
        set_renderer_ready(false);
        println!("[webview] 进入挂起流程");
        let controller = webview.controller();
        // TrySuspend 的前提是 WebView 不可见；hide() 不一定同步到控制器，这里显式设一次。
        match controller.SetIsVisible(false) {
            Ok(()) => println!("[webview] 已设为不可见"),
            Err(e) => eprintln!("[webview] SetIsVisible(false) 失败: {e}"),
        }
        let core = match controller.CoreWebView2() {
            Ok(core) => core,
            Err(e) => {
                eprintln!("[webview] 取 CoreWebView2 失败: {e}");
                return;
            }
        };
        let core3 = match core.cast::<ICoreWebView2_3>() {
            Ok(core3) => core3,
            Err(e) => {
                eprintln!("[webview] 当前 WebView2 不支持挂起接口: {e}");
                return;
            }
        };
        let callback_window = suspend_window.clone();
        let handler = TrySuspendCompletedHandler::create(Box::new(move |error_code, suspended| {
            error_code?;
            println!("[webview] 挂起完成 suspended={suspended:?}");
            // 以完成回调的结果为准写标志：TrySuspend 发起成功但最终没挂起（suspended=false，
            // 例如窗口又在挂起过程中被显示出来）时 JS 还活着，这时把渲染层当冻结会让
            // 托盘动作绕过界面、播完一首被两边各推一次。
            // 挂起是异步的，回调在主线程稍后执行，所以标志只能在这里写，
            // 不能放在 with_webview 返回之后（从后台线程调用时那里还是排队状态）。
            SUSPENDED.store(suspended, Ordering::SeqCst);
            if callback_window.is_visible().unwrap_or(false) {
                resume(&callback_window);
                use tauri::Emitter;
                let _ = callback_window.emit("ipc:renderer-resume", ());
            }
            Ok(())
        }));
        match core3.TrySuspend(&handler) {
            Ok(()) => {
                println!("[webview] TrySuspend 已调用");
                flag.store(true, Ordering::SeqCst);
            }
            Err(e) => eprintln!("[webview] TrySuspend 失败: {e}"),
        }
        println!("[webview] 挂起流程结束");
    });

    if let Err(e) = result {
        eprintln!("[webview] with_webview 调度失败: {e}");
        return false;
    }
    called.load(Ordering::SeqCst)
}

#[cfg(windows)]
pub fn resume(window: &tauri::WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3;
    use windows::core::Interface;

    // 先在调用现场清标志：窗口已经要显示出来了，托盘/媒体键的动作必须重新交给渲染层，
    // 否则会一直走「内核直控」分支，界面按钮状态和实际播放对不上。
    set_suspended(false);
    let _ = window.with_webview(|webview| unsafe {
        let controller = webview.controller();
        let Ok(core) = controller.CoreWebView2() else {
            return;
        };
        let Ok(core3) = core.cast::<ICoreWebView2_3>() else {
            return;
        };
        if let Err(e) = core3.Resume() {
            eprintln!("[webview] Resume 失败: {e}");
        }
        let _ = controller.SetIsVisible(true);
    });
}

#[cfg(not(windows))]
pub fn try_suspend(_window: &tauri::WebviewWindow) -> bool {
    false
}

#[cfg(not(windows))]
pub fn resume(_window: &tauri::WebviewWindow) {
    set_suspended(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 挂起标志是进程级的：置位后托盘/连播都应看到「渲染层不可用」，
    /// 恢复后必须能清回 false，否则界面显示出来还会被当成冻结状态。
    #[test]
    fn suspended_flag_roundtrip() {
        assert!(!is_suspended());
        set_suspended(true);
        assert!(is_suspended());
        set_suspended(false);
        assert!(!is_suspended());
    }
}
