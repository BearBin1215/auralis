//! 独立 Win32 分层窗口，使用软件 Direct2D 和 DirectWrite 绘制桌面歌词。

use std::collections::BTreeMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use windows::core::{w, Result as WinResult};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, D2DERR_RECREATE_TARGET, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
    SIZE, WAIT_OBJECT_0, WPARAM,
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
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimerEx, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    TIMER_ALL_ACCESS,
};
use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use super::{model, Document, Line, Settings};
use model::Playback;

const DEFAULT_WIDTH: i32 = 800;
const DEFAULT_HEIGHT: i32 = 200;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const CONTROL_HEIGHT: f32 = 42.0;

pub fn is_open(app: &AppHandle) -> bool {
    app.try_state::<NativeState>()
        .map(|state| state.is_open())
        .unwrap_or(false)
}

pub fn open(app: &AppHandle) -> Result<(), String> {
    if app.try_state::<NativeState>().is_none() {
        let _ = app.manage(NativeState::default());
    }
    let state = app
        .try_state::<NativeState>()
        .ok_or("原生歌词窗口状态未初始化")?
        .inner()
        .clone();
    if state.is_open() {
        state.post(Action::Show);
        return Ok(());
    }
    if !state.begin_open() {
        return Ok(());
    }
    let (action_tx, action_rx) = mpsc::channel();
    state.set_action_sender(Some(action_tx));
    let app = app.clone();
    let state_for_thread = state.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = std::thread::Builder::new()
        .name("auralis-native-lyric".into())
        .spawn(move || {
            let result = unsafe { run(app, state_for_thread, action_rx, tx.clone()) };
            if let Err(error) = result {
                let _ = tx.send(Err(error.to_string()));
            }
        });
    match handle {
        Ok(_handle) => {}
        Err(error) => {
            state.set_hwnd(None);
            return Err(error.to_string());
        }
    }
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            state.post(Action::Close);
            Err("等待原生歌词窗口启动超时".into())
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            state.set_hwnd(None);
            Err("原生歌词窗口线程意外退出".into())
        }
    }
}

pub fn close(app: &AppHandle) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Close);
    }
}

pub fn update_settings(app: &AppHandle, settings: Settings) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Settings(settings));
    }
}

pub fn set_document(app: &AppHandle, doc: Document, song: Value) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Document(doc, song, None));
    }
}

pub fn on_song_changed(app: &AppHandle, song: Value) {
    if let Some(state) = app.try_state::<NativeState>() {
        if state.hwnd().is_some() {
            state.post(Action::Song(song));
        }
    }
}

pub fn on_playback_changed(app: &AppHandle, status: Value) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Playback(status));
    }
}

pub fn update_correction(app: &AppHandle, key: String, correction: f64) {
    if let Some(state) = app.try_state::<NativeState>() {
        state.post(Action::Correction(key, correction));
    }
}

