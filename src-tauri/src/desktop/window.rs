//! 主窗口的创建、显示/隐藏、迷你模式与窗口状态记忆。
//!
//! 托盘与后台策略都走这里：关闭请求先拦下来交给托盘，真正退出只由 `quit` 触发。

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

use crate::{AppState, MAIN_LABEL};

/// 主窗口默认尺寸（与上游一致）。
pub const DEFAULT_WIDTH: f64 = 1200.0;
pub const DEFAULT_HEIGHT: f64 = 780.0;
/// 最小尺寸（上游按屏幕 30% 取大值，这里固定 900×640，够放下播放栏与侧栏）。
pub const MIN_WIDTH: f64 = 900.0;
pub const MIN_HEIGHT: f64 = 640.0;
/// 迷你播放条尺寸（上游 DIP）。
pub const MINI_WIDTH: f64 = 340.0;
pub const MINI_HEIGHT: f64 = 64.0;
pub const MINI_EXPANDED_HEIGHT: f64 = 400.0;
/// 窗口状态落盘节流。
const SAVE_THROTTLE: Duration = Duration::from_millis(700);

/// 与上游 electron-store 的 `windowState` 结构保持一致。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowState {
    pub width: f64,
    pub height: f64,
    pub x: f64,
    pub y: f64,
    #[serde(rename = "isMaximized", default)]
    pub is_maximized: bool,
}

/// 创建主窗口并接上关闭/尺寸事件。
pub fn create_main_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    crate::webview_ext::set_renderer_ready(false);
    let saved = saved_state(app);
    let width = saved.as_ref().map(|s| s.width).unwrap_or(DEFAULT_WIDTH);
    let height = saved.as_ref().map(|s| s.height).unwrap_or(DEFAULT_HEIGHT);
    let script = {
        let state = app.state::<AppState>();
        crate::build_init_script(app, &state)
    };

    let window = WebviewWindowBuilder::new(app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
        .title("Auralis")
        .inner_size(width, height)
        .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
        .decorations(false)
        .visible(false)
        .initialization_script(&script)
        // 导航拦截：主窗口只允许停在应用自身的源上。
        //
        // 为什么需要：WebView2 里点一个站外链接（或页面里 location.href 改到外站）
        // 会把主窗口本身导航走，界面变成外站、播放控制全没了，而且没有后退按钮
        // 能保证回来。这里拦下非本地源，改交给系统浏览器打开，和 shim 里
        // window.open 的处理保持一致。
        .on_navigation(|url| {
            if navigation_allowed(url) {
                return true;
            }
            let external = url.to_string();
            if matches!(url.scheme(), "http" | "https") {
                // 不在 WebView 的导航回调里同步起进程，避免拖慢渲染线程。
                std::thread::spawn(move || {
                    if let Err(err) = crate::open_external_url(&external) {
                        eprintln!("[window] 导航已拦下，但打开系统浏览器失败: {err}");
                    }
                });
            } else {
                println!("[window] 已拦截非 http(s) 导航: {external}");
            }
            false
        })
        .on_page_load(|webview, payload| {
            println!("[page-load] {} {}", webview.label(), payload.url());
        })
        .build()?;

    // 新建出来的 WebView 不可能处于挂起状态；清一次标志，防止异常路径（挂起状态下
    // 窗口被销毁再重建）把新界面误判成冻结。
    crate::webview_ext::set_suspended(false);

    // 后台策略可能在迷你模式下把窗口销毁了，而 Rust 的 mini_mode 是进程级的。
    // 重建出来的是普通窗口，标志必须一起清掉：否则 enter_mini_mode 会早退（迷你按钮
    // 点了没反应）、save_state 也一直跳过（窗口位置不再记忆），直到重启应用。
    let state = app.state::<AppState>();
    state.mini_mode.store(false, Ordering::SeqCst);
    if let Ok(mut slot) = state.pre_mini.lock() {
        *slot = None;
    }

    if let Some(saved) = &saved {
        if monitor_contains(app, saved.x, saved.y) {
            let _ = window.set_position(LogicalPosition::new(saved.x, saved.y));
        }
        if saved.is_maximized {
            let _ = window.maximize();
        }
    } else {
        let _ = window.center();
    }

    attach_handlers(app, &window);
    let _ = window.show();
    let _ = window.set_focus();
    println!("[window] 主窗口已创建 {}x{}", width, height);
    Ok(window)
}

