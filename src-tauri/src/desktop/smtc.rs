//! Windows 系统媒体控制（SMTC）：把 Rust 内核的播放状态映射到系统媒体卡片与硬件媒体键。
//!
//! 为什么需要这一层：音频由 Rust/cpal 输出，Chromium（WebView2）里没有媒体元素在播，
//! 渲染层的 `navigator.mediaSession` 注册不到系统，硬件媒体键和系统媒体卡片收不到。
//!
//! 两个实现要点：
//! 1. SMTC 实例要绑一个 HWND。主窗口在后台策略下会被销毁，所以这里自己建一个 1×1 的
//!    隐藏宿主窗口，随进程常驻——窗口没了媒体键照样能用，也不额外占一个 WebView 进程。
//! 2. `windows` crate 没有生成 `ISystemMediaTransportControlsInterop`，按 Windows SDK
//!    头文件手写这层互操作接口。

use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde_json::Value;
use tauri::{AppHandle, Manager};
use windows::core::{IInspectable, Interface, HSTRING, PCWSTR};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
    SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::{RoGetActivationFactory, RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, PeekMessageW, RegisterClassW,
    TranslateMessage, MSG, PM_REMOVE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

use crate::audio::AudioEngine;
use crate::AppState;

// windows crate 没生成这个互操作接口，按 MIDL 手写：
// ISystemMediaTransportControlsInterop::GetForWindow(HWND, REFIID, void**)。
windows_core::imp::define_interface!(
    ISystemMediaTransportControlsInterop,
    ISystemMediaTransportControlsInterop_Vtbl,
    0xddb0472d_c911_4a1f_86d9_dc3d71a95f5a
);
windows_core::imp::interface_hierarchy!(
    ISystemMediaTransportControlsInterop,
    windows_core::IUnknown,
    windows_core::IInspectable
);

impl ISystemMediaTransportControlsInterop {
    unsafe fn get_for_window(&self, appwindow: HWND) -> windows::core::Result<IInspectable> {
        let mut result__: *mut core::ffi::c_void = core::ptr::null_mut();
        (windows_core::Interface::vtable(self).GetForWindow)(
            windows_core::Interface::as_raw(self),
            appwindow,
            &IInspectable::IID,
            &mut result__,
        )
        .ok()?;
        Ok(core::mem::transmute_copy(&result__))
    }
}

#[repr(C)]
#[doc(hidden)]
#[allow(non_snake_case)]
pub struct ISystemMediaTransportControlsInterop_Vtbl {
    pub base__: windows_core::IInspectable_Vtbl,
    pub GetForWindow: unsafe extern "system" fn(
        *mut core::ffi::c_void,
        HWND,
        *const windows_core::GUID,
        *mut *mut core::ffi::c_void,
    ) -> windows_core::HRESULT,
}

/// 隐藏宿主窗口的类名。
const HOST_CLASS: &str = "AuralisSmtcHost";

static STARTED: OnceLock<()> = OnceLock::new();

/// 启动 SMTC 线程（进程启动时调用一次）。
pub fn init(app: &AppHandle, engine: Arc<AudioEngine>) {
    if STARTED.set(()).is_err() {
        return;
    }
    let handle = app.clone();
    thread::Builder::new()
        .name("auralis-smtc".into())
        .spawn(move || run(handle, engine))
        .expect("SMTC 线程启动失败");
}

/// 更新后的元数据/状态都在线程里轮询，这里只保留会话对象。
struct Session {
    controls: SystemMediaTransportControls,
    _button_token: i64,
    title: String,
    artist: String,
    album: String,
    playing: bool,
    closed: bool,
    duration_secs: f64,
    position_secs: f64,
    last_timeline: std::time::Instant,
}

fn run(app: AppHandle, engine: Arc<AudioEngine>) {
    // MTA：WinRT 对象可在任意线程调用，事件回调由 WinRT 派发。
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }

    let hwnd = match create_host_window() {
        Ok(hwnd) => hwnd,
        Err(err) => {
            eprintln!("[smtc] 创建宿主窗口失败: {err}");
            return;
        }
    };

    let mut session = match attach_session(&app, hwnd) {
        Ok(session) => {
            println!("[smtc] 已绑定系统媒体控制");
            session
        }
        Err(err) => {
            eprintln!("[smtc] 绑定失败: {err}");
            return;
        }
    };

    loop {
        pump_messages();
        refresh(&app, &engine, &mut session);
        thread::sleep(Duration::from_millis(400));
    }
}

