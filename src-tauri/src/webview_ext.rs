//! WebView2 的生命周期控制（Windows）。
//!
//! 隐藏到托盘后，仅 `hide()` 只是把 WebView2 设为不可见，Chromium 会自行降频，
//! 但内存回收有限；调用 `ICoreWebView2_3::TrySuspend` 可以进一步挂起渲染，
//! 恢复时用 `Resume`。这两步是「后台低占用」方案的关键动作。

#[cfg(windows)]
pub fn try_suspend(window: &tauri::WebviewWindow) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3;
    use webview2_com::TrySuspendCompletedHandler;
    use windows::core::Interface;

    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let result = window.with_webview(move |webview| unsafe {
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
        let handler = TrySuspendCompletedHandler::create(Box::new(|error_code, suspended| {
            error_code?;
            println!("[webview] 挂起完成 suspended={suspended:?}");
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
#[allow(dead_code)] // M4 从托盘恢复窗口时使用
pub fn resume(window: &tauri::WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3;
    use windows::core::Interface;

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
pub fn resume(_window: &tauri::WebviewWindow) {}