/// 主窗口允许的导航目标。
///
/// 白名单只有三类：
///  - 生产环境的自定义协议源：WebView2 上是 `http://tauri.localhost`，
///    其它平台是 `tauri://localhost`（两者都放行，按平台习惯走）；
///  - dev 构建的 vite 源 `http://127.0.0.1:1420`（只在 debug 构建里放行，
///    打包后不该出现这个源）；
///  - `about:`（wry 内部的空白页导航）。
fn navigation_allowed(url: &tauri::Url) -> bool {
    let host = url.host_str().unwrap_or("");
    match url.scheme() {
        "tauri" => host == "localhost",
        "http" | "https" => {
            // 生产：asset 协议在 Windows 上被映射成 http://tauri.localhost。
            if host == "tauri.localhost" {
                return true;
            }
            // dev：vite 开发服务器。只认调试构建，避免打包版被同机服务劫持。
            cfg!(debug_assertions) && host == "127.0.0.1" && url.port() == Some(1420)
        }
        "about" => true,
        _ => false,
    }
}

fn attach_handlers(app: &AppHandle, window: &WebviewWindow) {
    let app_handle = app.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            let state = app_handle.state::<AppState>();
            if state.quitting.load(Ordering::SeqCst) {
                return;
            }
            api.prevent_close();
            hide_to_tray(&app_handle);
        }
        WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
            if let Some(window) = app_handle.get_webview_window(MAIN_LABEL) {
                save_state(&app_handle, &window, false);
            }
        }
        WindowEvent::Destroyed => {
            crate::webview_ext::set_renderer_ready(false);
            println!("[window] 主窗口已销毁");
        }
        _ => {}
    });
}

/// 显示主窗口；窗口被销毁过就重新创建一个。
pub fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        // suspend 策略只隐藏不销毁窗口：show() 之后必须把 WebView2 从挂起里叫回来，
        // 否则用户看到的是一张不响应操作的冻结画面。
        resume_renderer_if_suspended(&window);
        if !crate::webview_ext::renderer_available(app) {
            let _ = window.emit("ipc:renderer-resume", ());
        }
        let _ = window.set_focus();
        return;
    }
    // 窗口可能已被后台策略销毁：回到主线程重建。
    //
    // 这里必须先从当前线程跳出去再投递，不能直接 `run_on_main_thread`：
    // Tauri 在界面线程上调用它时会**当场嵌套执行**，嵌套里再建 WebView2 窗口
    // 会把消息泵锁死（实测从歌词窗发 restore-window、或点托盘「显示主窗口」
    // 会让整个应用卡住、invoke 永不返回）。转一手线程后投递的是「排队任务」。
    let app_handle = app.clone();
    std::thread::Builder::new()
        .name("amp-rebuild-main".into())
        .spawn(move || {
            let app_for_closure = app_handle.clone();
            let _ = app_handle.run_on_main_thread(move || {
                if app_for_closure.get_webview_window(MAIN_LABEL).is_some() {
                    return;
                }
                if let Err(err) = create_main_window(&app_for_closure) {
                    eprintln!("[window] 重建主窗口失败: {err}");
                } else {
                    println!("[window] 界面已重建");
                }
            });
        })
        .expect("重建主窗口线程启动失败");
}

/// suspend 模式下窗口还在但 JS 被冻结：显示窗口时顺手 Resume 并清掉挂起标志。
///
/// 只在标志为 true 时才调 Resume，避免对从未挂起过的 WebView 做多余的 COM 调用。
fn resume_renderer_if_suspended(window: &WebviewWindow) {
    if crate::webview_ext::is_suspended() {
        crate::webview_ext::resume(window);
        println!("[window] 已恢复挂起的界面进程");
    }
}

/// 后台策略：销毁界面进程 / 挂起 / 常驻。
///
/// 配置项 `set.backgroundMode`，默认 `destroy`——隐藏即销毁 WebView，只留 Rust 进程
/// 跑播放；唤起时重建界面，播放与路由靠 localStorage + 内核状态回填。
pub fn background_mode(app: &AppHandle) -> String {
    let state = app.state::<AppState>();
    let config = state.config_copy();
    config
        .pointer("/set/backgroundMode")
        .and_then(|v| v.as_str())
        .unwrap_or("destroy")
        .to_string()
}

