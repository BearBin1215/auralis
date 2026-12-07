//! 桌面歌词窗（M5）。
//!
//! 独立窗口，透明 + 置顶 + 不占任务栏，路由固定 `#/lyric`；主窗口被后台策略
//! 销毁后歌词窗仍可独立存活，因此歌词数据与播放进度都以 Rust 内核为准。
//!
//! 通道处理入口固定在 [`handle_send`] / [`handle_invoke`]，由 `main.rs` 的兜底分支调用。
//! 通道名多数沿用上游 `.upstream/src/main/lyric.ts`；锁定相关的通道为本应用新增。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{
    webview::PageLoadEvent, AppHandle, LogicalPosition, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

use super::{favorite, play_history, queue, sleep_timer};
use crate::ipc_util;
use crate::{AppState, MAIN_LABEL};

/// 歌词窗 label（窗口与 webview 同名）。
pub const LYRIC_LABEL: &str = "lyric";

/// 默认 / 最小 / 最大尺寸，与上游 `lyric.ts` 一致（DIP）。
const DEFAULT_WIDTH: f64 = 800.0;
const DEFAULT_HEIGHT: f64 = 200.0;
const MIN_WIDTH: f64 = 600.0;
const MIN_HEIGHT: f64 = 200.0;
const MAX_WIDTH: f64 = 1600.0;
const MAX_HEIGHT: f64 = 800.0;

/// 位置尺寸落盘节流（拖动/改尺寸事件很密集）。
const SAVE_THROTTLE: Duration = Duration::from_millis(700);

/// 与上游 electron-store 的 `lyricWindowBounds` 结构保持一致。
///
/// `displayId` 在 Electron 里是显示器的数字 id；Tauri 的 `Monitor` 没有数字 id，所以这里
/// 存「`available_monitors()` 的下标」作为兼容字段，只在恢复时坐标失效（换了显示器布局）
/// 的情况下用来挑回上次那块屏。老配置里是 Electron 的 id 也能反序列化（只是一个不匹配的下标）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LyricBounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(rename = "displayId", default, skip_serializing_if = "Option::is_none")]
    display_id: Option<i64>,
}

/// 最近一次落盘时间（全局节流，歌词窗同一时刻只会有一个）。
static LAST_SAVE: OnceLock<Mutex<Instant>> = OnceLock::new();

fn last_save() -> &'static Mutex<Instant> {
    LAST_SAVE.get_or_init(|| Mutex::new(Instant::now() - Duration::from_secs(1)))
}

static DRAG_POSITION: Mutex<Option<LogicalPosition<f64>>> = Mutex::new(None);

/// 歌词锁定状态与解锁按钮热区（相对窗口客户区的 CSS 像素）。
///
/// 锁定时窗口整体鼠标穿透（WS_EX_TRANSPARENT），渲染层从此收不到任何鼠标事件，
/// 无法再靠悬停感知解锁按钮（Electron 上游靠 `setIgnoreMouseEvents(forward: true)`
/// 才有这件事）。这里记住解锁按钮的位置，由轮询线程在光标进入热区时临时关闭穿透，
/// 让「悬停锁图标再点击解锁」在 Tauri 里也能用。
static LOCKED: AtomicBool = AtomicBool::new(false);
static LOCK_ZONE: Mutex<Option<LockZone>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct LockZone {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

/// 启动时初始化。
///
/// 歌词窗是懒创建的（用户点「桌面歌词」才建），启动时没有窗口事件可绑，
/// 所以这里只留一个入口；恢复位置在 [`create_window`] 里做。
pub fn init(_app: &AppHandle) {}

/// 歌词窗是否已存在（托盘勾选状态与渲染层状态回填都用它）。
pub fn is_open(app: &AppHandle) -> bool {
    app.get_webview_window(LYRIC_LABEL).is_some()
}

/// 桌面歌词是否已锁定，供托盘显示当前状态。
pub fn is_locked() -> bool {
    LOCKED.load(Ordering::SeqCst)
}

/// 从托盘解锁，并通知歌词页面保存状态，防止下次打开又恢复旧锁定设置。
pub fn unlock(app: &AppHandle) {
    set_locked(app, false);
    emit_if_present(app, LYRIC_LABEL, "lyric-lock-changed", json!(false));
}

/// 打开歌词窗：已存在就显示并聚焦，不存在就创建。
pub fn open(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(LYRIC_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        super::tray::refresh(app);
        return;
    }

    // 建窗口必须在主线程；托盘/快捷键/SMTC 都可能从别的线程进来。
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if app_handle.get_webview_window(LYRIC_LABEL).is_some() {
            return;
        }
        match create_window(&app_handle) {
            Ok(_) => super::tray::refresh(&app_handle),
            Err(err) => eprintln!("[lyric] 创建歌词窗失败: {err}"),
        }
    });
}