/// 建一个 1×1 隐藏窗口专门给 SMTC 用（不随主窗口销毁）。
fn create_host_window() -> Result<HWND, String> {
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| format!("取模块句柄失败: {e}"))?;
        let class_name = wide(HOST_CLASS);
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wnd_class);

        let title = wide("Auralis SMTC Host");
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| format!("创建隐藏宿主窗口失败: {e}"))?;
        Ok(hwnd)
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn pump_messages() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn attach_session(app: &AppHandle, hwnd: HWND) -> Result<Session, String> {
    unsafe {
        let interop: ISystemMediaTransportControlsInterop =
            RoGetActivationFactory(&HSTRING::from("Windows.Media.SystemMediaTransportControls"))
                .map_err(|e| format!("取 SMTC 工厂失败: {e}"))?;
        let inspectable = interop
            .get_for_window(hwnd)
            .map_err(|e| format!("取 SMTC 实例失败: {e}"))?;
        let controls: SystemMediaTransportControls = inspectable
            .cast()
            .map_err(|e| format!("转换 SMTC 接口失败: {e}"))?;

        controls
            .SetIsEnabled(true)
            .map_err(|e| format!("启用 SMTC 失败: {e}"))?;
        controls.SetIsPlayEnabled(true).ok();
        controls.SetIsPauseEnabled(true).ok();
        controls.SetIsPreviousEnabled(true).ok();
        controls.SetIsNextEnabled(true).ok();
        // 停止/拖动定位回灌没接，先把按钮关掉，避免系统发出没人处理的请求。
        controls.SetIsStopEnabled(false).ok();
        controls.SetPlaybackStatus(MediaPlaybackStatus::Closed).ok();

        let app_handle = app.clone();
        let token = controls
            .ButtonPressed(&TypedEventHandler::new(
                move |_sender: windows::core::Ref<SystemMediaTransportControls>,
                      args: windows::core::Ref<
                    SystemMediaTransportControlsButtonPressedEventArgs,
                >| {
                    if let Ok(args) = args.ok() {
                        if let Ok(button) = args.Button() {
                            on_button(&app_handle, button);
                        }
                    }
                    Ok(())
                },
            ))
            .map_err(|e| format!("注册媒体键回调失败: {e}"))?;

        Ok(Session {
            controls,
            _button_token: token,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            playing: false,
            closed: false,
            duration_secs: 0.0,
            position_secs: 0.0,
            last_timeline: std::time::Instant::now() - Duration::from_secs(5),
        })
    }
}

fn on_button(app: &AppHandle, button: SystemMediaTransportControlsButton) {
    let action = match button {
        SystemMediaTransportControlsButton::Play | SystemMediaTransportControlsButton::Pause => {
            "togglePlay"
        }
        SystemMediaTransportControlsButton::Next => "nextPlay",
        SystemMediaTransportControlsButton::Previous => "prevPlay",
        _ => return,
    };
    super::dispatch_action(app, action);
}