/// 隐藏到托盘：保存窗口状态后隐藏，并按后台策略回收界面进程。
pub fn hide_to_tray(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_LABEL) else {
        return;
    };
    save_state(app, &window, true);
    let _ = window.hide();
    println!("[window] 已隐藏到托盘");

    let mode = background_mode(app);
    match mode.as_str() {
        "keep" => {}
        "suspend" => {
            let app_handle = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(600));
                let Some(window) = app_handle.get_webview_window(MAIN_LABEL) else {
                    return;
                };
                if window.is_visible().unwrap_or(false) {
                    return;
                }
                crate::webview_ext::set_renderer_ready(false);
                let suspended = crate::webview_ext::try_suspend(&window);
                // 从后台线程调用时这里拿不到最终结果：accepted 只表示 TrySuspend 是否同步执行，
                // 真正的挂起结果由 webview_ext 里的完成回调打印/置位。
                println!("[window] 挂起请求已提交 accepted={suspended}");
            });
        }
        _ => {
            let app_handle = app.clone();
            std::thread::spawn(move || {
                // 给 WebView 一点时间落盘 localStorage（路由、进度）。
                std::thread::sleep(Duration::from_millis(180));
                let Some(window) = app_handle.get_webview_window(MAIN_LABEL) else {
                    return;
                };
                if window.is_visible().unwrap_or(false) {
                    return;
                }
                crate::webview_ext::set_renderer_ready(false);
                if let Err(err) = window.destroy() {
                    eprintln!("[window] 销毁界面失败: {err}");
                    return;
                }
                println!("[window] 已销毁界面进程，仅保留 Rust 进程与播放内核");
            });
        }
    }
}

/// 托盘点击 / 快捷键切换：可见且在前台就隐藏，否则显示。
pub fn toggle_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_LABEL) else {
        show_main_window(app);
        return;
    };
    let visible = window.is_visible().unwrap_or(false);
    let focused = window.is_focused().unwrap_or(false);
    if visible && focused {
        hide_to_tray(app);
    } else if visible {
        let _ = window.set_focus();
    } else {
        show_main_window(app);
    }
}

pub fn is_mini_mode(app: &AppHandle) -> bool {
    app.state::<AppState>().mini_mode.load(Ordering::SeqCst)
}

/// 进入迷你播放条模式：小窗置顶、右上角。
pub fn enter_mini_mode(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_LABEL) else {
        return;
    };
    let state = app.state::<AppState>();
    if state.mini_mode.load(Ordering::SeqCst) {
        return;
    }

    let previous = capture_state(app, &window);
    if previous.is_some() {
        if let Ok(mut slot) = state.pre_mini.lock() {
            *slot = previous;
        }
    }
    state.mini_mode.store(true, Ordering::SeqCst);

    let _ = window.unmaximize();
    let _ = window.set_min_size(Some(LogicalSize::new(MINI_WIDTH, MINI_HEIGHT)));
    let _ = window.set_max_size(Some(LogicalSize::new(MINI_WIDTH, MINI_EXPANDED_HEIGHT)));
    let _ = window.set_resizable(false);
    let _ = window.set_always_on_top(true);
    let _ = window.set_size(LogicalSize::new(MINI_WIDTH, MINI_HEIGHT));

    if let Ok(Some(monitor)) = window.current_monitor() {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let x = area.position.x as f64 / scale + area.size.width as f64 / scale - MINI_WIDTH - 20.0;
        let y = area.position.y as f64 / scale + 20.0;
        let _ = window.set_position(LogicalPosition::new(x, y));
    }

    let _ = app.emit("ipc:mini-mode", json!(true));
    println!("[window] 进入迷你模式");
}