/// 关闭歌词窗：通知渲染层后销毁，并刷新托盘勾选。
///
/// 上游顺序是「先给歌词窗发 lyric-window-close，再给主窗口发 lyric-control-back 'close'
/// 与 lyric-window-closed，最后销毁」。这里照做；两个窗口任一不存在都静默跳过。
pub fn close(app: &AppHandle) {
    let Some(window) = app.get_webview_window(LYRIC_LABEL) else {
        super::tray::refresh(app);
        return;
    };

    emit_if_present(app, LYRIC_LABEL, "lyric-window-close", Value::Null);
    emit_if_present(app, MAIN_LABEL, "lyric-control-back", json!("close"));
    emit_if_present(app, MAIN_LABEL, "lyric-window-closed", Value::Null);

    // 销毁前把最终位置落盘（拖动过程中可能还没到节流点）。
    save_bounds(app, &window, true);
    // 锁定状态随窗口销毁作废；轮询线程检测到窗口不存在后自行退出。
    LOCKED.store(false, Ordering::SeqCst);
    if let Ok(mut zone) = LOCK_ZONE.lock() {
        *zone = None;
    }
    if let Err(err) = window.destroy() {
        eprintln!("[lyric] 销毁歌词窗失败: {err}");
    }
    super::tray::refresh(app);
}

/// 托盘菜单开关：开着就关，关着就开。
pub fn toggle(app: &AppHandle) {
    if is_open(app) {
        close(app);
    } else {
        open(app);
    }
}

/// 处理 `ipcRenderer.send` 类通道；返回 `true` 表示已处理。
pub fn handle_send(app: &AppHandle, _state: &AppState, channel: &str, args: &Value) -> bool {
    match channel {
        "open-lyric" => open(app),
        "toggle-lyric" => toggle(app),
        "lyric-ready" => on_ready(app),
        "send-lyric" => send_lyric(app, args),
        "top-lyric" => {
            if let Some(window) = app.get_webview_window(LYRIC_LABEL) {
                let on_top = ipc_util::bool_at(args, 0).unwrap_or(true);
                let _ = window.set_always_on_top(on_top);
            }
        }
        "close-lyric" => close(app),
        // 锁定状态与解锁按钮热区：锁定时由轮询线程接管鼠标穿透（见 spawn_lock_poller）。
        "lyric-lock-state" => set_locked(app, ipc_util::bool_at(args, 0).unwrap_or(false)),
        "lyric-lock-zone" => update_lock_zone(ipc_util::at(args, 0)),
        "lyric-drag-start" => drag_start(app),
        "lyric-drag-move" => drag_move(app, args),
        "lyric-drag-end" => drag_end(app),
        "control-back" => control_back(app, args),
        // 队列镜像借道歌词域：main.rs 的兜底链只调 lyric/media/ext/source，
        // 不允许改 main.rs，所以 queue:sync 在这里转交给 queue 模块。
        "queue:sync" => queue::handle_sync(ipc_util::at(args, 0).unwrap_or(&Value::Null)),
        // 后台定时关闭的镜像：界面不在时由 Rust 到点暂停内核。
        "sleep-timer:sync" => {
            sleep_timer::handle_sync(ipc_util::at(args, 0).unwrap_or(&Value::Null))
        }
        // 收藏镜像：界面不在时托盘/快捷键靠它判断当前是否已收藏，并同步回本地列表。
        "favorite:sync" => favorite::handle_sync(ipc_util::at(args, 0).unwrap_or(&Value::Null)),
        _ => return false,
    }
    true
}