/// 每 400 ms 把内核状态同步到系统媒体卡片。
fn refresh(app: &AppHandle, engine: &Arc<AudioEngine>, session: &mut Session) {
    let status = engine.status();
    let playing = status
        .get("playing")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let position = status
        .get("positionSecs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let duration = status
        .get("durationSecs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let has_track = status.get("url").map(|v| !v.is_null()).unwrap_or(false);

    let song = app
        .try_state::<AppState>()
        .and_then(|state| state.now_playing.lock().ok().and_then(|slot| slot.clone()))
        .unwrap_or(Value::Null);
    let title = song
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let artists: Vec<String> = song
        .get("ar")
        .and_then(Value::as_array)
        .or_else(|| song.pointer("/song/artists").and_then(Value::as_array))
        .map(|list| {
            list.iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    let artist = artists.join(" / ");
    let album = song
        .get("al")
        .and_then(|al| al.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let track_changed =
        title != session.title || artist != session.artist || album != session.album;
    if track_changed {
        session.title = title.clone();
        session.artist = artist.clone();
        session.album = album.clone();
        let Ok(updater) = session.controls.DisplayUpdater() else {
            return;
        };
        let _ = updater.SetType(MediaPlaybackType::Music);
        if let Ok(music) = updater.MusicProperties() {
            if title.is_empty() {
                let _ = updater.ClearAll();
            } else {
                let _ = music.SetTitle(&HSTRING::from(title.as_str()));
                let _ = music.SetArtist(&HSTRING::from(artist.as_str()));
                let _ = music.SetAlbumTitle(&HSTRING::from(album.as_str()));
            }
            let _ = updater.Update();
        }
    }

    let next_status = if !has_track {
        MediaPlaybackStatus::Closed
    } else if playing {
        MediaPlaybackStatus::Playing
    } else {
        MediaPlaybackStatus::Paused
    };
    let is_closed = next_status == MediaPlaybackStatus::Closed;
    if is_closed != session.closed || (!is_closed && playing != session.playing) {
        session.closed = is_closed;
        session.playing = playing;
        let _ = session.controls.SetPlaybackStatus(next_status);
    }

    let duration_changed = has_track && (duration - session.duration_secs).abs() > 0.5;
    if duration_changed {
        session.duration_secs = duration;
    }
    let position_changed = (position - session.position_secs).abs() > 0.05;
    let timeline_due = session.last_timeline.elapsed() >= Duration::from_millis(900);
    if has_track
        && (track_changed || (timeline_due && (playing || duration_changed || position_changed)))
    {
        session.last_timeline = std::time::Instant::now();
        session.position_secs = position;
        if let Ok(timeline) = SystemMediaTransportControlsTimelineProperties::new() {
            let _ = timeline.SetStartTime(TimeSpan { Duration: 0 });
            let _ = timeline.SetEndTime(TimeSpan {
                Duration: seconds_to_ticks(duration),
            });
            let _ = timeline.SetPosition(TimeSpan {
                Duration: seconds_to_ticks(position),
            });
            let _ = session.controls.UpdateTimelineProperties(&timeline);
        }
    }
}

fn seconds_to_ticks(seconds: f64) -> i64 {
    (seconds.max(0.0) * 10_000_000.0) as i64
}

/// 排障用：读系统里当前注册的媒体会话，确认本应用确实上了系统媒体卡片。
pub fn debug_current_session() -> Value {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as SessionManager;

    let result = (|| -> Result<Value, String> {
        let request =
            SessionManager::RequestAsync().map_err(|e| format!("取会话管理器失败: {e}"))?;
        let manager = wait_async(&request)?;
        let session = manager
            .GetCurrentSession()
            .map_err(|e| format!("没有当前会话: {e}"))?;
        let properties_request = session
            .TryGetMediaPropertiesAsync()
            .map_err(|e| format!("取媒体属性失败: {e}"))?;
        let properties = wait_async(&properties_request)?;
        let playback = session.GetPlaybackInfo().ok();
        let playback_status_code = playback
            .as_ref()
            .and_then(|info| info.PlaybackStatus().ok());
        let playing = playback_status_code
            == Some(
                windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing,
            );
        let playback_status = playback_status_code
            .map(|status| format!("{:?}", status.0))
            .unwrap_or_default();
        Ok(serde_json::json!({
            "appId": session.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default(),
            "title": properties.Title().map(|s| s.to_string()).unwrap_or_default(),
            "artist": properties.Artist().map(|s| s.to_string()).unwrap_or_default(),
            "playbackStatus": playback_status,
            "isPlaying": playing,
        }))
    })();

    match result {
        Ok(value) => value,
        Err(message) => serde_json::json!({ "error": message }),
    }
}

/// 等一个 WinRT 异步操作完成（完成回调 + 通道，不依赖 async 运行时）。
fn wait_async<T: core::fmt::Debug + windows_core::RuntimeType>(
    op: &windows_future::IAsyncOperation<T>,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel::<()>();
    let sender = Mutex::new(tx);
    op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(
        move |_op, _status| {
            if let Ok(guard) = sender.lock() {
                let _ = guard.send(());
            }
            Ok(())
        },
    ))
    .map_err(|e| format!("注册异步完成回调失败: {e}"))?;
    let _ = rx.recv_timeout(Duration::from_secs(3));
    op.GetResults().map_err(|e| format!("取异步结果失败: {e}"))
}