fn request_document(app: &AppHandle, song: Value, generation: u64) {
    let Some(sender) = app
        .try_state::<NativeState>()
        .and_then(|state| state.0.lock().ok()?.actions.clone())
    else {
        return;
    };
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("auralis-lyric-loader".into())
        .spawn(move || {
            let id = song
                .get("id")
                .and_then(|id| id.as_i64().or_else(|| id.as_str()?.parse::<i64>().ok()))
                .filter(|id| *id > 0);
            let loaded = song
                .get("lyric")
                .and_then(|lyric| model::parse_host_payload(lyric).map(|(document, _)| document))
                .or_else(|| id.and_then(|id| load_cached_or_api(&app, id)))
                .or_else(|| id.is_none().then(Document::default));
            {
                let current = app
                    .state::<crate::AppState>()
                    .now_playing
                    .lock()
                    .ok()
                    .and_then(|slot| slot.clone());
                if current
                    .as_ref()
                    .and_then(|current| current.get("id"))
                    .map(model::song_key)
                    != song.get("id").map(model::song_key)
                {
                    return;
                }
                let action = match loaded {
                    Some(document) => Action::Document(document, song, Some(generation)),
                    None => Action::LoadFailed(generation),
                };
                let _ = sender.send(action);
            }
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

pub fn capture_bounds(app: &AppHandle) -> Option<Value> {
    let state = app.try_state::<NativeState>()?;
    let hwnd = state.hwnd()?;
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut dpi_x = 96;
        let mut dpi_y = 96;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = dpi_x.max(1) as f64 / 96.0;
        Some(json!({
            "x": rect.left as f64 / scale,
            "y": rect.top as f64 / scale,
            "width": (rect.right - rect.left) as f64 / scale,
            "height": (rect.bottom - rect.top) as f64 / scale,
            "displayId": 0,
            "scaleFactor": scale,
        }))
    }
}

pub fn choose_color(app: &AppHandle) -> Option<String> {
    let mut custom = [COLORREF(0); 16];
    let mut color = COLORREF(0x60d71e);
    let mut dialog = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: app
            .try_state::<NativeState>()
            .and_then(|state| state.hwnd())
            .unwrap_or_default(),
        rgbResult: color,
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    unsafe {
        if !ChooseColorW(&mut dialog).as_bool() {
            return None;
        }
        color = dialog.rgbResult;
    }
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        color.0 & 0xff,
        (color.0 >> 8) & 0xff,
        (color.0 >> 16) & 0xff
    ))
}

#[derive(Clone)]
pub struct NativeState(Arc<Mutex<NativeStateInner>>);
struct NativeStateInner {
    hwnd: Option<isize>,
    alive: bool,
    opening: bool,
    actions: Option<mpsc::Sender<Action>>,
}
impl Default for NativeState {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(NativeStateInner {
            hwnd: None,
            alive: false,
            opening: false,
            actions: None,
        })))
    }
}
impl NativeState {
    fn begin_open(&self) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        if state.alive || state.opening {
            return false;
        }
        state.opening = true;
        true
    }
    fn is_open(&self) -> bool {
        self.0.lock().map(|s| s.alive).unwrap_or(false)
    }
    fn hwnd(&self) -> Option<HWND> {
        self.0.lock().ok()?.hwnd.map(|hwnd| HWND(hwnd as *mut _))
    }
    fn set_hwnd(&self, hwnd: Option<HWND>) {
        if let Ok(mut s) = self.0.lock() {
            s.hwnd = hwnd.map(|hwnd| hwnd.0 as isize);
            s.alive = hwnd.is_some();
            if hwnd.is_some() {
                s.opening = false;
            }
            if hwnd.is_none() {
                s.actions = None;
                s.opening = false;
            }
        }
    }
    fn set_action_sender(&self, sender: Option<mpsc::Sender<Action>>) {
        if let Ok(mut s) = self.0.lock() {
            s.actions = sender;
        }
    }
    fn post(&self, action: Action) {
        if let Ok(s) = self.0.lock() {
            if let Some(sender) = &s.actions {
                let _ = sender.send(action);
            }
        }
    }
}