/// 退出迷你模式，恢复进入前的窗口状态。
pub fn exit_mini_mode(app: &AppHandle) {
    // 窗口可能已被后台策略销毁（用户从托盘隐藏过），这时"恢复窗口"要先把它建回来，
    // 否则从迷你播放条/歌词窗发 restore-window 会没有任何反应。
    let Some(window) = app.get_webview_window(MAIN_LABEL) else {
        show_main_window(app);
        return;
    };
    let state = app.state::<AppState>();
    if !state.mini_mode.load(Ordering::SeqCst) {
        let _ = window.show();
        // 从歌词窗发 restore-window、或其它路径把窗口叫出来时，也要处理挂起状态。
        resume_renderer_if_suspended(&window);
        let _ = window.set_focus();
        return;
    }
    state.mini_mode.store(false, Ordering::SeqCst);

    let _ = window.set_resizable(true);
    let _ = window.set_max_size(None::<LogicalSize<f64>>);
    let _ = window.set_min_size(Some(LogicalSize::new(MIN_WIDTH, MIN_HEIGHT)));
    let _ = window.set_always_on_top(false);

    if let Ok(mut slot) = state.pre_mini.lock() {
        if let Some(previous) = slot.take() {
            let _ = window.set_size(LogicalSize::new(previous.width, previous.height));
            if monitor_contains(app, previous.x, previous.y) {
                let _ = window.set_position(LogicalPosition::new(previous.x, previous.y));
            }
            if previous.is_maximized {
                let _ = window.maximize();
            }
        }
    }

    let _ = window.show();
    resume_renderer_if_suspended(&window);
    let _ = window.set_focus();
    let _ = app.emit("ipc:mini-mode", json!(false));
    println!("[window] 退出迷你模式");
}

/// 迷你模式里展开/收起播放列表。
pub fn resize_mini_window(app: &AppHandle, show_playlist: bool) {
    let Some(window) = app.get_webview_window(MAIN_LABEL) else {
        return;
    };
    if !is_mini_mode(app) {
        return;
    }
    let target = if show_playlist {
        MINI_EXPANDED_HEIGHT
    } else {
        MINI_HEIGHT
    };
    let _ = window.set_min_size(Some(LogicalSize::new(MINI_WIDTH, MINI_HEIGHT)));
    let _ = window.set_max_size(Some(LogicalSize::new(MINI_WIDTH, MINI_EXPANDED_HEIGHT)));
    let _ = window.set_size(LogicalSize::new(MINI_WIDTH, target));
}

/// 页面请求的显式改尺寸（上游 `resize-window`）。
pub fn resize_window(app: &AppHandle, width: f64, height: f64) {
    let Some(window) = app.get_webview_window(MAIN_LABEL) else {
        return;
    };
    let width = width.max(MIN_WIDTH);
    let height = height.max(MIN_HEIGHT);
    let _ = window.set_size(LogicalSize::new(width, height));
    save_state(app, &window, true);
}

fn saved_state(app: &AppHandle) -> Option<WindowState> {
    let state = app.state::<AppState>();
    let config = state.config_copy();
    let mut parsed: WindowState =
        serde_json::from_value(config.get("windowState")?.clone()).ok()?;
    parsed.width = parsed.width.max(MIN_WIDTH);
    parsed.height = parsed.height.max(MIN_HEIGHT);
    Some(parsed)
}

fn capture_state(app: &AppHandle, window: &WebviewWindow) -> Option<WindowState> {
    let scale = window.scale_factor().ok()?;
    let size = window.inner_size().ok()?;
    let position = window.outer_position().ok()?;
    let is_maximized = window.is_maximized().unwrap_or(false);

    let (mut width, mut height) = (size.width as f64 / scale, size.height as f64 / scale);
    if is_maximized {
        if let Some(previous) = saved_state(app).filter(|s| !s.is_maximized) {
            width = previous.width;
            height = previous.height;
        }
    }

    Some(WindowState {
        width,
        height,
        x: position.x as f64 / scale,
        y: position.y as f64 / scale,
        is_maximized,
    })
}

fn save_state(app: &AppHandle, window: &WebviewWindow, force: bool) {
    let state = app.state::<AppState>();
    if state.mini_mode.load(Ordering::SeqCst) {
        return;
    }
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    if !force {
        let Ok(mut last) = state.last_window_save.lock() else {
            return;
        };
        if last.elapsed() < SAVE_THROTTLE {
            return;
        }
        *last = Instant::now();
    } else if let Ok(mut last) = state.last_window_save.lock() {
        *last = Instant::now();
    }

    let Some(next) = capture_state(app, window) else {
        return;
    };
    state.mutate_config(|config| {
        config["windowState"] = json!(next);
    });
}

fn monitor_contains(app: &AppHandle, x: f64, y: f64) -> bool {
    let Ok(monitors) = app.available_monitors() else {
        return false;
    };
    monitors.iter().any(|monitor| {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let left = area.position.x as f64 / scale;
        let top = area.position.y as f64 / scale;
        let right = left + area.size.width as f64 / scale;
        let bottom = top + area.size.height as f64 / scale;
        x >= left && x <= right - 80.0 && y >= top && y <= bottom - 80.0
    })
}
