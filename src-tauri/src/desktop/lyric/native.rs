//! 原生歌词线程、播放时钟与歌词加载调度。

use super::model::{self, Document, Playback, Settings};
use super::render::{Renderer, FRAME_INTERVAL};
use super::window::{
    capture_bounds, choose_color, initial_bounds, update_pointer, Control, ViewWindow, WindowInput,
};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use windows::core::Result as WinResult;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_FAILED};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const UNLOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(super) fn is_open(app: &AppHandle) -> bool {
    app.state::<NativeState>().is_open()
}

pub(super) enum VisibilityRequest {
    Restore,
    Open,
    Close,
    Toggle,
}

pub(super) fn set_visibility(app: &AppHandle, request: VisibilityRequest) {
    let state = app.state::<NativeState>();
    let Ok(mut window) = state.0.lock() else {
        return;
    };
    let requested = match request {
        VisibilityRequest::Restore | VisibilityRequest::Open => true,
        VisibilityRequest::Close => false,
        VisibilityRequest::Toggle => !window.requested,
    };
    if requested == window.requested {
        return;
    }
    if let Some(sender) = &window.actions {
        sender.wake.signal();
    } else if requested {
        if let Err(error) = state.start(app, &mut window) {
            eprintln!("[lyric] 原生歌词窗口线程启动失败: {error}");
            drop(window);
            super::notify_window_state(app);
            return;
        }
    }
    window.requested = requested;
    // 按请求顺序保存用户选择，窗口线程退出或重建时不回写可见状态。
    if !matches!(request, VisibilityRequest::Restore) {
        crate::save_native_config(app, model::WINDOW_OPEN_KEY, json!(requested));
    }
}

pub(super) fn settings_changed(app: &AppHandle) {
    app.state::<NativeState>().post(Action::Settings);
}

pub(super) fn set_document(app: &AppHandle, doc: Document, song: Value) {
    app.state::<NativeState>()
        .post(Action::Document(doc, song, None));
}

pub(super) fn on_song_changed(app: &AppHandle) {
    app.state::<NativeState>().post(Action::Song);
}

pub(super) fn on_playback_changed(app: &AppHandle, status: &Value) {
    let state = app.state::<NativeState>();
    if let Ok(mut window) = state.0.lock() {
        window.playback.apply(status);
        if let Some(sender) = &window.actions {
            sender.wake.signal();
        }
    };
}

pub(super) fn update_correction(app: &AppHandle) {
    app.state::<NativeState>().post(Action::Correction);
}

