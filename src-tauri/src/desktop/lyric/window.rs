//! Win32 窗口、鼠标输入与 DPI 坐标处理。

use super::model::{self, Settings};
use super::raw_mouse::{self, RawMouseCapture};
use serde_json::{json, Value};
use std::cell::Cell;
use tauri::AppHandle;
use windows::core::{w, Result as WinResult};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const DEFAULT_WIDTH: i32 = 800;
const DEFAULT_HEIGHT: i32 = 200;
pub(super) const CONTROL_TOP: f32 = 8.0;
pub(super) const CONTROL_SIZE: f32 = 34.0;
pub(super) const CONTROL_GAP: f32 = 7.0;
pub(super) const CONTROL_HEIGHT: f32 = CONTROL_TOP + CONTROL_SIZE;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    FontSmaller,
    FontLarger,
    Previous,
    PlayPause,
    Next,
    Color,
    TextColor,
    Translation,
    DisplayMode,
    Lock,
    Close,
}

impl Control {
    pub(super) const ALL: [Self; 11] = [
        Self::FontSmaller,
        Self::FontLarger,
        Self::Previous,
        Self::PlayPause,
        Self::Next,
        Self::Color,
        Self::TextColor,
        Self::Translation,
        Self::DisplayMode,
        Self::Lock,
        Self::Close,
    ];
}

const MIN_WIDTH: f32 = 600.0;
const MIN_HEIGHT: f32 = 120.0;
const MAX_WIDTH: f32 = 1600.0;
const MAX_HEIGHT: f32 = 800.0;

/// 保存逻辑坐标与当时的缩放比例。
///
/// `scaleFactor` 用于下次启动按保存时的 DPI 还原物理位置；
/// 旧版 WebView 歌词窗写入的 `displayId` 仍可读取，但新配置不再写入。
pub(super) fn capture_bounds(hwnd: HWND) -> Option<Value> {
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let scale = window_scale(hwnd) as f64;
        Some(json!({
            "x": rect.left as f64 / scale,
            "y": rect.top as f64 / scale,
            "width": (rect.right - rect.left) as f64 / scale,
            "height": (rect.bottom - rect.top) as f64 / scale,
            "scaleFactor": scale,
        }))
    }
}

pub(super) fn choose_color(hwnd: HWND, current_color: &str) -> Option<String> {
    let mut custom = [COLORREF(0); 16];
    let (r, g, b, _) = model::parse_color(current_color)?;
    let component = |value: f32| (value * 255.0).round() as u32;
    let mut dialog = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: COLORREF(component(r) | (component(g) << 8) | (component(b) << 16)),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    unsafe {
        if !ChooseColorW(&mut dialog).as_bool() {
            return None;
        }
    }
    let color = dialog.rgbResult;
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        color.0 & 0xff,
        (color.0 >> 8) & 0xff,
        (color.0 >> 16) & 0xff
    ))
}

#[derive(Default)]
pub(super) struct WindowInput {
    pub(super) scale: Cell<f32>,
    pub(super) locked: Cell<bool>,
    pub(super) hovered: Cell<bool>,
    pub(super) dirty: Cell<bool>,
    pub(super) closing: Cell<bool>,
    pub(super) save_bounds: Cell<bool>,
    pub(super) pressed: Cell<Option<Control>>,
    pub(super) control: Cell<Option<Control>>,
    pub(super) drag: Cell<Option<Drag>>,
    raw_mouse: Cell<Option<RawMouseCapture>>,
}

#[derive(Clone, Copy)]
pub(super) struct Drag {
    start: POINT,
    bounds: RECT,
    resize: bool,
}

pub(super) struct ViewWindow<'a> {
    pub(super) hwnd: HWND,
    pub(super) input: &'a WindowInput,
}