enum Action {
    Show,
    Close,
    Settings(Settings),
    Document(Document, Value, Option<u64>),
    LoadFailed(u64),
    Correction(String, f64),
    Song(Value),
    Playback(Value),
}
struct ComApartment;
impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
struct Timer(HANDLE);
impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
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
        let normal = target.CreateSolidColorBrush(
            &color(
                if settings.theme == "light" { 0.15 } else { 0.9 },
                if settings.theme == "light" { 0.15 } else { 0.9 },
                if settings.theme == "light" { 0.15 } else { 0.9 },
                1.0,
            ),
            None,
        )?;
        let (r, g, b, a) =
            model::parse_color(&settings.highlight_color).unwrap_or((0.118, 0.843, 0.376, 1.0));
        let highlight = target.CreateSolidColorBrush(&color(r, g, b, a), None)?;
        let shade = if settings.theme == "light" { 0.15 } else { 0.9 };
        let secondary = target.CreateSolidColorBrush(&color(shade, shade, shade, 0.72), None)?;
        let back = if settings.theme == "light" { 1.0 } else { 0.0 };
        let chrome = target.CreateSolidColorBrush(&color(back, back, back, 0.7), None)?;
        let shadow = target.CreateSolidColorBrush(&color(back, back, back, 0.9), None)?;
        Ok(Self {
            target,
            normal,
            highlight,
            secondary,
            chrome,
            shadow,
            dib,
            width,
            height,
        })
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
}
struct Layout {
    text: IDWriteTextLayout,
    translation: IDWriteTextLayout,
    words: Vec<WordRegion>,
    height: f32,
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
    surface: Surface,
    layouts: BTreeMap<usize, Layout>,
    scale: f32,
    smooth_index: f32,
    document_generation: u64,
    retry_at: Option<Instant>,
    correction: f64,
    dirty: bool,
    hovered: bool,
    last_bounds_save: Instant,
    status_file: Option<std::path::PathBuf>,
    last_status: Instant,
}
unsafe fn run(
    app: AppHandle,
    state: NativeState,
    action_rx: mpsc::Receiver<Action>,
    ready: mpsc::SyncSender<Result<(), String>>,
) -> WinResult<()> {
    let _opening_guard = OpeningGuard {
        state: state.clone(),
        app: app.clone(),
    };
    let _old_dpi = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let _apartment = ComApartment;
    let instance = GetModuleHandleW(None)?;
    let class = w!("AuralisNativeLyricWindow");
    let _ = RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        ..Default::default()
    });
    let bounds = app
        .state::<crate::AppState>()
        .config_copy()
        .get("lyricWindowBounds")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let saved_scale = bounds["scaleFactor"]
        .as_f64()
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(1.0);
    let width = (bounds["width"]
        .as_f64()
        .unwrap_or(DEFAULT_WIDTH as f64)
        .clamp(600.0, 1600.0)
        * saved_scale) as i32;
    let height = (bounds["height"]
        .as_f64()
        .unwrap_or(DEFAULT_HEIGHT as f64)
        .clamp(120.0, 800.0)
        * saved_scale) as i32;
    let (x, y) = safe_position(&bounds, width, height, saved_scale);
    let mut settings = model::Settings::from_config(&app.state::<crate::AppState>().config_copy());
    settings.is_lock = super::is_locked();
    let ex_style = if settings.is_top {
        WS_EX_TOPMOST
    } else {
        WINDOW_EX_STYLE(0)
    };
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | ex_style | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        class,
        w!("Auralis Desktop Lyrics"),
        WS_POPUP | WS_THICKFRAME,
        x,
        y,
        width,
        height,
        None,
        None,
        Some(instance.into()),
        None,
    )?;
    // 覆盖 Direct2D/DirectWrite 尚未初始化成功的失败路径。
    let _created_window = ViewWindowGuard(hwnd);
    state.set_hwnd(Some(hwnd));
    let result = (|| -> WinResult<()> {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let font_name = w!("Microsoft YaHei UI");
        let font = write.CreateTextFormat(
            font_name,
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            settings.font_size,
            w!("zh-cn"),
        )?;
        font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let translation_font = write.CreateTextFormat(
            font_name,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            settings.font_size * 0.6,
            w!("zh-cn"),
        )?;
        translation_font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let control_font = write.CreateTextFormat(
            font_name,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            16.0,
            w!("zh-cn"),
        )?;
        control_font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let surface = Surface::new(&d2d, width, height, scale, &settings)?;
        let engine = super::audio_engine(&app)
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_UNEXPECTED))?;
        let status = engine.status();
        let current_song = app
            .state::<crate::AppState>()
            .now_playing
            .lock()
            .ok()
            .and_then(|song| song.clone())
            .unwrap_or(Value::Null);
        let mut view = Box::new(View {
            app: app.clone(),
            doc: Document::default(),
            song: current_song,
            settings,
            playback: Playback::default(),
            d2d,
            write,
            font,
            translation_font,
            control_font,
            surface,
            layouts: BTreeMap::new(),
            scale,
            smooth_index: 0.0,
            document_generation: 0,
            retry_at: None,
            correction: 0.0,
            dirty: true,
            hovered: false,
            last_bounds_save: Instant::now(),
            status_file: std::env::var_os("AURALIS_LYRIC_STATUS_FILE").map(Into::into),
            last_status: Instant::now() - Duration::from_secs(1),
        });
        let initial_song = view.song.clone();
        view.load_correction();
        view.apply_playback(&status);
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *view as *mut View) as isize);
        // 此守卫先于 View 释放，确保失败路径不会让窗口过程访问已释放的数据。
        let _window = ViewWindowGuard(hwnd);
        if view.settings.is_top {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        view.render(hwnd)?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = ready.send(Ok(()));
        if initial_song.get("id").is_some() {
            request_document(&app, initial_song, view.document_generation);
        }
        let timer = Timer(CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )?);
        let mut msg = MSG::default();
        loop {
            while let Ok(action) = action_rx.try_recv() {
                if apply_action(&mut view, hwnd, action) {
                    return Ok(());
                }
            }
            if view
                .retry_at
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                view.retry_at = None;
                request_document(&app, view.song.clone(), view.document_generation);
            }
            update_mouse_passthrough(hwnd, &view);
            let interval = if view.playback.playing {
                FRAME_INTERVAL
            } else {
                Duration::from_millis(100)
            };
            let due = -(interval.as_nanos().max(1) as i64 / 100);
            SetWaitableTimerEx(timer.0, &due, 0, None, None, None, 0)?;
            let result = MsgWaitForMultipleObjectsEx(
                Some(&[timer.0]),
                INFINITE,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
            if result == WAIT_OBJECT_0 {
                view.render(hwnd)?;
                continue;
            }
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            while let Ok(action) = action_rx.try_recv() {
                if apply_action(&mut view, hwnd, action) {
                    return Ok(());
                }
            }
            view.render(hwnd)?;
        }
    })();
    result
}