/// 处理 `ipcRenderer.invoke` 类通道；返回 `Some` 表示已处理。
pub fn handle_invoke(
    app: &AppHandle,
    state: &AppState,
    channel: &str,
    _args: &Value,
) -> Option<Value> {
    match channel {
        // 渲染层重建后据此恢复「歌词窗是否开着」，否则主窗口会以为没开、不再推歌词。
        "lyric:is-open" => Some(json!(is_open(app))),
        // 队列真相：渲染层可主动查询（重建恢复主要靠初始化脚本里的同一份快照）。
        "queue:state" => Some(queue::snapshot(app)),
        // 歌词窗在后台没有推送来源时，靠它拿「当前在放哪首、需不需要自己取歌词」。
        "lyric:state" => Some(current_state(app, state)),
        // 后台收藏变更 / 后台播放记录：界面重建或下次启动时取走并合并。
        "favorite:take-changes" => Some(favorite::take_changes(app)),
        "background-history:take" => Some(play_history::take(app)),
        _ => None,
    }
}

/// 当前歌曲与渲染层状态的轻量快照。
///
/// 为什么需要：歌词文本一直是主界面渲染层推给歌词窗的（`sendLyricToWin`）。后台
/// `destroy` 策略下界面已被销毁、`suspend` 策略下界面被冻结，都没有发送方。歌词窗
/// 拿这个通道自己判断：当前内核在放哪首、主界面还在不在，不在就自己按歌曲 id 取词。
fn current_state(app: &AppHandle, state: &AppState) -> Value {
    let song = state.now_playing.lock().ok().and_then(|slot| slot.clone());
    let playing = state.playing.lock().map(|p| *p).unwrap_or(false);
    json!({
        "song": song,
        "playing": playing,
        // 主界面可用时歌词由它推送（带译文/修正），歌词窗不要重复取。
        "rendererAvailable": crate::webview_ext::renderer_available(app),
    })
}

/// 歌词页面加载完成：通知主窗口补发完整歌词，并确保窗口已显示。
fn on_ready(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(LYRIC_LABEL) {
        if !window.is_visible().unwrap_or(false) {
            let _ = window.show();
        }
    }
    emit_if_present(app, MAIN_LABEL, "lyric-window-ready", Value::Null);
}

/// 主窗口推来的歌词数据原样转给歌词窗（payload 是 JSON 字符串，别解析）。
fn send_lyric(app: &AppHandle, args: &Value) {
    let Some(payload) = ipc_util::at(args, 0).cloned() else {
        return;
    };
    emit_if_present(app, LYRIC_LABEL, "receive-lyric", payload);
}

/// 渲染层同步锁定状态：锁定后立即进入穿透（热区内由轮询放行），解锁立刻恢复交互。
fn set_locked(app: &AppHandle, locked: bool) {
    let changed = LOCKED.swap(locked, Ordering::SeqCst) != locked;
    let Some(window) = app.get_webview_window(LYRIC_LABEL) else {
        return;
    };
    let desired_ignore = locked && !lock_zone_hit(&window);
    if let Err(err) = window.set_ignore_cursor_events(desired_ignore) {
        eprintln!("[lyric] 设置鼠标穿透失败 ignore={desired_ignore}: {err}");
    }
    if changed {
        super::tray::refresh(app);
    }
}

/// 渲染层上报解锁按钮的窗口内位置（CSS 像素）。
fn update_lock_zone(payload: Option<&Value>) {
    let Some(payload) = payload else {
        return;
    };
    let read = |key: &str| payload.get(key).and_then(Value::as_f64);
    let (Some(left), Some(top), Some(width), Some(height)) =
        (read("left"), read("top"), read("width"), read("height"))
    else {
        return;
    };
    if let Ok(mut zone) = LOCK_ZONE.lock() {
        *zone = Some(LockZone {
            left,
            top,
            width,
            height,
        });
    }
}