impl<'a> ViewWindow<'a> {
    pub(super) unsafe fn create(
        input: &'a WindowInput,
        (x, y, width, height): (i32, i32, i32, i32),
        settings: &Settings,
    ) -> WinResult<Self> {
        let instance = GetModuleHandleW(None)?;
        let class = w!("AuralisNativeLyricWindow");
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        let mut style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if settings.is_top {
            style |= WS_EX_TOPMOST;
        }
        if settings.is_lock {
            style |= WS_EX_TRANSPARENT;
        }
        let hwnd = CreateWindowExW(
            style,
            class,
            w!("Auralis Desktop Lyrics"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        input.scale.set(window_scale(hwnd));
        input.locked.set(settings.is_lock);
        // 窗口过程通过 Cell 读取和更新输入状态，ViewWindow 持有该状态的借用。
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, (input as *const WindowInput) as isize);
        Ok(Self { hwnd, input })
    }

    pub(super) unsafe fn set_settings(&self, previous: &Settings, settings: &Settings) {
        if settings.is_top != previous.is_top {
            let insert = if settings.is_top {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let _ = SetWindowPos(
                self.hwnd,
                Some(insert),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        if settings.is_lock != previous.is_lock {
            self.input.locked.set(settings.is_lock);
            self.input.hovered.set(false);
            self.input.pressed.set(None);
            finish_drag(self.hwnd, self.input);
        }
    }
}

impl Drop for ViewWindow<'_> {
    fn drop(&mut self) {
        // HWND 与窗口过程借用的 WindowInput 均由当前线程持有。
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                finish_drag(self.hwnd, self.input);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// 还原窗口位置与尺寸。
///
/// 配置可能来自旧版 WebView 歌词窗：只有逻辑坐标与 `displayId`（`available_monitors()`
/// 的下标），没有 `scaleFactor`。有 `scaleFactor` 时按保存时的 DPI 反算物理坐标，再找
/// 包含该点的显示器；没有时先试旧配置的 `displayId`，最后退到主显示器。
pub(super) fn initial_bounds(app: &AppHandle, bounds: &Value) -> (i32, i32, i32, i32) {
    let size = |key: &str, default: i32, min: f32, max: f32| {
        bounds[key]
            .as_f64()
            .unwrap_or(default as f64)
            .clamp(min as f64, max as f64)
    };
    let width = size("width", DEFAULT_WIDTH, MIN_WIDTH, MAX_WIDTH);
    let height = size("height", DEFAULT_HEIGHT, MIN_HEIGHT, MAX_HEIGHT);
    let position = |scale: f64| {
        Some((
            (bounds["x"].as_f64()? * scale).round() as i32,
            (bounds["y"].as_f64()? * scale).round() as i32,
        ))
    };
    let saved_scale = bounds["scaleFactor"]
        .as_f64()
        .filter(|scale| (0.5..=8.0).contains(scale));
    let monitors = app.available_monitors().unwrap_or_default();
    let saved_monitor = bounds["displayId"]
        .as_u64()
        .and_then(|id| monitors.get(id as usize));
    let find_position = |monitor: &tauri::Monitor| {
        let (x, y) = position(saved_scale.unwrap_or_else(|| monitor.scale_factor()))?;
        let p = monitor.position();
        let s = monitor.size();
        (x >= p.x && x < p.x + s.width as i32 && y >= p.y && y < p.y + s.height as i32)
            .then_some((x, y))
    };
    let restored = saved_monitor
        .filter(|_| saved_scale.is_none())
        .and_then(|monitor| Some((monitor, find_position(monitor)?)))
        .or_else(|| {
            monitors
                .iter()
                .find_map(|monitor| Some((monitor, find_position(monitor)?)))
        });
    let primary = app.primary_monitor().ok().flatten();
    let (monitor, point) = match restored {
        Some((monitor, point)) => (Some(monitor), Some(point)),
        None => (
            saved_monitor
                .or(primary.as_ref())
                .or_else(|| monitors.first()),
            None,
        ),
    };
    let Some(monitor) = monitor else {
        return (80, 160, width.round() as i32, height.round() as i32);
    };
    let work = monitor.work_area();
    let scale = monitor.scale_factor();
    let width = ((width * scale).round() as i32).min(work.size.width as i32);
    let height = ((height * scale).round() as i32).min(work.size.height as i32);
    let right = work.position.x + work.size.width as i32 - width;
    let bottom = work.position.y + work.size.height as i32 - height;
    let (x, y) = point.unwrap_or((
        work.position.x + (80.0 * scale).round() as i32,
        work.position.y + (160.0 * scale).round() as i32,
    ));
    (
        x.clamp(work.position.x, right),
        y.clamp(work.position.y, bottom),
        width,
        height,
    )
}

pub(super) unsafe fn window_scale(hwnd: HWND) -> f32 {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let input = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowInput).as_ref();
        match message {
            WM_DESTROY => {
                if let Some(input) = input {
                    finish_drag(hwnd, input);
                }
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            _ => {}
        }
        let Some(input) = input else {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        };
        match message {
            WM_CLOSE => {
                input.closing.set(true);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                // 后台窗口在区域外松键时可能收不到 WM_LBUTTONUP；以消息携带的按键状态取消残留按下。
                if wparam.0 & MK_LBUTTON.0 as usize == 0 {
                    input.pressed.set(None);
                    finish_drag(hwnd, input);
                }
                if let Some(drag) = input.drag.get() {
                    let mut cursor = POINT::default();
                    if GetCursorPos(&mut cursor).is_ok() {
                        update_drag(hwnd, input, drag, cursor);
                    }
                }
                if !input.locked.get() && !input.hovered.replace(true) {
                    input.dirty.set(true);
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tracking);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                input.hovered.set(false);
                input.dirty.set(true);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                input.pressed.set(None);
                finish_drag(hwnd, input);
                let mut bounds = RECT::default();
                let mut cursor = mouse_point(lparam);
                if GetWindowRect(hwnd, &mut bounds).is_ok()
                    && ClientToScreen(hwnd, &mut cursor).as_bool()
                {
                    if let Some(control) = control_at(input, bounds, cursor) {
                        input.pressed.set(Some(control));
                        let _ = SetCapture(hwnd);
                    } else if !input.locked.get() {
                        // 异步按键查询受前台进程权限影响；拖动期间直接接收后台鼠标松键事件。
                        let capture = match RawMouseCapture::start(hwnd) {
                            Ok(capture) => capture,
                            Err(error) => {
                                eprintln!("[lyric] 后台鼠标输入注册失败: {error}");
                                return LRESULT(0);
                            }
                        };
                        input.raw_mouse.set(Some(capture));
                        input.drag.set(Some(Drag {
                            start: cursor,
                            bounds,
                            resize: over_resize_grip(bounds, cursor, input.scale.get()),
                        }));
                        let _ = SetCapture(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_INPUT => {
                if input.drag.get().is_some() {
                    if let Some(flags) = raw_mouse::button_flags(lparam) {
                        release_raw_drag(hwnd, input, flags);
                    }
                }
                // 前台 Raw Input 消息需要 DefWindowProc 完成系统资源清理。
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
            WM_LBUTTONUP => {
                let mut cursor = mouse_point(lparam);
                if ClientToScreen(hwnd, &mut cursor).as_bool() {
                    if let Some(drag) = input.drag.get() {
                        update_drag(hwnd, input, drag, cursor);
                    }
                    if let Some(pressed) = input.pressed.take() {
                        let mut bounds = RECT::default();
                        if GetWindowRect(hwnd, &mut bounds).is_ok()
                            && control_at(input, bounds, cursor) == Some(pressed)
                        {
                            input.control.set(Some(pressed));
                        }
                    }
                }
                input.pressed.set(None);
                finish_drag(hwnd, input);
                return LRESULT(0);
            }
            WM_CANCELMODE => {
                input.pressed.set(None);
                finish_drag(hwnd, input);
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                input.pressed.set(None);
                input.end_drag();
                return LRESULT(0);
            }
            WM_NCHITTEST if input.locked.get() => {
                let cursor = mouse_point(lparam);
                let mut bounds = RECT::default();
                if GetWindowRect(hwnd, &mut bounds).is_ok()
                    && control_at(input, bounds, cursor).is_some()
                {
                    return LRESULT(HTCLIENT as isize);
                }
                return LRESULT(HTTRANSPARENT as isize);
            }
            WM_SETCURSOR => {
                let mut bounds = RECT::default();
                let mut cursor = POINT::default();
                if GetWindowRect(hwnd, &mut bounds).is_ok() && GetCursorPos(&mut cursor).is_ok() {
                    let resizing = !input.locked.get()
                        && (input.drag.get().is_some_and(|drag| drag.resize)
                            || over_resize_grip(bounds, cursor, input.scale.get()));
                    let pointing = !resizing
                        && input.drag.get().is_none()
                        && control_at(input, bounds, cursor).is_some();
                    let id = if resizing {
                        IDC_SIZENWSE
                    } else if pointing {
                        IDC_HAND
                    } else {
                        return DefWindowProcW(hwnd, message, wparam, lparam);
                    };
                    if let Ok(handle) = LoadCursorW(None, id) {
                        let _ = SetCursor(Some(handle));
                        return LRESULT(1);
                    }
                }
            }
            WM_SIZE => {
                input.dirty.set(true);
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let dpi = ((wparam.0 as u32 >> 16) & 0xffff).max(1);
                input.scale.set(dpi as f32 / 96.0);
                input.dirty.set(true);
                let suggested = &*(lparam.0 as *const RECT);
                apply_bounds(hwnd, *suggested);
                if let Some(mut drag) = input.drag.get() {
                    let _ = GetCursorPos(&mut drag.start);
                    let _ = GetWindowRect(hwnd, &mut drag.bounds);
                    input.drag.set(Some(drag));
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                input.dirty.set(true);
                let _ = ValidateRect(Some(hwnd), None);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

fn mouse_point(value: LPARAM) -> POINT {
    POINT {
        x: (value.0 & 0xffff) as i16 as i32,
        y: ((value.0 >> 16) & 0xffff) as i16 as i32,
    }
}

fn control_left(width: f32) -> f32 {
    (width - Control::ALL.len() as f32 * (CONTROL_SIZE + CONTROL_GAP) + CONTROL_GAP) * 0.5
}

pub(super) fn control_center(width: f32, control: Control) -> f32 {
    control_left(width)
        + control as usize as f32 * (CONTROL_SIZE + CONTROL_GAP)
        + CONTROL_SIZE * 0.5
}

fn hit_control(x: f32, y: f32, width: f32) -> Option<Control> {
    let offset = x - control_left(width);
    if offset < 0.0 || !(CONTROL_TOP..CONTROL_HEIGHT).contains(&y) {
        return None;
    }
    let pitch = CONTROL_SIZE + CONTROL_GAP;
    let i = (offset / pitch) as usize;
    if offset % pitch < CONTROL_SIZE {
        Control::ALL.get(i).copied()
    } else {
        None
    }
}

fn control_at(input: &WindowInput, bounds: RECT, cursor: POINT) -> Option<Control> {
    let scale = input.scale.get();
    hit_control(
        (cursor.x - bounds.left) as f32 / scale,
        (cursor.y - bounds.top) as f32 / scale,
        (bounds.right - bounds.left) as f32 / scale,
    )
    .filter(|&index| {
        if input.locked.get() {
            index == Control::Lock
        } else {
            input.hovered.get()
        }
    })
}

fn over_resize_grip(bounds: RECT, cursor: POINT, scale: f32) -> bool {
    let grip = (22.0 * scale).round() as i32;
    ((bounds.right - grip)..bounds.right).contains(&cursor.x)
        && ((bounds.bottom - grip)..bounds.bottom).contains(&cursor.y)
}

unsafe fn apply_bounds(hwnd: HWND, bounds: RECT) {
    let _ = SetWindowPos(
        hwnd,
        None,
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe fn update_drag(hwnd: HWND, input: &WindowInput, drag: Drag, cursor: POINT) {
    let mut bounds = drag.bounds;
    let dx = cursor.x - drag.start.x;
    let dy = cursor.y - drag.start.y;
    if drag.resize {
        let scale = input.scale.get();
        let width = (bounds.right - bounds.left + dx).clamp(
            (MIN_WIDTH * scale).round() as i32,
            (MAX_WIDTH * scale).round() as i32,
        );
        let height = (bounds.bottom - bounds.top + dy).clamp(
            (MIN_HEIGHT * scale).round() as i32,
            (MAX_HEIGHT * scale).round() as i32,
        );
        bounds.right = bounds.left + width;
        bounds.bottom = bounds.top + height;
    } else {
        bounds.left += dx;
        bounds.right += dx;
        bounds.top += dy;
        bounds.bottom += dy;
    }
    let mut actual = RECT::default();
    if GetWindowRect(hwnd, &mut actual).is_ok() && actual != bounds {
        apply_bounds(hwnd, bounds);
    }
}

unsafe fn finish_drag(hwnd: HWND, input: &WindowInput) {
    input.end_drag();
    if GetCapture() == hwnd {
        let _ = ReleaseCapture();
    }
}

impl WindowInput {
    fn end_drag(&self) {
        drop(self.raw_mouse.take());
        if self.drag.take().is_some() {
            self.save_bounds.set(true);
            self.dirty.set(true);
        }
    }
}

pub(super) unsafe fn update_pointer(hwnd: HWND, input: &WindowInput) -> Option<Control> {
    let locked = input.locked.get();
    let dragging = input.drag.get().is_some();
    let mut cursor = POINT::default();
    let has_cursor =
        (locked || input.hovered.get() || dragging) && GetCursorPos(&mut cursor).is_ok();
    if let Some(drag) = input.drag.get() {
        if has_cursor {
            update_drag(hwnd, input, drag, cursor);
        }
    }
    let mut rect = RECT::default();
    let has_bounds = GetWindowRect(hwnd, &mut rect).is_ok();
    if locked && has_cursor && has_bounds {
        // 锁定时窗口对鼠标透明，收不到移动消息，只能靠轮询光标位置判断是否悬停。
        let inside = (rect.left..rect.right).contains(&cursor.x)
            && (rect.top..rect.bottom).contains(&cursor.y);
        if input.hovered.replace(inside) != inside {
            input.dirty.set(true);
        }
    }
    let control = if has_cursor && has_bounds && (locked || input.hovered.get()) {
        control_at(input, rect, cursor)
    } else {
        None
    };
    let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let desired = if locked && control.is_none() {
        current | WS_EX_TRANSPARENT.0
    } else {
        current & !WS_EX_TRANSPARENT.0
    };
    if current != desired {
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired as isize);
    }
    control.filter(|_| {
        input.drag.get().is_none()
            && input.pressed.get().is_none()
            && WindowFromPoint(cursor) == hwnd
    })
}

unsafe fn release_raw_drag(hwnd: HWND, input: &WindowInput, flags: u16) {
    let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
    if !raw_mouse::primary_button_up(flags, swapped) {
        return;
    }
    let Some(drag) = input.drag.get() else {
        return;
    };
    let mut cursor = POINT::default();
    if GetCursorPos(&mut cursor).is_ok() {
        update_drag(hwnd, input, drag, cursor);
    }
    finish_drag(hwnd, input);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };

    #[test]
    fn background_drag_survives_pointer_polling_and_stops_on_raw_release() {
        unsafe {
            let input = WindowInput::default();
            let window =
                ViewWindow::create(&input, (100, 100, 1200, 300), &Settings::default()).unwrap();
            let mut bounds = RECT::default();
            GetWindowRect(window.hwnd, &mut bounds).unwrap();
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor).unwrap();
            for resize in [false, true] {
                // 直接建立状态，不捕获鼠标或注册全局输入；仅移动隐藏测试窗口。
                input.drag.set(Some(Drag {
                    start: cursor,
                    bounds,
                    resize,
                }));
                input.save_bounds.set(false);
                update_pointer(window.hwnd, &input);
                assert!(input.drag.get().is_some());
                release_raw_drag(window.hwnd, &input, 0);
                assert!(input.drag.get().is_some());
                release_raw_drag(window.hwnd, &input, 0xffff);
                assert!(input.drag.get().is_none());
                assert!(input.save_bounds.take());

                let mut released = RECT::default();
                GetWindowRect(window.hwnd, &mut released).unwrap();
                update_pointer(window.hwnd, &input);
                let mut after_poll = RECT::default();
                GetWindowRect(window.hwnd, &mut after_poll).unwrap();
                assert_eq!(released, after_poll);
            }
        }
    }

    #[test]
    fn mouse_move_without_primary_button_cancels_drag_without_a_pressed_control() {
        unsafe {
            let input = WindowInput::default();
            let window =
                ViewWindow::create(&input, (100, 100, 1200, 300), &Settings::default()).unwrap();
            for message in [WM_MOUSEMOVE, WM_CANCELMODE, WM_CAPTURECHANGED] {
                input.drag.set(Some(Drag {
                    start: POINT::default(),
                    bounds: RECT::default(),
                    resize: false,
                }));
                assert!(input.pressed.get().is_none());
                SendMessageW(window.hwnd, message, None, None);
                assert!(input.drag.get().is_none());
                assert!(input.save_bounds.take());
            }
        }
    }

    #[test]
    fn button_release_survives_raw_input_before_queued_mouse_up() {
        unsafe {
            let input = WindowInput::default();
            // 隐藏窗口仅接收测试消息，不显示窗口、不捕获或移动鼠标。
            let window =
                ViewWindow::create(&input, (100, 100, 1200, 300), &Settings::default()).unwrap();
            input.hovered.set(true);
            let mut bounds = RECT::default();
            GetWindowRect(window.hwnd, &mut bounds).unwrap();
            let scale = input.scale.get();
            let width = (bounds.right - bounds.left) as f32 / scale;
            for control in Control::ALL {
                let x = (control_center(width, control) * scale).round() as i32;
                let y = ((CONTROL_TOP + CONTROL_SIZE * 0.5) * scale).round() as i32;
                input.pressed.set(Some(control));
                release_raw_drag(window.hwnd, &input, 0xffff);
                assert_eq!(input.pressed.get(), Some(control));
                let point = LPARAM(((y << 16) | x) as isize);
                SendMessageW(window.hwnd, WM_LBUTTONUP, None, Some(point));
                assert_eq!(input.control.take(), Some(control));
                SendMessageW(window.hwnd, WM_LBUTTONUP, None, Some(point));
                assert_eq!(input.control.take(), None);
            }

            input.pressed.set(Some(Control::Close));
            SendMessageW(window.hwnd, WM_LBUTTONUP, None, Some(LPARAM(0)));
            assert_eq!(input.control.take(), None);
            input.pressed.set(Some(Control::Close));
            SendMessageW(window.hwnd, WM_MOUSEMOVE, None, Some(LPARAM(0)));
            assert_eq!(input.pressed.get(), None);
            for message in [WM_CANCELMODE, WM_CAPTURECHANGED] {
                input.pressed.set(Some(Control::Close));
                SendMessageW(window.hwnd, message, None, None);
                assert_eq!(input.pressed.get(), None);
            }
        }
    }
    #[test]
    fn controls_only_accept_points_inside_the_button_rectangles() {
        assert_eq!(hit_control(195.0, 20.0, 800.0), Some(Control::FontSmaller));
        assert_eq!(hit_control(215.0, 20.0, 800.0), None);
        assert_eq!(hit_control(195.0, 80.0, 800.0), None);
        assert_eq!(hit_control(195.0, 0.0, 800.0), None);
        assert_eq!(hit_control(195.0, 42.0, 800.0), None);
        assert_eq!(hit_control(30.0, 20.0, 800.0), None);
    }

    #[test]
    fn locked_window_accepts_only_the_unlock_control_at_scaled_coordinates() {
        let input = WindowInput::default();
        input.scale.set(1.5);
        input.locked.set(true);
        let bounds = RECT {
            left: -1200,
            top: 50,
            right: 0,
            bottom: 350,
        };
        assert_eq!(
            control_at(&input, bounds, POINT { x: -337, y: 80 }),
            Some(Control::Lock)
        );
        assert_eq!(control_at(&input, bounds, POINT { x: -276, y: 80 }), None);
        input.locked.set(false);
        assert_eq!(control_at(&input, bounds, POINT { x: -337, y: 80 }), None);
        input.hovered.set(true);
        assert_eq!(
            control_at(&input, bounds, POINT { x: -276, y: 80 }),
            Some(Control::Close)
        );
    }

    #[test]
    fn native_window_mouse_messages_move_resize_and_close() {
        let _registration_lock = raw_mouse::REGISTRATION_TEST_LOCK.lock().unwrap();
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let input = WindowInput::default();
            let window =
                ViewWindow::create(&input, (100, 100, 1200, 300), &Settings::default()).unwrap();
            let hwnd = window.hwnd;
            let rect = || {
                let mut rect = RECT::default();
                GetWindowRect(hwnd, &mut rect).unwrap();
                rect
            };
            let mouse = |message, x: i32, y: i32| {
                let _ = SendMessageW(hwnd, message, None, Some(LPARAM(((y << 16) | x) as isize)));
            };

            let scale = input.scale.get();
            let mut initial = rect();
            initial.right = initial.left + (800.0 * scale).round() as i32;
            initial.bottom = initial.top + (200.0 * scale).round() as i32;
            apply_bounds(hwnd, initial);
            let (x, y) = ((250.0 * scale) as i32, (100.0 * scale) as i32);
            mouse(WM_LBUTTONDOWN, x, y);
            mouse(WM_LBUTTONUP, x + 75, y + 30);
            let moved = rect();
            assert_eq!(
                (moved.left, moved.top),
                (initial.left + 75, initial.top + 30)
            );
            assert!(input.save_bounds.take());

            let width = moved.right - moved.left;
            let height = moved.bottom - moved.top;
            mouse(WM_LBUTTONDOWN, width - 5, height - 5);
            mouse(WM_LBUTTONUP, width + 35, height + 30);
            let resized = rect();
            assert_eq!(
                (resized.right, resized.bottom),
                (moved.right + 40, moved.bottom + 35)
            );
            assert!(input.save_bounds.take());
            assert!(input.drag.get().is_none());

            let scale = input.scale.get();
            let x = (resized.right - resized.left) / 2 - (205.0 * scale) as i32;
            let y = (20.0 * scale) as i32;
            input.hovered.set(true);
            mouse(WM_LBUTTONDOWN, x, y);
            mouse(WM_LBUTTONUP, x, y);
            assert_eq!(input.control.take(), Some(Control::FontSmaller));
            assert_eq!(rect(), resized);

            let _ = SendMessageW(hwnd, WM_CLOSE, None, None);
            assert!(input.closing.get());
        }
    }
}
