//! 独立 Win32 分层窗口，使用软件 Direct2D 和 DirectWrite 绘制桌面歌词。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use windows::core::{w, Result as WinResult, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, D2DERR_RECREATE_TARGET, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
    SIZE, WAIT_FAILED, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use super::model::{self, Document, Line, Playback, Settings};

const DEFAULT_WIDTH: i32 = 800;
const DEFAULT_HEIGHT: i32 = 200;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const UNLOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);
const TOOLTIP_DELAY: Duration = Duration::from_millis(450);
const CONTROL_TOP: f32 = 8.0;
const CONTROL_SIZE: f32 = 34.0;
const CONTROL_GAP: f32 = 7.0;
const CONTROL_HEIGHT: f32 = CONTROL_TOP + CONTROL_SIZE;
const TOOLTIP_TOP: f32 = CONTROL_HEIGHT + 5.0;
const TOOLTIP_HEIGHT: f32 = 26.0;
const COLOR_CONTROL: usize = 6;
const TRANSLATION_CONTROL: usize = 7;
const DISPLAY_MODE_CONTROL: usize = 8;
const LOCK_CONTROL: usize = 9;
const CLOSE_CONTROL: usize = 10;
const CONTROL_COUNT: usize = CLOSE_CONTROL + 1;
const MIN_WIDTH: f32 = 600.0;
const MIN_HEIGHT: f32 = 120.0;
const MAX_WIDTH: f32 = 1600.0;
const MAX_HEIGHT: f32 = 800.0;

pub fn is_open(app: &AppHandle) -> bool {
    app.try_state::<NativeState>()
        .map(|state| state.is_open())
        .unwrap_or(false)
}

pub fn set_visibility(app: &AppHandle, open: Option<bool>) {
    let Some(state) = app.try_state::<NativeState>() else {
        return;
    };
    let Ok(mut window) = state.0.lock() else {
        return;
    };
    window.requested = open.unwrap_or(!window.requested);
    if let Some(sender) = &window.actions {
        sender.wake.signal();
    } else if window.requested {
        if let Err(error) = state.start(app, &mut window) {
            window.requested = false;
            eprintln!("[lyric] 原生歌词窗口线程启动失败: {error}");
            drop(window);
            super::notify_window_state(app);
        }
    } else {
        drop(window);
        super::notify_window_state(app);
    }
}

pub fn settings_changed(app: &AppHandle) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Settings);
    }
}

pub fn set_document(app: &AppHandle, doc: Document, song: Value) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Document(doc, song, None));
    }
}

pub fn on_song_changed(app: &AppHandle) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Song);
    }
}

pub fn on_playback_changed(app: &AppHandle, status: &Value) {
    if let Some(state) = app.try_state::<NativeState>() {
        if let Ok(mut window) = state.0.lock() {
            window.playback.apply(status);
            if let Some(sender) = &window.actions {
                sender.wake.signal();
            }
        }
    }
}

pub fn update_correction(app: &AppHandle) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Correction);
    }
}

fn request_document(app: &AppHandle, song: Value, generation: u64, sender: &ActionSender) {
    let sender = sender.clone();
    let app = app.clone();
    let failed = sender.clone();
    let _ = std::thread::Builder::new()
        .name("auralis-lyric-loader".into())
        .spawn(move || {
            let id = song
                .get("id")
                .and_then(|id| id.as_i64().or_else(|| id.as_str()?.parse::<i64>().ok()))
                .filter(|id| *id > 0);
            let loaded = song
                .get("lyric")
                .and_then(model::parse_embedded_document)
                .or_else(|| id.and_then(|id| load_cached_or_api(&app, id)))
                .or_else(|| id.is_none().then(Document::default));
            sender.send(match loaded {
                Some(document) => Action::Document(document, song, Some(generation)),
                None => Action::LoadFailed(generation),
            });
        })
        .inspect_err(|error| {
            eprintln!("[lyric] 歌词加载线程启动失败: {error}");
            failed.send(Action::LoadFailed(generation));
        });
}

fn load_cached_or_api(app: &AppHandle, id: i64) -> Option<Document> {
    let cached = crate::media::cache::get_cached_lyric(app, &json!([id]));
    let failed = |data: &Value| {
        data.get("code")
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 200)
    };
    let data = if cached.is_null() || failed(&cached) {
        let response =
            crate::api_server::request_blocking(app, "/lyric/new", json!({"id": id})).ok()?;
        if failed(&response) {
            return None;
        }
        let _ = crate::media::cache::cache_lyric(app, &json!([id, response.clone()]));
        response
    } else {
        cached
    };
    Some(model::parse_api_document(&data))
}

/// 保存逻辑坐标与当时的缩放比例。
///
/// `scaleFactor` 用于下次启动按保存时的 DPI 还原物理位置；
/// 旧版 WebView 歌词窗写入的 `displayId` 仍可读取，但新配置不再写入。
fn capture_bounds(hwnd: HWND) -> Option<Value> {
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

fn choose_color(hwnd: HWND, current_color: &str) -> Option<String> {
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

#[derive(Clone, Default)]
pub struct NativeState(Arc<Mutex<NativeStateInner>>);

#[derive(Default)]
struct NativeStateInner {
    requested: bool,
    visible: bool,
    actions: Option<ActionSender>,
    playback: Playback,
    bounds: Option<Value>,
}

impl NativeState {
    fn start(&self, app: &AppHandle, window: &mut NativeStateInner) -> Result<(), String> {
        let wake = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| e.to_string())?;
        let (send, receive) = mpsc::channel();
        let sender = ActionSender {
            actions: send,
            wake: Arc::new(WakeEvent(wake.0 as isize)),
        };
        let app = app.clone();
        let state = self.clone();
        let thread_sender = sender.clone();
        std::thread::Builder::new()
            .name("auralis-native-lyric".into())
            .spawn(move || {
                let result = unsafe { run(&app, &state, &thread_sender, receive) };
                if let Ok(mut window) = state.0.lock() {
                    window.visible = false;
                    window.actions = None;
                    if let Err(error) = result {
                        window.requested = false;
                        eprintln!("[lyric] 原生歌词窗口运行失败: {error}");
                    } else if window.requested {
                        // 旧窗口销毁期间收到的打开请求由下一次窗口启动处理。
                        if let Err(error) = state.start(&app, &mut window) {
                            window.requested = false;
                            eprintln!("[lyric] 原生歌词窗口线程启动失败: {error}");
                        }
                    }
                }
                super::notify_window_state(&app);
            })
            .map_err(|e| e.to_string())?;
        window.actions = Some(sender);
        Ok(())
    }

    fn is_open(&self) -> bool {
        self.0.lock().is_ok_and(|window| window.visible)
    }

    fn requested(&self) -> bool {
        self.0.lock().is_ok_and(|window| window.requested)
    }

    fn save_bounds(&self, app: &AppHandle, hwnd: HWND) {
        if let Some(bounds) = capture_bounds(hwnd) {
            if let Ok(mut window) = self.0.lock() {
                if window.bounds.as_ref() != Some(&bounds) {
                    window.bounds = Some(bounds.clone());
                    crate::save_native_config(app, super::BOUNDS_KEY, bounds);
                }
            }
        }
    }

    fn post(&self, action: Action) {
        if let Ok(s) = self.0.lock() {
            if let Some(sender) = &s.actions {
                sender.send(action);
            }
        }
    }
}

enum Action {
    Settings,
    Document(Document, Value, Option<u64>),
    LoadFailed(u64),
    Correction,
    Song,
}

#[derive(Clone)]
struct ActionSender {
    actions: mpsc::Sender<Action>,
    wake: Arc<WakeEvent>,
}

impl ActionSender {
    fn send(&self, action: Action) {
        if self.actions.send(action).is_ok() {
            self.wake.signal();
        }
    }
}

// HANDLE 可跨线程等待和发信号，由最后一个引用关闭。
struct WakeEvent(isize);
impl WakeEvent {
    fn handle(&self) -> HANDLE {
        HANDLE(self.0 as *mut _)
    }
    fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.handle());
        }
    }
}
impl Drop for WakeEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle());
        }
    }
}