/// 光标是否在解锁按钮热区内（两边都换算成物理像素再比较）。
fn lock_zone_hit(window: &WebviewWindow) -> bool {
    let Some(zone) = LOCK_ZONE.lock().ok().and_then(|zone| *zone) else {
        return false;
    };
    let (Ok(position), Some((cursor_x, cursor_y))) = (window.inner_position(), cursor_position())
    else {
        return false;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    // 热区向外放宽 10 个逻辑像素，光标贴在按钮边缘时也能点中。
    const MARGIN: f64 = 10.0;
    let left = position.x as f64 + (zone.left - MARGIN) * scale;
    let top = position.y as f64 + (zone.top - MARGIN) * scale;
    let right = left + (zone.width + MARGIN * 2.0) * scale;
    let bottom = top + (zone.height + MARGIN * 2.0) * scale;
    cursor_x >= left && cursor_x < right && cursor_y >= top && cursor_y < bottom
}

#[cfg(windows)]
fn cursor_position() -> Option<(f64, f64)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut point = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut point).ok()? };
    Some((point.x as f64, point.y as f64))
}

#[cfg(not(windows))]
fn cursor_position() -> Option<(f64, f64)> {
    None
}

/// 锁定期间的解锁轮询：光标进入解锁按钮热区时临时关闭穿透，离开后恢复。
///
/// 线程随歌词窗创建、随窗口销毁退出；未锁定时每轮只做一次原子读取，开销可忽略。
fn spawn_lock_poller(app: &AppHandle) {
    let poller_app = app.clone();
    let spawned = thread::Builder::new()
        .name("amp-lyric-lock".into())
        .spawn(move || {
            let mut ignore = false;
            loop {
                thread::sleep(Duration::from_millis(50));
                let Some(window) = poller_app.get_webview_window(LYRIC_LABEL) else {
                    LOCKED.store(false, Ordering::SeqCst);
                    if let Ok(mut zone) = LOCK_ZONE.lock() {
                        *zone = None;
                    }
                    return;
                };
                let desired = LOCKED.load(Ordering::SeqCst) && !lock_zone_hit(&window);
                if desired == ignore {
                    continue;
                }
                if let Err(err) = window.set_ignore_cursor_events(desired) {
                    eprintln!("[lyric] 设置鼠标穿透失败 ignore={desired}: {err}");
                }
                ignore = desired;
            }
        });
    if let Err(err) = spawned {
        eprintln!("[lyric] 锁定轮询线程启动失败: {err}");
    }
}

/// 记录起始位置，并请求原生拖动。
fn drag_start(app: &AppHandle) {
    if is_locked() || !primary_mouse_button_down() {
        drag_end(app);
        return;
    }
    let Some(window) = app.get_webview_window(LYRIC_LABEL) else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    let position = window
        .outer_position()
        .ok()
        .map(|position| LogicalPosition::new(position.x as f64 / scale, position.y as f64 / scale));
    if let Ok(mut drag_position) = DRAG_POSITION.lock() {
        *drag_position = position;
    }
    if let Err(err) = window.start_dragging() {
        eprintln!("[lyric] 原生拖动不可用，改用鼠标位移: {err}");
    }
}