struct ViewWindowGuard(HWND);
impl Drop for ViewWindowGuard {
    fn drop(&mut self) {
        // HWND 由当前线程创建；守卫在 View 之前销毁窗口并清除借用指针。
        unsafe {
            if IsWindow(Some(self.0)).as_bool() {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

struct OpeningGuard {
    state: NativeState,
    app: AppHandle,
}
impl Drop for OpeningGuard {
    fn drop(&mut self) {
        let was_open = self.state.is_open();
        self.state.set_hwnd(None);
        if was_open {
            super::native_closed(&self.app);
        }
    }
}

impl View {
    fn load_correction(&mut self) {
        let key = self.song.get("id").map(model::song_key).unwrap_or_default();
        self.correction = self
            .app
            .state::<crate::AppState>()
            .config_copy()
            .get("lyricCorrectionMap")
            .and_then(|map| map.get(&key))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(-10.0, 10.0);
    }
    fn apply_playback(&mut self, status: &Value) {
        self.playback.apply(status);
        self.dirty = true;
    }
    unsafe fn layout(&self, line: &Line, width: f32) -> WinResult<Layout> {
        let text: Vec<u16> = line.text.encode_utf16().collect();
        let layout = self
            .write
            .CreateTextLayout(&text, &self.font, width, 100.0)?;
        let translated: Vec<u16> = line.tr_text.encode_utf16().collect();
        let translation =
            self.write
                .CreateTextLayout(&translated, &self.translation_font, width, 70.0)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        let mut words = Vec::new();
        let mut offset = 0u32;
        for word in &line.words {
            let len = word.text.encode_utf16().count() as u32;
            let mut count = 0;
            let _ = layout.HitTestTextRange(offset, len, 0.0, 0.0, None, &mut count);
            let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
            if count > 0 {
                layout.HitTestTextRange(offset, len, 0.0, 0.0, Some(&mut hits), &mut count)?;
            }
            for hit in hits {
                words.push(WordRegion {
                    rect: D2D_RECT_F {
                        left: hit.left,
                        top: hit.top,
                        right: hit.left + hit.width,
                        bottom: hit.top + hit.height,
                    },
                    start: word.start_time,
                    duration: word.duration,
                });
            }
            offset += len + u32::from(word.space);
        }
        Ok(Layout {
            text: layout,
            translation,
            words,
            height: metrics.height,
        })
    }
    unsafe fn render(&mut self, hwnd: HWND) -> WinResult<()> {
        self.dump_status();
        if !self.dirty && (!self.playback.playing || self.doc.lines.is_empty()) {
            return Ok(());
        }
        self.dirty = false;
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect)?;
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);
        if width != self.surface.width || height != self.surface.height {
            self.surface = Surface::new(&self.d2d, width, height, self.scale, &self.settings)?;
            self.layouts.clear();
        }
        let target = &self.surface.target;
        let drawing = Drawing::begin(target);
        // 未锁定时保留最小 alpha，使透明区域也能接收拖动和悬停消息。
        target.Clear(Some(&color(
            0.0,
            0.0,
            0.0,
            if self.hovered && !self.settings.is_lock {
                0.4
            } else if self.settings.is_lock {
                0.0
            } else {
                1.0 / 255.0
            },
        )));
        let now = self.playback.current_time() + self.correction;
        let line_spacing = (self.settings.font_size
            * if self.settings.show_translation {
                2.2
            } else {
                1.5
            })
        .max(48.0);
        let count = self.doc.lines.len();
        if count > 0 {
            let current = self
                .doc
                .lines
                .partition_point(|line| line.start_time <= now * 1000.0)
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
                        self.layout(&self.doc.lines[*index], width as f32 / self.scale - 40.0)?;
                    self.layouts.insert(*index, layout);
                }
            }
            let logical_height = height as f32 / self.scale;
            for (slot, index) in visible.into_iter().enumerate() {
                let layout = &self.layouts[&index];
                let y = match self.settings.display_mode.as_str() {
                    "single" => (logical_height - layout.height) * 0.5,
                    "double" => {
                        (logical_height - line_spacing * 2.0) * 0.5 + slot as f32 * line_spacing
                    }
                    _ => {
                        (logical_height - line_spacing) * 0.5
                            + (index as f32 - self.smooth_index) * line_spacing
                    }
                };
                if y + line_spacing < 0.0 || y > logical_height {
                    continue;
                }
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
                        let progress = ((now * 1000.0 - word.start) / word.duration.max(1.0))
                            .clamp(0.0, 1.0) as f32;
                        if progress <= 0.0 {
                            continue;
                        }
                        let clip = D2D_RECT_F {
                            left: origin.X + word.rect.left,
                            top: origin.Y + word.rect.top,
                            right: origin.X
                                + word.rect.left
                                + (word.rect.right - word.rect.left) * progress,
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
                        let next = self
                            .doc
                            .lines
                            .get(index + 1)
                            .map(|line| line.start_time)
                            .unwrap_or(layout_end(&self.doc, index));
                        let duration = (next - self.doc.lines[index].start_time).max(1.0);
                        let progress = ((now * 1000.0 - self.doc.lines[index].start_time)
                            / duration)
                            .clamp(0.0, 1.0) as f32;
                        if progress > 0.0 {
                            let mut metrics = DWRITE_TEXT_METRICS::default();
                            let _ = layout.text.GetMetrics(&mut metrics);
                            let clip = D2D_RECT_F {
                                left: origin.X + metrics.left,
                                top: origin.Y,
                                right: origin.X + metrics.left + metrics.width * progress,
                                bottom: origin.Y + layout.height,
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
                let line = &self.doc.lines[index];
                if self.settings.show_translation && !line.tr_text.is_empty() {
                    target.DrawTextLayout(
                        Vector2 {
                            X: 20.0,
                            Y: y + layout.height + 3.0,
                        },
                        &layout.translation,
                        &self.surface.secondary,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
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
                    .CreateTextLayout(&empty, &self.font, width as f32 / self.scale, 80.0)?;
            target.DrawTextLayout(
                Vector2 {
                    X: 20.0,
                    Y: (height as f32 / self.scale - 32.0) * 0.5,
                },
                &layout,
                &self.surface.normal,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        if self.hovered || self.settings.is_lock {
            self.surface.normal.SetOpacity(1.0);
            self.surface.secondary.SetOpacity(0.76);
            self.draw_controls(
                target,
                width as f32 / self.scale,
                height as f32 / self.scale,
            )?;
        }
        if self.hovered && !self.settings.is_lock {
            let right = width as f32 / self.scale - 5.0;
            let bottom = height as f32 / self.scale - 5.0;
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
    unsafe fn draw_controls(
        &self,
        target: &ID2D1DCRenderTarget,
        width: f32,
        _height: f32,
    ) -> WinResult<()> {
        let y = 8.0;
        let button = 34.0;
        let gap = 7.0;
        let labels = [
            "−",
            "+",
            "◀",
            if self.playback.playing { "Ⅱ" } else { "▶" },
            "▶",
            "Aa",
            "色",
            "译",
            "模",
            if self.settings.is_lock { "锁" } else { "◇" },
            "×",
        ];
        let count = labels.len() as f32;
        let total = count * button + (count - 1.0) * gap;
        let left = (width - total) * 0.5;
        for (index, label) in labels.iter().enumerate() {
            if self.settings.is_lock && index != 9 {
                continue;
            }
            let x = left + index as f32 * (button + gap);
            let rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: y,
                    right: x + button,
                    bottom: y + button,
                },
                radiusX: 6.0,
                radiusY: 6.0,
            };
            target.FillRoundedRectangle(&rect, &self.surface.chrome);
            let text: Vec<u16> = label.encode_utf16().collect();
            let layout = self
                .write
                .CreateTextLayout(&text, &self.control_font, button, button)?;
            layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            target.DrawTextLayout(
                Vector2 {
                    X: x,
                    Y: y + (button - metrics.height) * 0.5,
                },
                &layout,
                &self.surface.normal,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        Ok(())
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
            "translation":line.map(|line| &line.tr_text),"settings":self.settings,"correction":self.correction});
        if let Ok(bytes) = serde_json::to_vec(&status) {
            let _ = std::fs::write(path, bytes);
        }
    }
}

fn layout_end(doc: &Document, index: usize) -> f64 {
    doc.lines
        .get(index)
        .map(|line| line.start_time + line.duration)
        .unwrap_or(0.0)
}

fn safe_position(bounds: &Value, width: i32, height: i32, scale: f64) -> (i32, i32) {
    let (x, y) = (
        (bounds["x"].as_f64().unwrap_or(80.0) * scale) as i32,
        (bounds["y"].as_f64().unwrap_or(160.0) * scale) as i32,
    );
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return (80, 160);
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return (80, 160);
    }
    let work = info.rcWork;
    let max_x = (work.right - width).max(work.left);
    let max_y = (work.bottom - height).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut View;
        match message {
            WM_NCCALCSIZE => return LRESULT(0),
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                if !ptr.is_null() {
                    let app = (*ptr).app.clone();
                    super::save_native_bounds(&app, true);
                }
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEMOVE if !ptr.is_null() => {
                if !(*ptr).hovered {
                    (*ptr).hovered = true;
                    (*ptr).dirty = true;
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
            WM_MOUSELEAVE if !ptr.is_null() => {
                (*ptr).hovered = false;
                (*ptr).dirty = true;
                return LRESULT(0);
            }
            WM_LBUTTONDOWN if !ptr.is_null() => {
                let x = (lparam.0 & 0xffff) as i16 as f32 / (*ptr).scale;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as f32 / (*ptr).scale;
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                let width = (r.right - r.left) as f32 / (*ptr).scale;
                let index = hit_control(x, y, width);
                if let Some(index) = index.filter(|index| !(*ptr).settings.is_lock || *index == 9) {
                    let app = (*ptr).app.clone();
                    dispatch_control(&app, index);
                } else if !(*ptr).settings.is_lock {
                    let _ = ReleaseCapture();
                    let _ = SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTCAPTION as usize)),
                        Some(LPARAM(0)),
                    );
                }
                return LRESULT(0);
            }
            WM_NCHITTEST if !ptr.is_null() => {
                let x = (lparam.0 & 0xffff) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let cx = x - r.left;
                let cy = y - r.top;
                let width = (r.right - r.left) as f32 / (*ptr).scale;
                if cy as f32 / (*ptr).scale < CONTROL_HEIGHT {
                    let control =
                        hit_control(cx as f32 / (*ptr).scale, cy as f32 / (*ptr).scale, width);
                    if control.is_some() && (!(*ptr).settings.is_lock || control == Some(9)) {
                        return LRESULT(HTCLIENT as isize);
                    }
                }
                if (*ptr).settings.is_lock {
                    return LRESULT(HTTRANSPARENT as isize);
                }
                let grip = (22.0 * (*ptr).scale) as i32;
                if cx >= r.right - r.left - grip && cy >= r.bottom - r.top - grip {
                    return LRESULT(HTBOTTOMRIGHT as isize);
                }
                return LRESULT(HTCLIENT as isize);
            }
            WM_SIZE if !ptr.is_null() => {
                (*ptr).dirty = true;
                let mut rect = RECT::default();
                if GetClientRect(hwnd, &mut rect).is_ok() {
                    let width = (rect.right - rect.left).max(1);
                    let height = (rect.bottom - rect.top).max(1);
                    if let Ok(surface) =
                        Surface::new(&(*ptr).d2d, width, height, (*ptr).scale, &(*ptr).settings)
                    {
                        (*ptr).surface = surface;
                    }
                }
                (*ptr).layouts.clear();
                return LRESULT(0);
            }
            WM_DPICHANGED if !ptr.is_null() => {
                (*ptr).dirty = true;
                let new_scale = ((wparam.0 as u32 >> 16) & 0xffff) as f32 / 96.0;
                let suggested = &*(lparam.0 as *const RECT);
                (*ptr).scale = new_scale;
                (*ptr).layouts.clear();
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                return LRESULT(0);
            }
            WM_EXITSIZEMOVE if !ptr.is_null() => {
                super::save_native_bounds(&(*ptr).app, true);
                return LRESULT(0);
            }
            WM_GETMINMAXINFO if !ptr.is_null() => {
                let info = &mut *(lparam.0 as *mut MINMAXINFO);
                info.ptMinTrackSize = POINT {
                    x: (600.0 * (*ptr).scale) as i32,
                    y: (120.0 * (*ptr).scale) as i32,
                };
                info.ptMaxTrackSize = POINT {
                    x: (1600.0 * (*ptr).scale) as i32,
                    y: (800.0 * (*ptr).scale) as i32,
                };
                return LRESULT(0);
            }
            WM_MOVE if !ptr.is_null() => {
                if (*ptr).last_bounds_save.elapsed() > Duration::from_millis(700) {
                    (*ptr).last_bounds_save = Instant::now();
                    super::save_native_bounds(&(*ptr).app, false);
                }
                return LRESULT(0);
            }
            WM_PAINT if !ptr.is_null() => {
                (*ptr).dirty = true;
                let _ = ValidateRect(Some(hwnd), None);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

fn hit_control(x: f32, y: f32, width: f32) -> Option<usize> {
    if !(8.0..CONTROL_HEIGHT).contains(&y) {
        return None;
    }
    let button = 34.0;
    let gap = 7.0;
    let count = 11.0;
    let left = (width - (count * button + (count - 1.0) * gap)) * 0.5;
    if x < left {
        return None;
    }
    let i = ((x - left) / (button + gap)).floor() as usize;
    (i < 11 && (x - left) % (button + gap) < button).then_some(i)
}

unsafe fn update_mouse_passthrough(hwnd: HWND, view: &View) {
    let mut cursor = POINT::default();
    let mut rect = RECT::default();
    let over_unlock = GetCursorPos(&mut cursor).is_ok()
        && GetWindowRect(hwnd, &mut rect).is_ok()
        && hit_control(
            (cursor.x - rect.left) as f32 / view.scale,
            (cursor.y - rect.top) as f32 / view.scale,
            (rect.right - rect.left) as f32 / view.scale,
        ) == Some(9);
    let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let desired = if view.settings.is_lock && !over_unlock {
        current | WS_EX_TRANSPARENT.0
    } else {
        current & !WS_EX_TRANSPARENT.0
    };
    if current != desired {
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired as isize);
    }
}

fn apply_action(view: &mut View, hwnd: HWND, action: Action) -> bool {
    view.dirty = true;
    unsafe {
        match action {
            Action::Show => {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            Action::Close => {
                let _ = DestroyWindow(hwnd);
                return true;
            }
            Action::Settings(settings) => {
                view.settings = settings;
                view.layouts.clear();
                if let Ok(font) = view.write.CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    view.settings.font_size,
                    w!("zh-cn"),
                ) {
                    let _ = font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                    view.font = font;
                }
                if let Ok(font) = view.write.CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    view.settings.font_size * 0.6,
                    w!("zh-cn"),
                ) {
                    let _ = font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                    view.translation_font = font;
                }
                if let Ok(surface) = Surface::new(
                    &view.d2d,
                    view.surface.width,
                    view.surface.height,
                    view.scale,
                    &view.settings,
                ) {
                    view.surface = surface;
                }
                let insert = if view.settings.is_top {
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
            Action::Document(doc, song, generation) => {
                let current = view
                    .app
                    .state::<crate::AppState>()
                    .now_playing
                    .lock()
                    .ok()
                    .and_then(|song| song.clone());
                if !model::accepts_document(
                    current.as_ref().unwrap_or(&Value::Null),
                    &song,
                    view.document_generation,
                    generation,
                ) {
                    return false;
                }
                if generation.is_none() {
                    view.document_generation = view.document_generation.wrapping_add(1);
                }
                view.doc = doc;
                view.retry_at = None;
                view.song = song;
                view.load_correction();
                view.layouts.clear();
            }
            Action::Correction(key, correction) => {
                if view.song.get("id").map(model::song_key).as_deref() == Some(&key) {
                    view.correction = correction;
                }
            }
            Action::LoadFailed(generation) => {
                if generation == view.document_generation {
                    view.retry_at = Some(Instant::now() + Duration::from_secs(5));
                }
            }
            Action::Song(song) => {
                if view.song.get("id") == song.get("id") && !view.doc.lines.is_empty() {
                    return false;
                }
                view.doc = Document::default();
                view.retry_at = None;
                view.layouts.clear();
                view.smooth_index = 0.0;
                view.song = song.clone();
                view.load_correction();
                view.document_generation = view.document_generation.wrapping_add(1);
                request_document(&view.app, song, view.document_generation);
            }
            Action::Playback(status) => {
                view.apply_playback(&status);
            }
        }
    }
    false
}
fn dispatch_control(app: &AppHandle, index: usize) {
    match index {
        0 => super::adjust_font_size(app, -2.0),
        1 => super::adjust_font_size(app, 2.0),
        2 => super::control_back(app, &json!(["prev"])),
        3 => super::toggle_pause(app),
        4 => super::control_back(app, &json!(["next"])),
        5 => super::cycle_theme(app),
        6 => super::choose_color(app),
        7 => super::toggle_translation(app),
        8 => super::cycle_mode(app),
        9 => super::toggle_lock(app),
        10 => super::close(app),
        _ => {}
    }
}
fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controls_only_accept_points_inside_the_button_rectangles() {
        assert_eq!(hit_control(195.0, 20.0, 800.0), Some(0));
        assert_eq!(hit_control(215.0, 20.0, 800.0), None);
        assert_eq!(hit_control(195.0, 80.0, 800.0), None);
        assert_eq!(hit_control(195.0, 0.0, 800.0), None);
        assert_eq!(hit_control(195.0, 42.0, 800.0), None);
        assert_eq!(hit_control(30.0, 20.0, 800.0), None);
    }
}