struct ComApartment;
impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}
impl Dib {
    unsafe fn new(width: i32, height: i32) -> WinResult<Self> {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) => bitmap,
            Err(error) => {
                let _ = DeleteDC(dc);
                return Err(error);
            }
        };
        let previous = SelectObject(dc, bitmap.into());
        Ok(Self {
            dc,
            bitmap,
            previous,
        })
    }
}
impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct Surface {
    target: ID2D1DCRenderTarget,
    normal: ID2D1SolidColorBrush,
    highlight: ID2D1SolidColorBrush,
    secondary: ID2D1SolidColorBrush,
    chrome: ID2D1SolidColorBrush,
    shadow: ID2D1SolidColorBrush,
    dib: Dib,
    width: i32,
    height: i32,
}

struct Drawing(ID2D1DCRenderTarget, bool);
impl Drawing {
    unsafe fn begin(target: &ID2D1DCRenderTarget) -> Self {
        target.BeginDraw();
        Self(target.clone(), true)
    }
    unsafe fn finish(mut self) -> WinResult<()> {
        self.1 = false;
        self.0.EndDraw(None, None)
    }
}
impl Drop for Drawing {
    fn drop(&mut self) {
        if self.1 {
            unsafe {
                let _ = self.0.EndDraw(None, None);
            }
        }
    }
}
impl Surface {
    unsafe fn new(
        factory: &ID2D1Factory,
        width: i32,
        height: i32,
        scale: f32,
        settings: &Settings,
    ) -> WinResult<Self> {
        let dib = Dib::new(width, height)?;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            ..Default::default()
        };
        let target = factory.CreateDCRenderTarget(&properties)?;
        target.BindDC(
            dib.dc,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
        )?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = || target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None);
        let surface = Self {
            normal: brush()?,
            highlight: brush()?,
            secondary: brush()?,
            chrome: brush()?,
            shadow: brush()?,
            target,
            dib,
            width,
            height,
        };
        surface.update_colors(settings);
        Ok(surface)
    }
    unsafe fn update_colors(&self, settings: &Settings) {
        let shade = if settings.theme == "light" { 0.15 } else { 0.9 };
        let back = if settings.theme == "light" { 1.0 } else { 0.0 };
        let (r, g, b, a) =
            model::parse_color(&settings.highlight_color).unwrap_or((0.118, 0.843, 0.376, 1.0));
        self.normal.SetColor(&color(shade, shade, shade, 1.0));
        self.secondary.SetColor(&color(shade, shade, shade, 0.72));
        self.highlight.SetColor(&color(r, g, b, a));
        self.chrome.SetColor(&color(back, back, back, 0.7));
        self.shadow.SetColor(&color(back, back, back, 0.9));
    }
    unsafe fn present(&self, hwnd: HWND) -> WinResult<()> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            hwnd,
            None,
            None,
            Some(&SIZE {
                cx: self.width,
                cy: self.height,
            }),
            Some(self.dib.dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
}

struct WordRegion {
    rect: D2D_RECT_F,
    start: f64,
    duration: f64,
    right_to_left: bool,
}
struct Layout {
    text: IDWriteTextLayout,
    translation: Option<IDWriteTextLayout>,
    words: Vec<WordRegion>,
    metrics: DWRITE_TEXT_METRICS,
    translation_height: f32,
}

impl Layout {
    fn height(&self) -> f32 {
        self.metrics.height + self.translation_height
    }
}
struct View {
    app: AppHandle,
    doc: Document,
    song: Value,
    settings: Settings,
    playback: Playback,
    d2d: ID2D1Factory,
    write: IDWriteFactory,
    font: IDWriteTextFormat,
    translation_font: IDWriteTextFormat,
    control_font: IDWriteTextFormat,
    tooltip_font: IDWriteTextFormat,
    control_hover: ControlHover,
    tooltip: Option<ControlTooltip>,
    surface: Surface,
    layouts: BTreeMap<usize, Layout>,
    scale: f32,
    smooth_index: f32,
    document_generation: u64,
    retry_at: Option<Instant>,
    correction: f64,
    dirty: bool,
    status_file: Option<std::path::PathBuf>,
    last_status: Instant,
}

#[derive(Default)]
struct ControlHover {
    target: Option<(usize, Instant)>,
    visible: Option<usize>,
}

impl ControlHover {
    fn update(&mut self, control: Option<usize>, now: Instant) -> bool {
        if self.target.map(|(index, _)| index) != control {
            self.target = control.map(|index| (index, now + TOOLTIP_DELAY));
        }
        let visible = self
            .target
            .filter(|&(_, at)| now >= at)
            .map(|(index, _)| index);
        let changed = self.visible != visible;
        self.visible = visible;
        changed
    }