/// 原生拖动可能返回成功却没有移动；按起始位置累计，避免在原生位置上重复加位移。
fn drag_move(app: &AppHandle, args: &Value) {
    if is_locked() || !primary_mouse_button_down() {
        drag_end(app);
        return;
    }
    let Some(window) = app.get_webview_window(LYRIC_LABEL) else {
        return;
    };
    let delta = ipc_util::at(args, 0);
    let dx = delta
        .and_then(|value| value.get("deltaX"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let dy = delta
        .and_then(|value| value.get("deltaY"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let next = {
        let Ok(mut drag_position) = DRAG_POSITION.lock() else {
            return;
        };
        let Some(position) = drag_position.as_mut() else {
            return;
        };
        position.x += dx;
        position.y += dy;
        *position
    };
    let _ = window.set_position(next);
}

/// 拖动结束：清状态并强制落盘一次。
fn drag_end(app: &AppHandle) {
    let ended = DRAG_POSITION
        .lock()
        .map(|mut position| position.take().is_some())
        .unwrap_or(false);
    if !ended {
        return;
    }
    if let Some(window) = app.get_webview_window(LYRIC_LABEL) {
        save_bounds(app, &window, true);
    }
}

fn primary_mouse_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};

    // DOM 的 button=0 对应主键，Windows 的虚拟按键区分物理左右键。
    let button = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 {
        VK_RBUTTON
    } else {
        VK_LBUTTON
    };
    unsafe { GetAsyncKeyState(button.0 as i32) < 0 }
}

/// 歌词窗控制按钮的回报：主界面渲染层可用就原样转给主窗口；不可用就直接驱动桌面动作。
///
/// 注意不能只判主窗口是否存在：`suspend` 策略保留窗口但冻结 JS，事件发过去没人接，
/// 表现就是歌词窗的上一首/下一首/播放暂停在后台点了没反应。
fn control_back(app: &AppHandle, args: &Value) {
    let Some(command) = ipc_util::str_at(args, 0) else {
        return;
    };
    if crate::webview_ext::renderer_available(app) {
        ipc_util::emit_to(app, MAIN_LABEL, "lyric-control-back", json!(command));
        return;
    }
    // 界面销毁后由 Rust 接管：上一首/下一首走 queue 的后台队列推进。
    match command {
        "playpause" => super::dispatch_action(app, "togglePlay"),
        "prev" => super::dispatch_action(app, "previoustrack"),
        "next" => super::dispatch_action(app, "nexttrack"),
        other => println!("[lyric] 界面不在，忽略歌词窗控制命令 {other}"),
    }
}

/// 创建歌词窗并接上事件。
fn create_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    let saved = saved_bounds(app);
    let width = saved
        .as_ref()
        .map(|bounds| bounds.width.clamp(MIN_WIDTH, MAX_WIDTH))
        .unwrap_or(DEFAULT_WIDTH);
    let height = saved
        .as_ref()
        .map(|bounds| bounds.height.clamp(MIN_HEIGHT, MAX_HEIGHT))
        .unwrap_or(DEFAULT_HEIGHT);

    let script = {
        let state = app.state::<AppState>();
        crate::build_init_script(app, &state)
    };

    let window = WebviewWindowBuilder::new(
        app,
        LYRIC_LABEL,
        WebviewUrl::App("index.html#/lyric".into()),
    )
    .title("AMP Lyric")
    .inner_size(width, height)
    .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
    .decorations(false)
    // Tauri 文档说明：无边框窗口开 shadow 会带一条 1px 白边（Win11 还有圆角），
    // Win10 上还会被 DWM 画一圈投影边框——桌面歌词必须关掉，才能真透明。
    .shadow(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(true)
    .visible(false)
    .initialization_script(&script)
    .on_page_load(|window, payload| {
        println!("[page-load] {} {}", window.label(), payload.url());
        // 页面加载完成再显示：透明窗先显示容易闪一下底色。
        if payload.event() == PageLoadEvent::Finished {
            let _ = window.show();
        }
    })
    .build()?;

    if let Some(saved) = &saved {
        if position_on_screen(app, saved.x, saved.y) {
            let _ = window.set_position(LogicalPosition::new(saved.x, saved.y));
        } else if let Some(monitor) = saved
            .display_id
            .and_then(|id| usize::try_from(id).ok())
            .and_then(|index| app.available_monitors().ok()?.into_iter().nth(index))
        {
            // 坐标失效（显示器布局变了）时，优先回到上次所在的那块屏并居中。
            center_on_monitor(&window, &monitor, width, height);
        } else {
            let _ = window.center();
        }
    } else {
        let _ = window.center();
    }

    attach_handlers(app, &window);
    spawn_lock_poller(app);
    println!("[lyric] 歌词窗已创建 {width}x{height}");
    Ok(window)
}

/// 窗口事件：位置/尺寸落盘、关闭兜底、销毁后刷新托盘。
fn attach_handlers(app: &AppHandle, window: &WebviewWindow) {
    let app_handle = app.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            // 歌词窗无标题栏，正常关闭走 close-lyric；这里兜底（Alt+F4 等）走同一套通知。
            api.prevent_close();
            close(&app_handle);
        }
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            if let Some(window) = app_handle.get_webview_window(LYRIC_LABEL) {
                save_bounds(&app_handle, &window, false);
            }
        }
        WindowEvent::Destroyed => {
            println!("[lyric] 歌词窗已销毁");
            super::tray::refresh(&app_handle);
        }
        _ => {}
    });
}