fn request_document(app: &AppHandle, song: Value, generation: u64, sender: &ActionSender) {
    let sender = sender.clone();
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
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

#[derive(Clone, Default)]
pub(super) struct NativeState(Arc<Mutex<NativeStateInner>>);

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
    let mut view = Session {
        song: Value::Null,
        document_generation: 0,
        retry_at: None,
        renderer: Renderer::new(hwnd, settings, playback)?,
    };
    #[cfg(debug_assertions)]
    let mut status_writer = super::diagnostics::StatusWriter::new();
    if !state.requested() {
        return Ok(());
    }
    view.sync_song(app, sender);
    view.renderer.render(&window, !view.song.is_null())?;
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    if let Ok(mut window) = state.0.lock() {
        window.visible = true;
    }
    super::notify_window_state(app);

    let mut msg = MSG::default();
    loop {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return Ok(());
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if input.closing.take() {
            set_visibility(app, VisibilityRequest::Close);
        }
        if !state.requested() {
            state.save_bounds(app, hwnd);
            return Ok(());
        }
        if let Ok(window) = state.0.lock() {
            let playback = window.playback;
            view.renderer.dirty |= view.renderer.playback.playing != playback.playing
                || (!playback.playing && view.renderer.playback.position != playback.position);
            view.renderer.playback = playback;
        }
        while let Ok(action) = action_rx.try_recv() {
            apply_action(app, &mut view, &window, sender, action)?;
        }
        if let Some(control) = input.control.take() {
            if !input.locked.get() || control == Control::Lock {
                let hide_tooltip = view.renderer.control_hover.update(None, Instant::now());
                view.renderer.dirty |= hide_tooltip;
                if matches!(control, Control::Color | Control::TextColor) && hide_tooltip {
                    view.renderer.render(&window, !view.song.is_null())?;
                }
                activate_control(app, hwnd, control, &view.renderer.settings);
            }
        }
        let now = Instant::now();
        if view.retry_at.is_some_and(|deadline| now >= deadline) {
            view.retry_at = None;
            request_document(app, view.song.clone(), view.document_generation, sender);
        }
        let control = update_pointer(hwnd, &input);
        view.renderer.dirty |= view.renderer.control_hover.update(control, now);
        if input.save_bounds.take() {
            state.save_bounds(app, hwnd);
        }
        let animation_at = view.renderer.next_animation_deadline();
        let animation_due = animation_at.is_some_and(|deadline| deadline <= now);
        let rendered = view.renderer.dirty || input.dirty.get() || animation_due;
        if rendered {
            view.renderer.render(&window, !view.song.is_null())?;
        }
        #[cfg(debug_assertions)]
        status_writer.write(&view.song, &view.renderer);

        let now = Instant::now();
        let mut deadline = view.retry_at;
        #[cfg(debug_assertions)]
        if let Some(next) = status_writer.deadline() {
            deadline = Some(deadline.map_or(next, |previous| next.min(previous)));
        }
        // 未重绘时上一次计算仍然有效；仅重绘后重新计算下一帧或下一时间点。
        let animation_at = if rendered {
            view.renderer.next_animation_deadline()
        } else {
            animation_at
        };
        for next in [
            animation_at,
            view.renderer.control_hover.deadline(),
            input.locked.get().then_some(now + UNLOCK_POLL_INTERVAL),
            input.drag.get().is_some().then_some(now + FRAME_INTERVAL),
        ]
        .into_iter()
        .flatten()
        {
            deadline = Some(deadline.map_or(next, |previous| next.min(previous)));
        }
        let timeout = if view.renderer.dirty || input.dirty.get() {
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

struct Session {
    song: Value,
    document_generation: u64,
    retry_at: Option<Instant>,
    renderer: Renderer,
}

impl Session {
    fn load_correction(&mut self, app: &AppHandle) {
        let key = self.song.get("id").map(model::song_key).unwrap_or_default();
        self.renderer.correction = app
            .state::<crate::AppState>()
            .config
            .lock()
            .ok()
            .and_then(|config| config[super::CORRECTION_KEY][&key].as_f64())
            .unwrap_or(0.0)
            .clamp(-10.0, 10.0);
    }
    fn sync_song(&mut self, app: &AppHandle, sender: &ActionSender) {
        let song = current_song(app);
        if same_song(&self.song, &song) {
            return;
        }
        self.song = song;
        self.renderer.reset_song();
        self.retry_at = None;
        self.load_correction(app);
        self.document_generation = self.document_generation.wrapping_add(1);
        if self.song.get("id").is_some() {
            request_document(app, self.song.clone(), self.document_generation, sender);
        }
    }
}

fn activate_control(app: &AppHandle, hwnd: HWND, control: Control, settings: &Settings) {
    match control {
        Control::FontSmaller => super::adjust_font_size(app, -2.0),
        Control::FontLarger => super::adjust_font_size(app, 2.0),
        Control::Previous => super::super::dispatch_action(app, "previoustrack"),
        Control::PlayPause => {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                super::super::dispatch_action(&app, "togglePlay")
            });
        }
        Control::Next => super::super::dispatch_action(app, "nexttrack"),
        Control::Color => {
            if let Some(color) = choose_color(hwnd, &settings.highlight_color) {
                super::set_color(app, color);
            }
        }
        Control::TextColor => {
            if let Some(color) = choose_color(hwnd, &settings.text_color) {
                super::set_text_color(app, color);
            }
        }
        Control::Translation => super::toggle_translation(app),
        Control::DisplayMode => super::cycle_mode(app),
        Control::Lock => super::toggle_lock(app),
        Control::Close => set_visibility(app, VisibilityRequest::Close),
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

fn apply_action(
    app: &AppHandle,
    view: &mut Session,
    window: &ViewWindow<'_>,
    sender: &ActionSender,
    action: Action,
) -> WinResult<()> {
    unsafe {
        match action {
            Action::Settings => {
                let settings = super::read_settings(app);
                if settings == view.renderer.settings {
                    return Ok(());
                }
                window.set_settings(&view.renderer.settings, &settings);
                view.renderer.set_settings(settings)?;
            }
            Action::Document(doc, song, generation) => {
                view.sync_song(app, sender);
                if !model::accepts_document(&view.song, &song, view.document_generation, generation)
                {
                    return Ok(());
                }
                if generation.is_none() {
                    view.document_generation = view.document_generation.wrapping_add(1);
                }
                view.renderer.set_document(doc);
                view.retry_at = None;
            }
            Action::Correction => {
                view.load_correction(app);
                view.renderer.dirty = true;
            }
            Action::LoadFailed(generation) => {
                if generation == view.document_generation {
                    view.retry_at = Some(Instant::now() + Duration::from_secs(5));
                }
            }
            Action::Song => view.sync_song(app, sender),
        }
    }
    Ok(())
}