    fn deadline(&self) -> Option<Instant> {
        self.target
            .filter(|_| self.visible.is_none())
            .map(|(_, at)| at)
    }
}

struct ControlTooltip {
    label: &'static str,
    layout: IDWriteTextLayout,
    width: f32,
}

#[derive(Default)]
struct WindowInput {
    scale: Cell<f32>,
    locked: Cell<bool>,
    hovered: Cell<bool>,
    dirty: Cell<bool>,
    closing: Cell<bool>,
    save_bounds: Cell<bool>,
    pressed: Cell<Option<usize>>,
    control: Cell<Option<usize>>,
    drag: Cell<Option<Drag>>,
}

#[derive(Clone, Copy)]
struct Drag {
    start: POINT,
    bounds: RECT,
    resize: bool,
}

unsafe fn run(
    app: &AppHandle,
    state: &NativeState,
    sender: &ActionSender,
    action_rx: mpsc::Receiver<Action>,
) -> WinResult<()> {
    let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let _apartment = ComApartment;
    let config = app.state::<crate::AppState>().config_copy();
    let bounds = state.0.lock().ok().and_then(|window| window.bounds.clone());
    let bounds = initial_bounds(app, bounds.as_ref().unwrap_or(&config[super::BOUNDS_KEY]));
    let settings = Settings::from_config(&config);
    let input = WindowInput::default();
    let window = ViewWindow::create(&input, bounds, &settings)?;
    let hwnd = window.hwnd;
    let playback = state
        .0
        .lock()
        .map(|window| window.playback)
        .unwrap_or_default();
    let mut view = View::new(app.clone(), hwnd, settings, playback)?;
    if !state.requested() {
        return Ok(());
    }
    view.sync_song(sender);
    view.render(hwnd, &input)?;
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    if let Ok(mut window) = state.0.lock() {
        window.visible = true;
    }
    super::notify_window_state(app);

    let mut msg = MSG::default();
    let mut next_frame = Instant::now() + FRAME_INTERVAL;
    loop {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return Ok(());
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if input.closing.get() {
            if let Ok(mut window) = state.0.lock() {
                window.requested = false;
            }
            state.save_bounds(app, hwnd);
            return Ok(());
        }
        if !state.requested() {
            state.save_bounds(app, hwnd);
            return Ok(());
        }
        if let Ok(window) = state.0.lock() {
            let playback = window.playback;
            view.dirty |= view.playback.playing != playback.playing
                || (!playback.playing && view.playback.position != playback.position);
            view.playback = playback;
        }
        while let Ok(action) = action_rx.try_recv() {
            apply_action(&mut view, hwnd, &input, sender, action)?;
        }
        if let Some(control) = input.control.take() {
            if !input.locked.get() || control == LOCK_CONTROL {
                let hide_tooltip = view.control_hover.update(None, Instant::now());
                view.dirty |= hide_tooltip;
                if control == CLOSE_CONTROL {
                    super::close(app);
                } else {
                    if control == COLOR_CONTROL && hide_tooltip {
                        view.render(hwnd, &input)?;
                    }
                    view.activate_control(hwnd, control);
                }
            }
        }
        let now = Instant::now();
        if view.retry_at.is_some_and(|deadline| now >= deadline) {
            view.retry_at = None;
            request_document(app, view.song.clone(), view.document_generation, sender);
        }
        let control = update_pointer(hwnd, &input);
        view.dirty |= view.control_hover.update(control, now);
        if input.save_bounds.take() {
            state.save_bounds(app, hwnd);
        }
        let animate = view.playback.playing && !view.doc.lines.is_empty();
        if view.dirty || input.dirty.get() || (animate && now >= next_frame) {
            view.render(hwnd, &input)?;
            next_frame = now + FRAME_INTERVAL;
        }
        view.dump_status();

        let now = Instant::now();
        let mut deadline = view.retry_at;
        for next in [
            animate.then_some(next_frame),
            view.control_hover.deadline(),
            input.locked.get().then_some(now + UNLOCK_POLL_INTERVAL),
            input.drag.get().is_some().then_some(now + FRAME_INTERVAL),
            input
                .pressed
                .get()
                .is_some()
                .then_some(now + UNLOCK_POLL_INTERVAL),
            view.status_file
                .as_ref()
                .map(|_| view.last_status + Duration::from_millis(100)),
        ]
        .into_iter()
        .flatten()
        {
            deadline = Some(deadline.map_or(next, |previous| next.min(previous)));
        }
        let timeout = if view.dirty || input.dirty.get() {
            0
        } else {
            deadline.map_or(INFINITE, |deadline| {
                let delay = deadline.saturating_duration_since(now);
                delay.as_nanos().div_ceil(1_000_000) as u32
            })
        };
        if MsgWaitForMultipleObjectsEx(
            Some(&[sender.wake.handle()]),
            timeout,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        ) == WAIT_FAILED
        {
            return Err(windows::core::Error::from_thread());
        }
    }
}

struct ViewWindow<'a> {
    hwnd: HWND,
    _input: &'a WindowInput,
}

impl<'a> ViewWindow<'a> {
    unsafe fn create(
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
        Ok(Self {
            hwnd,
            _input: input,
        })
    }
}

