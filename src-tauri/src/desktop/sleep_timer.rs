//! 后台睡眠定时（定时关闭）。
//!
//! 上游的定时关闭完全活在渲染层：`setInterval` 到点调 `audioService.pause()`。
//! 界面被后台策略销毁（`destroy`）后计时器随 WebView 一起没了，`suspend` 下 JS 被
//! 冻结、也不会到点暂停——表现就是「设了定时关闭，电脑/音箱却放了一整晚」。
//!
//! 这里让 Rust 持有一份镜像状态：渲染层每次设置/取消/曲目计数变化时通过
//! `sleep-timer:sync` 同步过来；界面不在时由本模块负责到点暂停内核。界面可用时
//! 仍然由渲染层自己暂停，避免两边都动导致 UI 与内核状态对不上。
//!
//! 三种模式与渲染层语义保持一致：
//! - `time`：线程每 500ms 检查一次到期时间；
//! - `songs`：后台每切一首由 [`on_background_track_changed`] 递减，减到 0 暂停；
//! - `end`：列表放到最后一首后不再回绕（[`blocks_playlist_end`]）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::audio::AudioEngine;
use crate::{desktop, AppState};

/// 到期检查间隔：500ms 足够跟住「到点暂停」，开销可以忽略。
const CHECK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Kind {
    #[default]
    None,
    Time,
    Songs,
    End,
}

#[derive(Clone, Debug, Default)]
struct TimerState {
    kind: Kind,
    /// `time` 模式的到期时刻（Unix 毫秒，与渲染层 `Date.now()` 同口径）。
    end_at_ms: u64,
    /// `songs` 模式剩余曲数（含正在放这首，切歌时递减）。
    remaining_songs: i64,
}

static TIMER: OnceLock<Mutex<TimerState>> = OnceLock::new();
/// 检查线程只启动一次（Tauri 里 setup 只跑一次，这里只是防御重复调用）。
static STARTED: AtomicBool = AtomicBool::new(false);

fn slot() -> &'static Mutex<TimerState> {
    TIMER.get_or_init(|| Mutex::new(TimerState::default()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

fn read_state() -> TimerState {
    slot().lock().map(|state| state.clone()).unwrap_or_default()
}

fn clear_state() {
    if let Ok(mut state) = slot().lock() {
        *state = TimerState::default();
    }
}

/// 渲染层 `sleep-timer:sync` 的入口。
///
/// payload 形状：`{ type: "none"|"time"|"songs"|"end", endTime?: number, remainingSongs?: number }`。
pub fn handle_sync(payload: &Value) {
    let kind = match payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("none")
    {
        "time" => Kind::Time,
        "songs" => Kind::Songs,
        "end" => Kind::End,
        _ => Kind::None,
    };
    let end_at_ms = payload.get("endTime").and_then(Value::as_u64).unwrap_or(0);
    let remaining_songs = payload
        .get("remainingSongs")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    // 缺关键字段的模式按「没设」处理，避免用一个空定时器把播放暂停。
    let state = match kind {
        Kind::Time if end_at_ms > 0 => TimerState {
            kind,
            end_at_ms,
            ..TimerState::default()
        },
        Kind::Songs if remaining_songs > 0 => TimerState {
            kind,
            remaining_songs,
            ..TimerState::default()
        },
        Kind::End => TimerState {
            kind,
            ..TimerState::default()
        },
        _ => TimerState::default(),
    };
    if let Ok(mut slot) = slot().lock() {
        *slot = state;
    }
    println!(
        "[sleep-timer] 同步 type={:?} endAt={end_at_ms} remaining={remaining_songs}",
        kind
    );
}

/// 启动到期检查线程（进程启动时调用一次）。
pub fn init(app: &AppHandle) {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("amp-sleep-timer".into())
        .spawn(move || loop {
            std::thread::sleep(CHECK_INTERVAL);
            check_deadline(&app);
        });
    if let Err(err) = spawned {
        STARTED.store(false, Ordering::SeqCst);
        eprintln!("[sleep-timer] 检查线程启动失败: {err}");
    }
}

fn check_deadline(app: &AppHandle) {
    let state = read_state();
    if state.kind != Kind::Time || state.end_at_ms == 0 {
        return;
    }
    // 界面可用时由渲染层自己的计时器负责，Rust 不抢。
    if crate::webview_ext::renderer_available(app) {
        return;
    }
    if now_ms() < state.end_at_ms {
        return;
    }

    let playing = app
        .try_state::<Arc<AudioEngine>>()
        .map(|engine| {
            engine
                .status()
                .get("playing")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if playing {
        stop_playback(app, "定时关闭时间到，已暂停播放");
    } else {
        // 已经没在放东西：只清状态，不要发一条「已暂停」的提示吓人。
        clear_state();
    }
}

/// 后台每成功切一首歌调用一次（由 queue 模块在 commit 里调用）。
///
/// 只处理 `songs` 模式；`end` 模式不按曲数递减（见 [`blocks_playlist_end`]）。
pub fn on_background_track_changed(app: &AppHandle) {
    let (remaining, should_stop) = {
        let Ok(mut state) = slot().lock() else {
            return;
        };
        if state.kind != Kind::Songs {
            return;
        }
        state.remaining_songs -= 1;
        println!("[sleep-timer] 后台切歌，剩余曲数 {}", state.remaining_songs);
        (state.remaining_songs, state.remaining_songs <= 0)
    };
    if !should_stop {
        return;
    }
    println!("[sleep-timer] 后台切歌后剩余曲数 {remaining}，停止播放");
    stop_playback(app, "播放够设定的歌曲数，已暂停播放");
}

/// 列表放到最后一首时，`end` 模式应停下而不是回绕。
///
/// 与渲染层语义对齐：单曲循环（mode 1）时定时不生效；私人 FM 的队列只有一首、
/// 播完要再取歌，也不该被「列表结束」截断。
pub fn blocks_playlist_end(
    app: &AppHandle,
    index: usize,
    len: usize,
    mode: u8,
    is_fm: bool,
) -> bool {
    if is_fm || len == 0 || mode == 1 {
        return false;
    }
    if index + 1 < len {
        return false;
    }
    let state = read_state();
    if state.kind != Kind::End {
        return false;
    }
    stop_playback(app, "播放列表结束定时已触发，已暂停播放");
    true
}

/// 暂停内核并清掉定时状态，同时刷新托盘、给一条降级通知。
///
/// 只暂停，不销毁内核里的曲目：重新打开界面仍能看到「暂停中的这首歌」。
pub fn stop_playback(app: &AppHandle, reason: &str) {
    if let Some(engine) = app.try_state::<Arc<AudioEngine>>() {
        if let Err(err) = engine.pause() {
            eprintln!("[sleep-timer] 暂停内核失败: {err}");
        }
    }
    let state = app.state::<AppState>();
    if let Ok(mut playing) = state.playing.lock() {
        *playing = false;
    }
    clear_state();
    desktop::tray::refresh(app);
    crate::ext::system::notify(app, "定时关闭", reason);
    println!("[sleep-timer] {reason}");
}