/// 读配置里的位置尺寸；字段缺失或解析失败按「没有记录」处理。
fn saved_bounds(app: &AppHandle) -> Option<LyricBounds> {
    let state = app.state::<AppState>();
    let config = state.config_copy();
    serde_json::from_value(config.get("lyricWindowBounds")?.clone()).ok()
}

/// 把当前窗口位置尺寸写进 config.json 的 `lyricWindowBounds`。
fn save_bounds(app: &AppHandle, window: &WebviewWindow, force: bool) {
    if !force {
        let Ok(mut last) = last_save().lock() else {
            return;
        };
        if last.elapsed() < SAVE_THROTTLE {
            return;
        }
        *last = Instant::now();
    } else if let Ok(mut last) = last_save().lock() {
        *last = Instant::now();
    }

    let Some(next) = capture_bounds(app, window) else {
        return;
    };
    let state = app.state::<AppState>();
    state.mutate_config(|config| {
        config["lyricWindowBounds"] = json!(next);
    });
}

/// 取窗口的逻辑坐标与尺寸（DIP，与上游 electron-store 一致）。
///
/// `displayId` 在 Electron 里是显示器的数字 id；Tauri 的 Monitor 没有数字 id，所以这里
/// 存「`available_monitors()` 里的下标」作为兼容字段——它只在坐标失效时用来挑回上次那块屏。
fn capture_bounds(app: &AppHandle, window: &WebviewWindow) -> Option<LyricBounds> {
    let scale = window.scale_factor().ok()?;
    let size = window.inner_size().ok()?;
    let position = window.outer_position().ok()?;
    let display_id = window.current_monitor().ok().flatten().and_then(|current| {
        let current_position = *current.position();
        let current_name = current.name().cloned();
        app.available_monitors().ok().and_then(|monitors| {
            monitors
                .iter()
                .position(|monitor| {
                    *monitor.position() == current_position
                        && monitor.name().cloned() == current_name.clone()
                })
                .and_then(|index| i64::try_from(index).ok())
        })
    });
    Some(LyricBounds {
        x: position.x as f64 / scale,
        y: position.y as f64 / scale,
        width: size.width as f64 / scale,
        height: size.height as f64 / scale,
        display_id,
    })
}

/// 在指定显示器的工作区里居中（恢复时坐标失效的兜底）。
fn center_on_monitor(window: &WebviewWindow, monitor: &tauri::Monitor, width: f64, height: f64) {
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let left = area.position.x as f64 / scale;
    let top = area.position.y as f64 / scale;
    let area_width = area.size.width as f64 / scale;
    let area_height = area.size.height as f64 / scale;
    let x = left + (area_width - width) / 2.0;
    let y = top + (area_height - height) / 2.0;
    let _ = window.set_position(LogicalPosition::new(x, y));
}

/// 坐标是否还落在某块显示器里（允许 50px 容差，和上游 `lyric.ts` 的 ±50 判断一致）。
fn position_on_screen(app: &AppHandle, x: f64, y: f64) -> bool {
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
        x >= left - 50.0 && x < right + 50.0 && y >= top - 50.0 && y < bottom + 50.0
    })
}

/// 目标窗口存在才发事件：后台策略下主窗口可能已被销毁，`emit_to` 会报错刷日志。
fn emit_if_present(app: &AppHandle, label: &str, channel: &str, payload: Value) {
    if app.get_webview_window(label).is_some() {
        ipc_util::emit_to(app, label, channel, payload);
    }
}