impl Drop for ViewWindow<'_> {
    fn drop(&mut self) {
        // HWND 与窗口过程借用的 WindowInput 均由当前线程持有。
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe fn text_format(
    write: &IDWriteFactory,
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> WinResult<IDWriteTextFormat> {
    let font = write.CreateTextFormat(
        family,
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!("zh-cn"),
    )?;
    font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    Ok(font)
}

unsafe fn lyric_fonts(
    write: &IDWriteFactory,
    size: f32,
) -> WinResult<(IDWriteTextFormat, IDWriteTextFormat)> {
    Ok((
        text_format(
            write,
            w!("Microsoft YaHei UI"),
            size,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
        )?,
        text_format(
            write,
            w!("Microsoft YaHei UI"),
            size * 0.6,
            DWRITE_FONT_WEIGHT_NORMAL,
        )?,
    ))
}

impl View {
    unsafe fn new(
        app: AppHandle,
        hwnd: HWND,
        settings: Settings,
        playback: Playback,
    ) -> WinResult<Self> {
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect)?;
        let scale = window_scale(hwnd);
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let (font, translation_font) = lyric_fonts(&write, settings.font_size)?;
        let control_font = text_format(
            &write,
            w!("Segoe MDL2 Assets"),
            16.0,
            DWRITE_FONT_WEIGHT_NORMAL,
        )?;
        control_font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let tooltip_font = text_format(
            &write,
            w!("Microsoft YaHei UI"),
            12.0,
            DWRITE_FONT_WEIGHT_NORMAL,
        )?;
        tooltip_font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        tooltip_font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        tooltip_font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let surface = Surface::new(&d2d, rect.right, rect.bottom, scale, &settings)?;
        Ok(Self {
            app,
            doc: Document::default(),
            song: Value::Null,
            settings,
            playback,
            d2d,
            write,
            font,
            translation_font,
            control_font,
            tooltip_font,
            control_hover: ControlHover::default(),
            tooltip: None,
            surface,
            layouts: BTreeMap::new(),
            scale,
            smooth_index: 0.0,
            document_generation: 0,
            retry_at: None,
            correction: 0.0,
            dirty: true,
            status_file: std::env::var_os("AURALIS_LYRIC_STATUS_FILE").map(Into::into),
            last_status: Instant::now() - Duration::from_secs(1),
        })
    }

    fn load_correction(&mut self) {
        let key = self.song.get("id").map(model::song_key).unwrap_or_default();
        self.correction = self
            .app
            .state::<crate::AppState>()
            .config
            .lock()
            .ok()
            .and_then(|config| config[super::CORRECTION_KEY][&key].as_f64())
            .unwrap_or(0.0)
            .clamp(-10.0, 10.0);
    }
    fn sync_song(&mut self, sender: &ActionSender) {
        let song = current_song(&self.app);
        if same_song(&self.song, &song) {
            return;
        }
        self.song = song;
        self.doc = Document::default();
        self.layouts.clear();
        self.smooth_index = 0.0;
        self.retry_at = None;
        self.load_correction();
        self.document_generation = self.document_generation.wrapping_add(1);
        if self.song.get("id").is_some() {
            request_document(
                &self.app,
                self.song.clone(),
                self.document_generation,
                sender,
            );
        }
        self.dirty = true;
    }

    fn activate_control(&self, hwnd: HWND, control: usize) {
        if control == COLOR_CONTROL {
            if let Some(color) = choose_color(hwnd, &self.settings.highlight_color) {
                super::set_color(&self.app, color);
            }
            return;
        }
        if control == 3 {
            let app = self.app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                super::super::dispatch_action(&app, "togglePlay")
            });
            return;
        }
        match control {
            0 => super::adjust_font_size(&self.app, -2.0),
            1 => super::adjust_font_size(&self.app, 2.0),
            2 => super::super::dispatch_action(&self.app, "previoustrack"),
            4 => super::super::dispatch_action(&self.app, "nexttrack"),
            5 => super::cycle_theme(&self.app),
            TRANSLATION_CONTROL => super::toggle_translation(&self.app),
            DISPLAY_MODE_CONTROL => super::cycle_mode(&self.app),
            LOCK_CONTROL => super::toggle_lock(&self.app),
            _ => {}
        }
    }
    unsafe fn layout(&self, line: &Line, width: f32) -> WinResult<Layout> {
        let text: Vec<u16> = line.text.encode_utf16().collect();
        let font_size = self.settings.font_size;
        let layout = self
            .write
            .CreateTextLayout(&text, &self.font, width, font_size * 1.5)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            ..Default::default()
        };
        let ellipsis = self.write.CreateEllipsisTrimmingSign(&self.font)?;
        layout.SetTrimming(&trimming, &ellipsis)?;
        let translation = if self.settings.show_translation && !line.tr_text.is_empty() {
            let text: Vec<u16> = line.tr_text.encode_utf16().collect();
            let translation = self.write.CreateTextLayout(
                &text,
                &self.translation_font,
                width,
                font_size * 0.9,
            )?;
            let ellipsis = self
                .write
                .CreateEllipsisTrimmingSign(&self.translation_font)?;
            translation.SetTrimming(&trimming, &ellipsis)?;
            Some(translation)
        } else {
            None
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        let translation_height = if let Some(translation) = &translation {
            let mut metrics = DWRITE_TEXT_METRICS::default();
            translation.GetMetrics(&mut metrics)?;
            metrics.height + 3.0
        } else {
            0.0
        };
        let mut words = Vec::new();
        let mut bytes = 0;
        let mut utf16 = 0;
        for word in &line.words {
            if word.text.is_empty() {
                continue;
            }
            let Some(skip) = line.text[bytes..].find(&word.text) else {
                continue;
            };
            utf16 += line.text[bytes..bytes + skip].encode_utf16().count() as u32;
            bytes += skip + word.text.len();
            let offset = utf16;
            let len = word.text.encode_utf16().count() as u32;
            utf16 += len;
            let mut count = 0;
            let _ = layout.HitTestTextRange(offset, len, 0.0, 0.0, None, &mut count);
            let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
            if count == 0
                || layout
                    .HitTestTextRange(offset, len, 0.0, 0.0, Some(&mut hits), &mut count)
                    .is_err()
            {
                continue;
            }
            for hit in hits
                .into_iter()
                .take(count as usize)
                .filter(|hit| !hit.isTrimmed.as_bool())
            {
                words.push(WordRegion {
                    rect: D2D_RECT_F {
                        left: hit.left,
                        top: hit.top,
                        right: hit.left + hit.width,
                        bottom: hit.top + hit.height,
                    },
                    start: word.start_time,
                    duration: word.duration,
                    right_to_left: hit.bidiLevel % 2 != 0,
                });
            }
        }
        Ok(Layout {
            text: layout,
            translation,
            words,
            metrics,
            translation_height,
        })
    }
    unsafe fn render(&mut self, hwnd: HWND, input: &WindowInput) -> WinResult<()> {
        input.dirty.set(false);
        self.dirty = false;
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect)?;
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);
        let scale = input.scale.get();
        if width != self.surface.width || height != self.surface.height || scale != self.scale {
            self.surface = Surface::new(&self.d2d, width, height, scale, &self.settings)?;
            self.scale = scale;
            self.layouts.clear();
        }
        let hovered = input.hovered.get();
        self.update_tooltip_layout()?;
        let target = &self.surface.target;
        let drawing = Drawing::begin(target);
        // 未锁定时保留最小 alpha，使透明区域也能接收拖动和悬停消息。
        target.Clear(Some(&color(
            0.0,
            0.0,
            0.0,
            if hovered && !self.settings.is_lock {
                0.4
            } else if self.settings.is_lock {
                0.0
            } else {
                1.0 / 255.0
            },
        )));
        let now = (self.playback.current_time() + self.correction) * 1000.0;
        let logical_width = width as f32 / self.scale;
        let logical_height = height as f32 / self.scale;
        let content_top = if hovered && !self.settings.is_lock {
            CONTROL_HEIGHT + 4.0
        } else {
            0.0
        };
        let content_height = (logical_height - content_top).max(1.0);
        let line_spacing = (self.settings.font_size
            * if self.settings.show_translation {
                2.2
            } else {
                1.5
            })
        .max(48.0)
        .min(if self.settings.display_mode == "double" {
            content_height * 0.5
        } else {
            content_height
        });
        let count = self.doc.lines.len();
        if count > 0 {
            let current = self
                .doc
                .lines
                .partition_point(|line| line.start_time <= now)
                .saturating_sub(1)
                .min(count - 1);
            let delta = current as f32 - self.smooth_index;
            if delta.abs() > 2.0 || !self.playback.playing {
                self.smooth_index = current as f32;
            } else {
                self.smooth_index += delta * 0.24;
            }
            let visible: Vec<usize> = match self.settings.display_mode.as_str() {
                "single" => vec![current],
                "double" => ((current / 2 * 2)..(current / 2 * 2 + 2).min(count)).collect(),
                _ => (current.saturating_sub(3)..(current + 5).min(count)).collect(),
            };
            self.layouts.retain(|index, _| visible.contains(index));
            for index in &visible {
                if !self.layouts.contains_key(index) {
                    let layout =
                        self.layout(&self.doc.lines[*index], (logical_width - 40.0).max(1.0))?;
                    self.layouts.insert(*index, layout);
                }
            }
            for (slot, index) in visible.into_iter().enumerate() {
                let layout = &self.layouts[&index];
                let (slot_top, slot_height) = match self.settings.display_mode.as_str() {
                    "single" => (content_top, content_height),
                    "double" => (
                        content_top
                            + (content_height - line_spacing * 2.0) * 0.5
                            + slot as f32 * line_spacing,
                        line_spacing,
                    ),
                    _ => (
                        content_top
                            + (content_height - line_spacing) * 0.5
                            + (index as f32 - self.smooth_index) * line_spacing,
                        line_spacing,
                    ),
                };
                let top = slot_top.max(content_top);
                let bottom = (slot_top + slot_height).min(logical_height);
                if top >= bottom {
                    continue;
                }
                let y = slot_top + ((slot_height - layout.height()) * 0.5).max(0.0);
                let clip = D2D_RECT_F {
                    left: 0.0,
                    top,
                    right: logical_width,
                    bottom,
                };
                target.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                let opacity = if self.settings.display_mode == "scroll" {
                    (1.0 - (index as f32 - self.smooth_index).abs() * 0.22).max(0.16)
                } else if index != current && self.settings.display_mode == "double" {
                    0.55
                } else {
                    1.0
                };
                self.surface.normal.SetOpacity(opacity);
                self.surface.shadow.SetOpacity(opacity);
                self.surface.secondary.SetOpacity(opacity * 0.76);
                let origin = Vector2 { X: 20.0, Y: y };
                target.DrawTextLayout(
                    Vector2 {
                        X: origin.X + 1.0,
                        Y: origin.Y + 1.0,
                    },
                    &layout.text,
                    &self.surface.shadow,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                target.DrawTextLayout(
                    origin,
                    &layout.text,
                    &self.surface.normal,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                if index == current {
                    for word in &layout.words {
                        let progress =
                            ((now - word.start) / word.duration.max(1.0)).clamp(0.0, 1.0) as f32;
                        if progress <= 0.0 {
                            continue;
                        }
                        let width = (word.rect.right - word.rect.left) * progress;
                        let (left, right) = if word.right_to_left {
                            (word.rect.right - width, word.rect.right)
                        } else {
                            (word.rect.left, word.rect.left + width)
                        };
                        let clip = D2D_RECT_F {
                            left: origin.X + left,
                            top: origin.Y + word.rect.top,
                            right: origin.X + right,
                            bottom: origin.Y + word.rect.bottom,
                        };
                        target.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                        target.DrawTextLayout(
                            origin,
                            &layout.text,
                            &self.surface.highlight,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                        target.PopAxisAlignedClip();
                    }
                    if layout.words.is_empty() {
                        let line = &self.doc.lines[index];
                        let progress = ((now - line.start_time) / line.duration.max(1.0))
                            .clamp(0.0, 1.0) as f32;
                        if progress > 0.0 {
                            let metrics = &layout.metrics;
                            let clip = D2D_RECT_F {
                                left: origin.X + metrics.left,
                                top: origin.Y + metrics.top,
                                right: origin.X + metrics.left + metrics.width * progress,
                                bottom: origin.Y + metrics.top + metrics.height,
                            };
                            target.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                            target.DrawTextLayout(
                                origin,
                                &layout.text,
                                &self.surface.highlight,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                            target.PopAxisAlignedClip();
                        }
                    }
                }
                if let Some(translation) = &layout.translation {
                    target.DrawTextLayout(
                        Vector2 {
                            X: 20.0,
                            Y: y + layout.metrics.height + 3.0,
                        },
                        translation,
                        &self.surface.secondary,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
                target.PopAxisAlignedClip();
            }
        } else {
            self.surface.normal.SetOpacity(1.0);
            let empty: Vec<u16> = if self.song.is_null() {
                "暂无播放"
            } else {
                "暂无歌词"
            }
            .encode_utf16()
            .collect();
            let layout =
                self.write
                    .CreateTextLayout(&empty, &self.font, logical_width, content_height)?;
            layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            target.DrawTextLayout(
                Vector2 {
                    X: 0.0,
                    Y: content_top,
                },
                &layout,
                &self.surface.normal,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        if hovered || self.settings.is_lock {
            self.surface.normal.SetOpacity(1.0);
            self.surface.secondary.SetOpacity(0.76);
            self.draw_controls(target, logical_width);
        }
        if hovered && !self.settings.is_lock {
            let right = logical_width - 5.0;
            let bottom = logical_height - 5.0;
            for offset in [5.0, 10.0, 15.0] {
                target.DrawLine(
                    Vector2 {
                        X: right - offset,
                        Y: bottom,
                    },
                    Vector2 {
                        X: right,
                        Y: bottom - offset,
                    },
                    &self.surface.secondary,
                    1.0,
                    None,
                );
            }
        }
        self.draw_tooltip(target, logical_width, logical_height);
        if let Err(error) = drawing.finish() {
            if error.code() != D2DERR_RECREATE_TARGET {
                return Err(error);
            }
            self.surface = Surface::new(&self.d2d, width, height, self.scale, &self.settings)?;
            self.dirty = true;
            return Ok(());
        }
        self.surface.present(hwnd)?;
        Ok(())
    }
    unsafe fn draw_controls(&self, target: &ID2D1DCRenderTarget, width: f32) {
        // Segoe MDL2 Assets 图标，显示模式按当前歌词行数绘制。
        let glyphs: [Option<u16>; CONTROL_COUNT] = [
            Some(0xe738), // Remove
            Some(0xe710), // Add
            Some(0xe892), // Previous
            Some(if self.playback.playing {
                0xe769
            } else {
                0xe768
            }),
            Some(0xe893), // Next
            Some(if self.settings.theme == "light" {
                0xe706
            } else {
                0xe708
            }),
            Some(0xe790), // Color
            Some(0xe7f0), // CC
            None,
            Some(if self.settings.is_lock {
                0xe72e
            } else {
                0xe785
            }),
            Some(0xe711), // Cancel
        ];
        for (index, glyph) in glyphs.into_iter().enumerate() {
            if self.settings.is_lock && index != LOCK_CONTROL {
                continue;
            }
            let center = control_center(width, index);
            let rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: center - CONTROL_SIZE * 0.5,
                    top: CONTROL_TOP,
                    right: center + CONTROL_SIZE * 0.5,
                    bottom: CONTROL_HEIGHT,
                },
                radiusX: 6.0,
                radiusY: 6.0,
            };
            target.FillRoundedRectangle(&rect, &self.surface.chrome);
            if let Some(glyph) = glyph {
                target.DrawText(
                    &[glyph],
                    &self.control_font,
                    &rect.rect,
                    &self.surface.normal,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            } else {
                self.draw_display_mode_icon(target, center);
            }
        }
    }

    unsafe fn draw_display_mode_icon(&self, target: &ID2D1DCRenderTarget, center: f32) {
        let count = match self.settings.display_mode.as_str() {
            "single" => 1,
            "double" => 2,
            _ => 3,
        };
        let top = CONTROL_TOP + CONTROL_SIZE * 0.5 - (count - 1) as f32 * 2.5;
        for line in 0..count {
            let y = top + line as f32 * 5.0;
            let half_width = if count == 3 && line != 1 { 5.0 } else { 7.0 };
            target.DrawLine(
                Vector2 {
                    X: center - half_width,
                    Y: y,
                },
                Vector2 {
                    X: center + half_width,
                    Y: y,
                },
                &self.surface.normal,
                1.4,
                None,
            );
        }
    }

    fn tooltip_label(&self, control: usize) -> &'static str {
        match control {
            0 => "减小字号",
            1 => "增大字号",
            2 => "上一首",
            3 if self.playback.playing => "暂停",
            3 => "播放",
            4 => "下一首",
            5 if self.settings.theme == "light" => "切换为深色主题",
            5 => "切换为浅色主题",
            COLOR_CONTROL => "选择歌词高亮颜色",
            TRANSLATION_CONTROL if self.settings.show_translation => "隐藏译文",
            TRANSLATION_CONTROL => "显示译文",
            DISPLAY_MODE_CONTROL => match self.settings.display_mode.as_str() {
                "single" => "单行模式 · 切换为双行",
                "double" => "双行模式 · 切换为滚动",
                _ => "滚动模式 · 切换为单行",
            },
            LOCK_CONTROL if self.settings.is_lock => "解锁桌面歌词",
            LOCK_CONTROL => "锁定桌面歌词",
            CLOSE_CONTROL => "关闭桌面歌词",
            _ => "",
        }
    }

    unsafe fn update_tooltip_layout(&mut self) -> WinResult<()> {
        let Some(control) = self.control_hover.visible else {
            return Ok(());
        };
        let label = self.tooltip_label(control);
        if self
            .tooltip
            .as_ref()
            .is_some_and(|tooltip| tooltip.label == label)
        {
            return Ok(());
        }
        let text: Vec<u16> = label.encode_utf16().collect();
        let layout =
            self.write
                .CreateTextLayout(&text, &self.tooltip_font, 240.0, TOOLTIP_HEIGHT)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        self.tooltip = Some(ControlTooltip {
            label,
            layout,
            width: metrics.width.ceil(),
        });
        Ok(())
    }

    unsafe fn draw_tooltip(&self, target: &ID2D1DCRenderTarget, width: f32, height: f32) {
        let (Some(control), Some(tooltip)) = (self.control_hover.visible, self.tooltip.as_ref())
        else {
            return;
        };
        let bottom = TOOLTIP_TOP + TOOLTIP_HEIGHT;
        let tip_width = tooltip.width + 16.0;
        if bottom > height || tip_width > width {
            return;
        }
        let left = (control_center(width, control) - tip_width * 0.5).clamp(0.0, width - tip_width);
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top: TOOLTIP_TOP,
                right: left + tip_width,
                bottom,
            },
            radiusX: 5.0,
            radiusY: 5.0,
        };
        self.surface.shadow.SetOpacity(1.0);
        target.FillRoundedRectangle(&rect, &self.surface.shadow);
        target.DrawTextLayout(
            Vector2 {
                X: left + 8.0,
                Y: TOOLTIP_TOP,
            },
            &tooltip.layout,
            &self.surface.normal,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
    fn dump_status(&mut self) {
        let Some(path) = &self.status_file else {
            return;
        };
        if self.last_status.elapsed() < Duration::from_millis(100) {
            return;
        }
        self.last_status = Instant::now();
        let time = self.playback.current_time();
        let index = self
            .doc
            .lines
            .partition_point(|line| line.start_time <= (time + self.correction) * 1000.0)
            .saturating_sub(1);
        let line = self.doc.lines.get(index);
        let status = json!({"song":self.song,"positionSecs":time,"playing":self.playback.playing,
            "lineCount":self.doc.lines.len(),"index":index,"text":line.map(|line| &line.text),
            "wordCount":line.map_or(0, |line| line.words.len()),
            "translation":line.map(|line| &line.tr_text),"settings":self.settings,"correction":self.correction});
        if let Ok(bytes) = serde_json::to_vec(&status) {
            let _ = std::fs::write(path, bytes);
        }
    }
}

/// 还原窗口位置与尺寸。
///
/// 配置可能来自旧版 WebView 歌词窗：只有逻辑坐标与 `displayId`（`available_monitors()`
/// 的下标），没有 `scaleFactor`。有 `scaleFactor` 时按保存时的 DPI 反算物理坐标，再找
/// 包含该点的显示器；没有时先试旧配置的 `displayId`，最后退到主显示器。
fn initial_bounds(app: &AppHandle, bounds: &Value) -> (i32, i32, i32, i32) {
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

unsafe fn window_scale(hwnd: HWND) -> f32 {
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
            WM_CLOSE if input.is_some() => {
                if let Some(input) = input {
                    input.closing.set(true);
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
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
            WM_MOUSEMOVE => {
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
                let mut bounds = RECT::default();
                let mut cursor = mouse_point(lparam);
                if GetWindowRect(hwnd, &mut bounds).is_ok()
                    && ClientToScreen(hwnd, &mut cursor).as_bool()
                {
                    if let Some(control) = control_at(input, bounds, cursor) {
                        input.pressed.set(Some(control));
                        let _ = SetCapture(hwnd);
                    } else if !input.locked.get() {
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
            WM_SETCURSOR if !input.locked.get() => {
                let mut bounds = RECT::default();
                let mut cursor = POINT::default();
                if input.drag.get().is_some_and(|drag| drag.resize)
                    || (GetWindowRect(hwnd, &mut bounds).is_ok()
                        && GetCursorPos(&mut cursor).is_ok()
                        && over_resize_grip(bounds, cursor, input.scale.get()))
                {
                    if let Ok(cursor) = LoadCursorW(None, IDC_SIZENWSE) {
                        let _ = SetCursor(Some(cursor));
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

fn current_song(app: &AppHandle) -> Value {
    app.state::<crate::AppState>()
        .now_playing
        .lock()
        .ok()
        .and_then(|song| song.clone())
        .unwrap_or(Value::Null)
}

fn same_song(first: &Value, second: &Value) -> bool {
    first.get("id").map(model::song_key) == second.get("id").map(model::song_key)
}

fn control_left(width: f32) -> f32 {
    (width - CONTROL_COUNT as f32 * (CONTROL_SIZE + CONTROL_GAP) + CONTROL_GAP) * 0.5
}

fn control_center(width: f32, index: usize) -> f32 {
    control_left(width) + index as f32 * (CONTROL_SIZE + CONTROL_GAP) + CONTROL_SIZE * 0.5
}

fn hit_control(x: f32, y: f32, width: f32) -> Option<usize> {
    let offset = x - control_left(width);
    if offset < 0.0 || !(CONTROL_TOP..CONTROL_HEIGHT).contains(&y) {
        return None;
    }
    let pitch = CONTROL_SIZE + CONTROL_GAP;
    let i = (offset / pitch) as usize;
    (i < CONTROL_COUNT && offset % pitch < CONTROL_SIZE).then_some(i)
}

fn control_at(input: &WindowInput, bounds: RECT, cursor: POINT) -> Option<usize> {
    let scale = input.scale.get();
    hit_control(
        (cursor.x - bounds.left) as f32 / scale,
        (cursor.y - bounds.top) as f32 / scale,
        (bounds.right - bounds.left) as f32 / scale,
    )
    .filter(|&index| {
        if input.locked.get() {
            index == LOCK_CONTROL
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
        if self.drag.take().is_some() {
            self.save_bounds.set(true);
            self.dirty.set(true);
        }
    }
}

unsafe fn update_pointer(hwnd: HWND, input: &WindowInput) -> Option<usize> {
    let locked = input.locked.get();
    let dragging = input.drag.get().is_some();
    let mut cursor = POINT::default();
    let has_cursor =
        (locked || input.hovered.get() || dragging) && GetCursorPos(&mut cursor).is_ok();
    if dragging || input.pressed.get().is_some() {
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 {
            // 非激活窗口失去鼠标捕获时，松键消息可能被其他窗口接收。
            input.pressed.set(None);
            finish_drag(hwnd, input);
        } else if has_cursor {
            if let Some(drag) = input.drag.get() {
                update_drag(hwnd, input, drag, cursor);
            }
        }
    }
    let mut rect = RECT::default();
    let control = if has_cursor
        && (locked || input.hovered.get())
        && GetWindowRect(hwnd, &mut rect).is_ok()
    {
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

fn apply_action(
    view: &mut View,
    hwnd: HWND,
    input: &WindowInput,
    sender: &ActionSender,
    action: Action,
) -> WinResult<()> {
    unsafe {
        match action {
            Action::Settings => {
                let settings = super::read_settings(&view.app);
                if settings == view.settings {
                    return Ok(());
                }
                if settings.font_size != view.settings.font_size {
                    (view.font, view.translation_font) =
                        lyric_fonts(&view.write, settings.font_size)?;
                }
                if settings.is_top != view.settings.is_top {
                    let insert = if settings.is_top {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    };
                    let _ = SetWindowPos(
                        hwnd,
                        Some(insert),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                if settings.is_lock != view.settings.is_lock {
                    input.locked.set(settings.is_lock);
                    input.hovered.set(false);
                    input.pressed.set(None);
                    finish_drag(hwnd, input);
                }
                view.surface.update_colors(&settings);
                view.settings = settings;
                view.layouts.clear();
                view.dirty = true;
            }
            Action::Document(doc, song, generation) => {
                view.sync_song(sender);
                if !model::accepts_document(&view.song, &song, view.document_generation, generation)
                {
                    return Ok(());
                }
                if generation.is_none() {
                    view.document_generation = view.document_generation.wrapping_add(1);
                }
                view.doc = doc;
                view.retry_at = None;
                view.layouts.clear();
                view.dirty = true;
            }
            Action::Correction => {
                view.load_correction();
                view.dirty = true;
            }
            Action::LoadFailed(generation) => {
                if generation == view.document_generation {
                    view.retry_at = Some(Instant::now() + Duration::from_secs(5));
                }
            }
            Action::Song => view.sync_song(sender),
        }
    }
    Ok(())
}
fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_waits_on_each_button_and_hides_when_pointer_leaves() {
        let mut hover = ControlHover::default();
        let now = Instant::now();
        assert!(!hover.update(Some(COLOR_CONTROL), now));
        assert_eq!(hover.deadline(), Some(now + TOOLTIP_DELAY));
        assert!(!hover.update(Some(COLOR_CONTROL), now + TOOLTIP_DELAY / 2));
        assert!(hover.update(Some(COLOR_CONTROL), now + TOOLTIP_DELAY));
        assert_eq!(hover.visible, Some(COLOR_CONTROL));
        assert_eq!(hover.deadline(), None);

        let moved = now + TOOLTIP_DELAY;
        assert!(hover.update(Some(LOCK_CONTROL), moved));
        assert_eq!(hover.visible, None);
        assert_eq!(hover.deadline(), Some(moved + TOOLTIP_DELAY));
        assert!(hover.update(Some(LOCK_CONTROL), moved + TOOLTIP_DELAY));
        assert!(hover.update(None, moved + TOOLTIP_DELAY));
        assert_eq!(hover.deadline(), None);
    }

    #[test]
    fn controls_only_accept_points_inside_the_button_rectangles() {
        assert_eq!(hit_control(195.0, 20.0, 800.0), Some(0));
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
            Some(LOCK_CONTROL)
        );
        assert_eq!(control_at(&input, bounds, POINT { x: -276, y: 80 }), None);
        input.locked.set(false);
        assert_eq!(control_at(&input, bounds, POINT { x: -337, y: 80 }), None);
        input.hovered.set(true);
        assert_eq!(
            control_at(&input, bounds, POINT { x: -276, y: 80 }),
            Some(CLOSE_CONTROL)
        );
    }

    #[test]
    fn native_window_mouse_messages_move_resize_and_close() {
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
            assert_eq!(input.control.take(), Some(0));
            assert_eq!(rect(), resized);

            let _ = SendMessageW(hwnd, WM_CLOSE, None, None);
            assert!(input.closing.get());
        }
    }

    #[test]
    fn native_surface_draws_word_highlighting_control_icons_and_lock_tooltip() {
        let app = tauri::Builder::default()
            .any_thread()
            .build(tauri::generate_context!())
            .unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let _apartment = ComApartment;
            let settings = Settings {
                is_lock: true,
                ..Settings::default()
            };
            let input = WindowInput::default();
            let window = ViewWindow::create(&input, (100, 100, 1200, 300), &settings).unwrap();
            let mut view = View::new(
                app.handle().clone(),
                window.hwnd,
                settings,
                Playback::default(),
            )
            .unwrap();
            view.doc = model::parse_api_document(&json!({
                "yrc":{"lyric":"[0,2000](0,500,0)歌词 (1000,500,0)测试"},
                "tlyric":{"lyric":"[00:00.00]Translation"}
            }));
            view.playback
                .apply(&json!({"paused": true, "positionSecs": 0.75}));
            view.render(window.hwnd, &input).unwrap();
            assert_eq!(view.layouts[&0].words.len(), 2);
            assert!(view.layouts[&0].translation.is_some());

            let pixels = surface_pixels(&view.surface);
            assert_eq!(pixels[0][3], 0);
            assert!(pixels
                .iter()
                .any(|[b, g, r, a]| *a > 180 && *g > 170 && *r < 60 && *b < 120));

            let now = Instant::now();
            view.control_hover.update(Some(LOCK_CONTROL), now);
            view.control_hover
                .update(Some(LOCK_CONTROL), now + TOOLTIP_DELAY);
            view.render(window.hwnd, &input).unwrap();
            assert_eq!(view.tooltip.as_ref().unwrap().label, "解锁桌面歌词");
            let width = view.surface.width as usize;
            let center = (control_center(width as f32 / view.scale, LOCK_CONTROL) * view.scale)
                .round() as usize;
            let y = ((TOOLTIP_TOP + 4.0) * view.scale).round() as usize;
            let tip_pixel = surface_pixels(&view.surface)[y * width + center];
            assert!(tip_pixel[3] > 200);

            view.control_hover.update(None, now + TOOLTIP_DELAY);
            view.render(window.hwnd, &input).unwrap();
            assert_eq!(surface_pixels(&view.surface)[y * width + center][3], 0);

            view.settings.is_lock = false;
            input.locked.set(false);
            input.hovered.set(true);
            view.settings.display_mode = "double".into();
            view.render(window.hwnd, &input).unwrap();
            let pixels = surface_pixels(&view.surface);
            let y = ((CONTROL_TOP + CONTROL_SIZE * 0.5) * view.scale).round() as usize;
            let radius = (10.0 * view.scale).ceil() as usize;
            for control in [
                COLOR_CONTROL,
                TRANSLATION_CONTROL,
                DISPLAY_MODE_CONTROL,
                LOCK_CONTROL,
            ] {
                let center = (control_center(width as f32 / view.scale, control) * view.scale)
                    .round() as usize;
                assert!(
                    (y - radius..y + radius).any(|row| {
                        pixels[row * width + center - radius..row * width + center + radius]
                            .iter()
                            .any(|[b, g, r, _]| *b > 100 && *g > 100 && *r > 100)
                    }),
                    "按钮 {control} 未绘制图标"
                );
            }
            assert_eq!(
                view.tooltip_label(DISPLAY_MODE_CONTROL),
                "双行模式 · 切换为滚动"
            );
            assert_eq!(view.tooltip_label(TRANSLATION_CONTROL), "隐藏译文");
            view.settings.show_translation = false;
            assert_eq!(view.tooltip_label(TRANSLATION_CONTROL), "显示译文");
        }
    }

    unsafe fn surface_pixels(surface: &Surface) -> &[[u8; 4]] {
        let mut bitmap = DIBSECTION::default();
        let size = std::mem::size_of::<DIBSECTION>() as i32;
        assert_eq!(
            GetObjectW(
                surface.dib.bitmap.into(),
                size,
                Some((&mut bitmap as *mut DIBSECTION).cast())
            ),
            size
        );
        let _ = GdiFlush();
        let bits = bitmap.dsBm.bmBits.cast::<[u8; 4]>();
        assert!(!bits.is_null());
        // 像素缓冲区由当前表面持有，EndDraw 完成后读取。
        std::slice::from_raw_parts(bits, (surface.width * surface.height) as usize)
    }
}
