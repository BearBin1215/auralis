//! 播放内核：rodio 输出 + 自建解码链（HTTP Range 流 + local 文件 + symphonia + 10 段 EQ）。
//!
//! 线程模型：rodio / cpal 对象（`OutputStream` 等）只活在名为 `auralis-audio` 的线程里，
//! 命令通过 mpsc 送进去、用一次性通道回收结果；解码与 DSP 在独立的 `auralis-decode`
//! 线程完成，声卡回调只读取有界 PCM 缓冲。渲染层只跟 `AudioEngine` 交互，因此窗口隐藏、
//! WebView 挂起都不会打断播放。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rodio::{Decoder, OutputStream, OutputStreamBuilder, Source};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use super::eq::{EqHandle, EqParams, EqSource};
use super::session::{self, PlaybackSession};
use super::source::SourceReader;

/// 播放进度事件的推送间隔。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// 命令线程空闲时的轮询切片，用来更新进度/判断播完。
const IDLE_SLICE: Duration = Duration::from_millis(60);
/// 判定「自然播完」时允许的位置误差（秒）。
///
/// symphonia 估出的总时长和真实解码帧数之间可能差零点几秒（mp3 尤其明显），
/// 最后一秒内都算播到结尾；再收紧会把真正播完的歌误判成解码失败。
const END_POSITION_TOLERANCE: f64 = 1.0;
/// 默认设备检查与输出失败后的重试间隔；暂停和前台状态也参与检查。
const OUTPUT_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// 指定设备只在低频检查时枚举，避免反复激活蓝牙端点。
const SPECIFIC_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// 共享模式输出缓冲的目标时长；提高单次回调的容错空间。
const OUTPUT_BUFFER_MS: u64 = 30;

/// 歌曲结束后将结束时的 revision 交给原生队列，防止旧事件推进已经切换的曲目。
///
/// 用进程级静态量而不是塞进 `AudioEngine`：内核线程在启动时就跑起来了，注册发生在
/// `setup` 里稍晚一点，回调只需要「有就调用」，不必改内核构造参数。
static END_HOOK: OnceLock<Box<dyn Fn(u64) + Send + Sync>> = OnceLock::new();

/// 注册播完回调（只允许注册一次，重复注册会被忽略）。
pub fn set_end_hook(hook: impl Fn(u64) + Send + Sync + 'static) {
    let _ = END_HOOK.set(Box::new(hook));
}

// 解码链类型：数据源可能是 HTTP 流，也可能是本地文件（SourceReader 内部区分），
// 下游的 EQ / Speed / rodio 输出完全一样。
type Chain = rodio::source::Speed<EqSource<Decoder<SourceReader>>>;

/// 播放内核对外返回的曲目信息。
#[derive(Debug, Clone, Serialize)]
pub struct PlayInfo {
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
    #[serde(rename = "sampleRate")]
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, Default)]
struct Snapshot {
    revision: u64,
    playing: bool,
    paused: bool,
    position_secs: f64,
    duration_secs: f64,
    rate: f32,
    url: Option<String>,
    /// 渲染层/后台快捷键下发过的音量；`None` 表示本次进程内还没设置过。
    volume: Option<f32>,
    /// None 表示本次进程还未恢复输出设备设置。
    device_id: Option<String>,
    /// 当前输出流实际打开的设备名，供状态查询与排障。
    device_name: Option<String>,
    recovering_output: bool,
    /// 当前输出缓冲帧数，供状态查询与排障。
    buffer_frames: u32,
}

enum Cmd {
    Play {
        url: String,
        start_secs: f64,
        options: Option<PlayOptions>,
        reply: Sender<Result<PlayInfo, String>>,
    },
    ClaimRenderer {
        revision: u64,
        reply: Sender<Result<bool, String>>,
    },
    Pause(Sender<Result<(), String>>),
    Resume(Sender<Result<(), String>>),
    Stop,
    Seek {
        secs: f64,
        reply: Sender<Result<f64, String>>,
    },
    SetVolume(f32),
    SetRate {
        rate: f32,
        reply: Sender<Result<(), String>>,
    },
    SetDevice {
        id: String,
        reply: Sender<Result<String, String>>,
    },
    /// 排障命令：在默认设备上重建输出流。
    RestartOutput(Sender<Result<(), String>>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayOptions {
    pub paused: bool,
    pub volume: f32,
    pub rate: f32,
    pub eq_enabled: bool,
    pub eq_gains: Vec<f32>,
}

/// 渲染层持有的内核句柄。
pub struct AudioEngine {
    tx: Mutex<Sender<Cmd>>,
    snap: Arc<Mutex<Snapshot>>,
    eq: Arc<EqHandle>,
}

impl AudioEngine {
    /// 起音频线程并返回句柄。
    pub fn start(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let snap = Arc::new(Mutex::new(Snapshot {
            rate: 1.0,
            ..Snapshot::default()
        }));
        let eq = Arc::new(EqHandle::default());

        let mut worker = Worker {
            app,
            snap: snap.clone(),
            eq: eq.clone(),
            stream: None,
            session: None,
            url: None,
            duration: Duration::ZERO,
            sample_rate: 44100,
            channels: 2,
            base_secs: 0.0,
            rate: 1.0,
            volume: 1.0,
            paused: false,
            ended: true,
            device_id: String::new(),
            device_name: None,
            output_failed: Arc::new(AtomicBool::new(false)),
            buffer_frames: 0,
            recovering_output: false,
            next_output_check: Instant::now(),
            next_specific_check: Instant::now() + SPECIFIC_CHECK_INTERVAL,
            last_progress: Instant::now(),
            status_file: std::env::var("AURALIS_AUDIO_STATUS_FILE").ok(),
        };

        thread::Builder::new()
            .name("auralis-audio".into())
            .spawn(move || worker.run(rx))
            .expect("音频线程启动失败");

        Self {
            tx: Mutex::new(tx),
            snap,
            eq,
        }
    }

    fn request<T>(
        &self,
        build: impl FnOnce(Sender<Result<T, String>>) -> Cmd,
        timeout: Duration,
    ) -> Result<T, String> {
        let (tx, rx) = mpsc::channel::<Result<T, String>>();
        {
            let guard = self.tx.lock().map_err(|_| "音频线程通道损坏".to_string())?;
            guard
                .send(build(tx))
                .map_err(|_| "音频线程已退出".to_string())?;
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err("音频内核响应超时".into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("音频线程已退出".into()),
        }
    }

    pub fn play(&self, url: &str, start_secs: f64) -> Result<PlayInfo, String> {
        self.play_configured(url, start_secs, None)
    }

    fn play_configured(
        &self,
        url: &str,
        start_secs: f64,
        options: Option<PlayOptions>,
    ) -> Result<PlayInfo, String> {
        let url = url.to_string();
        self.request(
            move |reply| Cmd::Play {
                url,
                start_secs,
                options,
                reply,
            },
            Duration::from_secs(30),
        )
    }

    pub fn claim_renderer(&self, revision: u64) -> Result<bool, String> {
        self.request(
            |reply| Cmd::ClaimRenderer { revision, reply },
            Duration::from_secs(5),
        )
    }

    pub fn pause(&self) -> Result<(), String> {
        self.request(Cmd::Pause, Duration::from_secs(5))
    }

    pub fn resume(&self) -> Result<(), String> {
        self.request(Cmd::Resume, Duration::from_secs(30))
    }

    pub fn stop(&self) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Cmd::Stop);
        }
    }

    pub fn seek(&self, secs: f64) -> Result<f64, String> {
        self.request(
            move |reply| Cmd::Seek { secs, reply },
            Duration::from_secs(30),
        )
    }

    pub fn set_volume(&self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Cmd::SetVolume(volume));
        }
        // 快照在调用侧同步更新：遥控页/快捷键改完音量立刻读状态时不必等音频线程处理命令。
        if let Ok(mut snap) = self.snap.lock() {
            snap.volume = Some(volume);
        }
    }

    /// 当前内核音量；`None` 表示本次进程内还没设置过（界面可接管初始值）。
    pub fn volume(&self) -> Option<f32> {
        self.snap.lock().ok().and_then(|snap| snap.volume)
    }

    pub fn set_rate(&self, rate: f32) -> Result<(), String> {
        let rate = rate.clamp(0.25, 4.0);
        self.request(
            move |reply| Cmd::SetRate { rate, reply },
            Duration::from_secs(30),
        )
    }

    pub fn set_eq(&self, enabled: bool, gains: &[f32]) {
        self.eq.set(EqParams::from_slice(enabled, gains));
    }

    pub fn set_device(&self, id: &str) -> Result<String, String> {
        let id = id.to_string();
        self.request(
            move |reply| Cmd::SetDevice { id, reply },
            Duration::from_secs(15),
        )
    }

    fn current_device(&self) -> Option<String> {
        self.snap.lock().ok()?.device_id.clone()
    }

    pub fn status(&self) -> Value {
        let snap = self.snap.lock().map(|s| s.clone()).unwrap_or_default();
        json!({
            "revision": snap.revision,
            "playing": snap.playing,
            "paused": snap.paused,
            "positionSecs": snap.position_secs,
            "durationSecs": snap.duration_secs,
            "rate": snap.rate,
            "url": snap.url,
            "volume": snap.volume,
            "deviceId": snap.device_id,
            "deviceName": snap.device_name,
            "recoveringOutput": snap.recovering_output,
            "underruns": session::total_underruns(),
            "bufferFrames": snap.buffer_frames,
        })
    }

    /// 排障入口：在默认设备上重建输出流并保留播放位置与暂停状态。
    pub fn restart_output(&self) -> Result<(), String> {
        self.request(Cmd::RestartOutput, Duration::from_secs(30))
    }
}

struct Worker {
    app: AppHandle,
    snap: Arc<Mutex<Snapshot>>,
    eq: Arc<EqHandle>,
    stream: Option<OutputStream>,
    session: Option<PlaybackSession>,
    url: Option<String>,
    duration: Duration,
    /// 解码器给的采样率与声道数（用于回报给渲染层）。
    sample_rate: u32,
    channels: u16,
    /// 当前链从哪一秒开始（重建/跳转后计数归零，用它换算真实进度）。
    base_secs: f64,
    rate: f32,
    volume: f32,
    paused: bool,
    ended: bool,
    device_id: String,
    /// 当前输出流实际打开的设备名：切换设备前用它判断「目标其实是同一台」，
    /// 避免蓝牙端点因为枚举序号变化被无谓地重建（重建会让声音停几秒）。
    device_name: Option<String>,
    /// 每条输出流独立持有错误标志；旧流的迟到回调不会污染新流。
    output_failed: Arc<AtomicBool>,
    /// 当前输出流的缓冲帧数；0 表示回退到系统默认周期。
    buffer_frames: u32,
    recovering_output: bool,
    next_output_check: Instant,
    next_specific_check: Instant,
    last_progress: Instant,
    /// 排障用：设置 AURALIS_AUDIO_STATUS_FILE 时，把播放状态按 250ms 写进该文件。
    status_file: Option<String>,
}

/// 输出队列耗尽的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopKind {
    /// 自然播完（位置到了已知时长的结尾）。
    Finished,
    /// 异常中止（解码错误 / 网络中断 / 时长未知的流提前断开）。
    Aborted,
}

/// 判断一次「输出队列耗尽」是自然播完还是异常中止。
///
/// 判定线：**时长已知（> 0）且已播放位置进入结尾 1 秒以内** 才算自然播完；
/// 其余（含时长未知的流、位置远离结尾）一律视为异常中止。
fn classify_stop(duration_secs: f64, position_secs: f64) -> StopKind {
    if duration_secs > 0.0 && position_secs >= duration_secs - END_POSITION_TOLERANCE {
        StopKind::Finished
    } else {
        StopKind::Aborted
    }
}

impl Worker {
    fn run(&mut self, rx: mpsc::Receiver<Cmd>) {
        loop {
            match rx.recv_timeout(IDLE_SLICE) {
                Ok(cmd) => self.handle(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
        }
        self.stop_playback();
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Play {
                url,
                start_secs,
                options,
                reply,
            } => {
                let result = if let Some(options) = options {
                    self.volume = options.volume.clamp(0.0, 1.0);
                    self.rate = if options.rate.is_finite() && options.rate > 0.0 {
                        options.rate
                    } else {
                        1.0
                    };
                    self.eq
                        .set(EqParams::from_slice(options.eq_enabled, &options.eq_gains));
                    if let Ok(mut snap) = self.snap.lock() {
                        snap.volume = Some(self.volume);
                    }
                    self.stop_playback();
                    let result = self.open_chain(&url, start_secs.max(0.0), options.paused);
                    self.emit_state();
                    result
                } else {
                    self.play(&url, start_secs)
                };
                let _ = reply.send(result);
            }
            Cmd::ClaimRenderer { revision, reply } => {
                let matches = self
                    .snap
                    .lock()
                    .map(|snap| snap.revision == revision)
                    .unwrap_or(false);
                if matches {
                    crate::webview_ext::set_renderer_ready(true);
                }
                let _ = reply.send(Ok(matches));
            }
            Cmd::Pause(reply) => {
                let result = self.pause();
                let _ = reply.send(result);
            }
            Cmd::Resume(reply) => {
                let result = self.resume();
                let _ = reply.send(result);
            }
            Cmd::Stop => {
                if self.url.is_some() {
                    self.update_lyric_final_position(self.position_secs());
                }
                self.stop_playback();
                self.emit_state();
            }
            Cmd::Seek { secs, reply } => {
                let result = self.seek(secs);
                let _ = reply.send(result);
            }
            Cmd::SetVolume(volume) => {
                self.volume = volume;
                if let Some(session) = &self.session {
                    session.set_volume(volume);
                }
                self.emit_state();
            }
            Cmd::SetRate { rate, reply } => {
                let result = self.set_rate(rate);
                let _ = reply.send(result);
            }
            Cmd::SetDevice { id, reply } => {
                let result = self.set_device(&id).map(|()| self.sync_device_selection());
                let _ = reply.send(result);
            }
            Cmd::RestartOutput(reply) => {
                let _ = reply.send(self.restart_output());
            }
        }
    }

    fn play(&mut self, url: &str, start_secs: f64) -> Result<PlayInfo, String> {
        self.stop_playback();
        self.open_chain(url, start_secs.max(0.0), false)?;
        self.emit_state();
        let info = self.info();
        Ok(info)
    }

    fn info(&self) -> PlayInfo {
        PlayInfo {
            duration_ms: self.duration.as_millis() as u64,
            sample_rate: self.sample_rate,
            channels: self.channels,
        }
    }

    fn is_playing(&self) -> bool {
        self.session.is_some() && !self.paused && !self.recovering_output
    }

    /// 打开数据源并构造解码链；定位与格式识别仍在命令线程完成。
    fn build_chain(
        &self,
        url: &str,
        start_secs: f64,
    ) -> Result<(Chain, Duration, u32, u16), String> {
        let reader = SourceReader::open_cached(&self.app, url)?;
        let mut decoder = reader
            .into_decoder()
            .map_err(|e| format!("解码器初始化失败: {e}"))?;

        let duration = decoder.total_duration().unwrap_or(Duration::ZERO);
        let sample_rate = decoder.sample_rate();
        let channels = decoder.channels();

        if start_secs > 0.5 {
            decoder
                .try_seek(Duration::from_secs_f64(start_secs))
                .map_err(|e| format!("跳转失败: {e}"))?;
        }

        let eq_source = EqSource::new(decoder, self.eq.clone());
        let chain: Chain = eq_source.speed(self.rate);
        Ok((chain, duration, sample_rate, channels))
    }

    fn start_session(
        &self,
        chain: Chain,
        output: &OutputStream,
        paused: bool,
    ) -> Result<PlaybackSession, String> {
        let config = output.config();
        PlaybackSession::start(
            chain,
            config.channel_count(),
            config.sample_rate(),
            self.volume,
            paused,
            output.mixer(),
        )
    }

    /// 建解码链并挂到输出上；`start_secs` 是媒体时间（秒）。
    fn open_chain(&mut self, url: &str, start_secs: f64, paused: bool) -> Result<PlayInfo, String> {
        self.session = None;
        self.ensure_stream()?;
        let (chain, duration, sample_rate, channels) = self.build_chain(url, start_secs)?;
        let Some(stream) = &self.stream else {
            return Err("音频输出未就绪".into());
        };
        let session = self.start_session(chain, stream, paused)?;

        self.session = Some(session);
        self.url = Some(url.to_string());
        self.duration = duration;
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.base_secs = start_secs;
        self.paused = paused;
        self.ended = false;
        self.recovering_output = false;
        self.next_output_check = Instant::now() + OUTPUT_CHECK_INTERVAL;
        self.next_specific_check = Instant::now() + SPECIFIC_CHECK_INTERVAL;
        self.last_progress = Instant::now();
        self.update_snapshot(start_secs);

        Ok(PlayInfo {
            duration_ms: duration.as_millis() as u64,
            sample_rate,
            channels,
        })
    }

    fn ensure_stream(&mut self) -> Result<(), String> {
        let default_changed = self.device_id.is_empty()
            && default_output_label().is_some_and(|name| Some(name) != self.device_name);
        if self.stream.is_some() && !self.output_failed.load(Ordering::Acquire) && !default_changed
        {
            return Ok(());
        }
        let output = open_output(&self.device_id)?;
        println!(
            "[audio] 输出流已打开 sr={} ch={} buffer_frames={} device={}",
            output.stream.config().sample_rate(),
            output.stream.config().channel_count(),
            output.buffer_frames,
            output.name
        );
        self.device_id = output.id;
        self.device_name = Some(output.name);
        self.output_failed = output.failed;
        self.buffer_frames = output.buffer_frames;
        self.stream = Some(output.stream);
        self.sync_device_selection();
        if let Ok(mut snap) = self.snap.lock() {
            snap.device_name = self.device_name.clone();
        }
        Ok(())
    }

    fn pause(&mut self) -> Result<(), String> {
        if let Some(session) = &self.session {
            session.pause();
        }
        if self.url.is_some() {
            self.paused = true;
            self.emit_state();
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        if self.url.is_none() {
            return Err("没有可继续播放的歌曲".into());
        }
        let default_changed = self.device_id.is_empty()
            && default_output_label().is_some_and(|name| Some(name) != self.device_name);
        if self.output_failed.load(Ordering::Acquire)
            || self.recovering_output
            || self.stream.is_none()
            || self.session.is_none()
            || default_changed
        {
            self.begin_output_recovery();
            self.paused = false;
            let result = self.rebuild_output(&self.device_id.clone());
            if result.is_err() {
                self.next_output_check = Instant::now() + OUTPUT_CHECK_INTERVAL;
                self.emit_state();
            }
            return result;
        }
        if let Some(session) = &self.session {
            session.resume();
            self.paused = false;
            self.ended = false;
            self.last_progress = Instant::now();
            self.emit_state();
        }
        Ok(())
    }

    fn stop_playback(&mut self) {
        self.session = None;
        self.url = None;
        self.duration = Duration::ZERO;
        self.base_secs = 0.0;
        self.paused = false;
        self.ended = true;
        self.recovering_output = false;
        if let Ok(mut snap) = self.snap.lock() {
            // 停播后保留音量和输出设备设置，供下次播放与窗口重建沿用。
            let volume = snap.volume;
            let revision = snap.revision.wrapping_add(1);
            let device_id = snap.device_id.take();
            let device_name = snap.device_name.take();
            *snap = Snapshot {
                revision,
                rate: self.rate,
                volume,
                device_id,
                device_name,
                ..Snapshot::default()
            };
        }
    }

    fn seek(&mut self, secs: f64) -> Result<f64, String> {
        let Some(url) = self.url.clone() else {
            return Ok(0.0);
        };
        let target = secs.max(0.0).min(self.duration_secs());
        if self.recovering_output {
            self.base_secs = target;
            self.emit_state();
            return Ok(target);
        }
        let was_paused = self.paused;
        self.open_chain(&url, target, was_paused)?;
        self.emit_state();
        Ok(target)
    }

    fn set_rate(&mut self, rate: f32) -> Result<(), String> {
        // 窗口恢复或重复设置同一倍速时保留正在输出的播放链。
        if rate == self.rate {
            return Ok(());
        }
        let old = self.rate;
        let position = self.position_secs();
        self.rate = rate;
        if self.recovering_output {
            self.update_snapshot(position);
            return Ok(());
        }
        if self.session.is_none() {
            self.update_snapshot(0.0);
            return Ok(());
        }
        let Some(url) = self.url.clone() else {
            return Ok(());
        };
        let was_paused = self.paused;
        if let Err(err) = self.open_chain(&url, position, was_paused) {
            self.rate = old;
            return Err(err);
        }
        self.emit_state();
        Ok(())
    }

    fn set_device(&mut self, id: &str) -> Result<(), String> {
        let id = if id == "default" { "" } else { id };
        let failed = self.output_failed.load(Ordering::Acquire)
            || self.recovering_output
            || (id.is_empty()
                && default_output_label().is_some_and(|name| Some(name) != self.device_name));
        if id == self.device_id && !failed {
            return Ok(());
        }
        let (next, target_name) = if id.is_empty() {
            (
                String::new(),
                self.stream.as_ref().and_then(|_| default_output_label()),
            )
        } else {
            let name = device_label(&resolve_output_device(id)?);
            (name.clone(), Some(name))
        };
        if next == self.device_id && !failed {
            return Ok(());
        }
        // 目标与当前实际打开的是同一台设备（例如旧序号恰好指向同一台）：
        // 只更新记录，不重建输出流——重建会让蓝牙端点重新协商，声音一停就是几秒。
        if target_name.is_some() && self.device_name == target_name && !failed {
            self.device_id = next;
            return Ok(());
        }
        if self.url.is_none() {
            self.stream = None;
            self.device_name = None;
            self.device_id = next;
            return Ok(());
        }
        self.rebuild_output(&next)
    }

    fn restart_output(&mut self) -> Result<(), String> {
        self.rebuild_output("")
    }

    /// 先准备新播放链（含定位），成功后替换输出；失败时保留旧输出。
    fn rebuild_output(&mut self, device_id: &str) -> Result<(), String> {
        let Some(url) = self.url.clone() else {
            return Ok(());
        };
        let was_paused = self.paused;
        let position = self.position_secs();
        let (chain, duration, sample_rate, channels) = self.build_chain(&url, position)?;
        let output = open_output(device_id)?;
        // 新链保持暂停：既避免新旧输出短暂叠加，也让解码线程先把缓冲填满。
        let session = self.start_session(chain, &output.stream, true)?;
        if output.failed.load(Ordering::Acquire) {
            return Err("新音频输出已失效，等待设备就绪后重试".into());
        }

        // 新链已经就绪：从这里开始替换旧输出流，不再有失败分支。
        self.stream = Some(output.stream);
        self.session = Some(session);
        self.device_id = output.id;
        self.device_name = Some(output.name);
        self.output_failed = output.failed;
        self.buffer_frames = output.buffer_frames;
        self.recovering_output = false;
        self.duration = duration;
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.base_secs = position;
        self.paused = was_paused;
        self.ended = false;
        self.last_progress = Instant::now();
        self.next_output_check = Instant::now() + OUTPUT_CHECK_INTERVAL;
        self.next_specific_check = Instant::now() + SPECIFIC_CHECK_INTERVAL;
        if !was_paused {
            if let Some(session) = &self.session {
                session.resume();
            }
        }
        self.sync_device_selection();
        if let Ok(mut snap) = self.snap.lock() {
            snap.device_name = self.device_name.clone();
        }
        self.emit_state();
        println!("[audio] 输出设备已重建，从 {position:.1}s 续播");
        Ok(())
    }

    fn begin_output_recovery(&mut self) {
        if self.recovering_output {
            return;
        }
        let position = self.position_secs();
        self.session = None;
        self.base_secs = position;
        self.recovering_output = true;
        self.next_output_check = Instant::now();
        self.emit_state();
    }

    /// 所有窗口状态与暂停期间都检查；输出错误标志不依赖设备名是否变化。
    fn check_output(&mut self) {
        if self.url.is_none() {
            return;
        }
        if self.output_failed.load(Ordering::Acquire) {
            self.begin_output_recovery();
        }
        let now = Instant::now();
        if now < self.next_output_check {
            return;
        }
        self.next_output_check = now + OUTPUT_CHECK_INTERVAL;
        let mut target = self.device_id.clone();
        let changed = if target.is_empty() {
            default_output_label().is_some_and(|name| Some(name) != self.device_name)
        } else if now >= self.next_specific_check {
            self.next_specific_check = now + SPECIFIC_CHECK_INTERVAL;
            let missing = output_devices()
                .map(|devices| {
                    !devices
                        .iter()
                        .any(|device| Some(device_label(device)) == self.device_name)
                })
                .unwrap_or(false);
            if missing {
                target.clear();
            }
            missing
        } else {
            false
        };
        if self.recovering_output || changed {
            if let Err(err) = self.rebuild_output(&target) {
                eprintln!("[audio] 恢复输出失败，保留歌曲和位置稍后重试: {err}");
            }
            // 打开设备、解码和定位都可能耗时，间隔从本次尝试完成后计算。
            self.next_output_check = Instant::now() + OUTPUT_CHECK_INTERVAL;
        }
    }

    fn sync_device_selection(&self) -> String {
        let id = if self.device_id.is_empty() {
            "default".into()
        } else {
            self.device_id.clone()
        };
        let changed = if let Ok(mut snap) = self.snap.lock() {
            let changed = snap.device_id.as_deref() != Some(id.as_str());
            snap.device_id = Some(id.clone());
            changed
        } else {
            false
        };
        if changed {
            let _ = self.app.emit("ipc:audio-output-changed", &id);
        }
        id
    }

    fn duration_secs(&self) -> f64 {
        self.duration.as_secs_f64()
    }

    fn position_secs(&self) -> f64 {
        if self.recovering_output {
            return self.base_secs;
        }
        match &self.session {
            Some(session) => {
                self.base_secs
                    + session.frames_played() as f64 / session.output_rate() as f64
                        * self.rate as f64
            }
            None => 0.0,
        }
    }

    fn update_snapshot(&mut self, position: f64) {
        let playing = self.is_playing();
        if let Ok(mut snap) = self.snap.lock() {
            snap.playing = playing;
            snap.paused = self.paused;
            snap.position_secs = position;
            snap.duration_secs = self.duration_secs();
            snap.rate = self.rate;
            snap.url = self.url.clone();
            snap.recovering_output = self.recovering_output;
            snap.buffer_frames = self.buffer_frames;
        }
    }

    fn tick(&mut self) {
        self.check_output();
        if self.session.is_none() || self.recovering_output {
            return;
        }
        let position = self.position_secs();
        let duration = self.duration_secs();

        // 解码线程写完且缓冲已全部输出才判定结束；按位置区分自然播完与异常中止。
        if !self.paused && !self.ended {
            let drained = self
                .session
                .as_ref()
                .map(PlaybackSession::is_drained)
                .unwrap_or(true);
            if drained {
                let kind = classify_stop(duration, position);
                self.finish_playback(kind, position);
                return;
            }
        }

        self.update_snapshot(position);

        if !self.paused && self.last_progress.elapsed() >= PROGRESS_INTERVAL {
            self.last_progress = Instant::now();
            let status = json!({
                "type": "progress",
                "positionSecs": position,
                "durationSecs": duration,
                "playing": true,
                "rate": self.rate,
            });
            self.emit(&status);
            crate::desktop::lyric::on_playback_changed(&self.app, &status);
            self.dump_status(position);
        }
    }

    /// 输出队列耗尽后的收尾：区分自然播完 / 异常中止，更新快照并通知。
    ///
    /// 两条路径都清掉 `self.url` 和快照里的 `url`：界面重建时 `audioService`
    /// 只认「快照里有 url」才会接管内核，残留旧地址会把「已经停止」当成「暂停」接管。
    fn finish_playback(&mut self, kind: StopKind, position: f64) {
        self.ended = true;
        self.paused = false;
        self.recovering_output = false;
        let duration = self.duration_secs();
        let final_position = match kind {
            StopKind::Finished => duration.max(position),
            StopKind::Aborted => position,
        };
        self.session = None;
        self.url = None;
        let revision = if let Ok(mut snap) = self.snap.lock() {
            snap.playing = false;
            snap.revision = snap.revision.wrapping_add(1);
            snap.paused = false;
            snap.position_secs = final_position;
            snap.duration_secs = duration;
            snap.url = None;
            snap.recovering_output = false;
            snap.revision
        } else {
            return;
        };

        self.update_lyric_final_position(final_position);
        match kind {
            StopKind::Finished => {
                self.emit(&json!({ "type": "end" }));
                self.call_end_hook(revision);
            }
            StopKind::Aborted => {
                self.emit(&json!({
                    "type": "error",
                    "message": "播放中断（解码或网络错误）",
                }));
                self.call_end_hook(revision);
            }
        }
        self.dump_status(final_position);
    }

    fn update_lyric_final_position(&self, position: f64) {
        crate::desktop::lyric::on_playback_changed(
            &self.app,
            &json!({"type": "finished", "positionSecs": position, "rate": self.rate}),
        );
    }

    /// 通知「一首歌结束」的回调；没有注册时什么都不做。
    fn call_end_hook(&self, revision: u64) {
        if let Some(hook) = END_HOOK.get() {
            hook(revision);
        }
    }

    fn emit_state(&mut self) {
        let position = self.position_secs();
        self.update_snapshot(position);
        if let Ok(mut snap) = self.snap.lock() {
            snap.revision = snap.revision.wrapping_add(1);
        }
        self.dump_status(position);
        if let Some(state) = self.app.try_state::<crate::AppState>() {
            let playing = self.is_playing();
            let changed = if let Ok(mut value) = state.playing.lock() {
                let changed = *value != playing;
                *value = playing;
                changed
            } else {
                false
            };
            if changed {
                let app = self.app.clone();
                let _ = self
                    .app
                    .run_on_main_thread(move || crate::desktop::tray::refresh(&app));
            }
        }
        let status = json!({
            "type": "state",
            "rate": self.rate,
            "playing": self.is_playing(),
            "paused": self.paused,
            "recoveringOutput": self.recovering_output,
            "positionSecs": position,
            "durationSecs": self.duration_secs(),
        });
        self.emit(&status);
        crate::desktop::lyric::on_playback_changed(&self.app, &status);
    }

    /// 排障用状态落盘（只在 AURALIS_AUDIO_STATUS_FILE 设置时生效）。
    fn dump_status(&self, position: f64) {
        let Some(path) = &self.status_file else {
            return;
        };
        let payload = json!({
            "playing": self.is_playing(),
            "paused": self.paused,
            "recoveringOutput": self.recovering_output,
            "positionSecs": position,
            "durationSecs": self.duration_secs(),
            "rate": self.rate,
            "url": self.url,
            "underruns": session::total_underruns(),
            "bufferFrames": self.buffer_frames,
        });
        if let Err(err) = std::fs::write(path, payload.to_string()) {
            eprintln!("[audio] 状态文件写入失败: {err}");
        }
    }

    fn emit(&self, payload: &Value) {
        if let Err(err) = self.app.emit("audio:event", payload.clone()) {
            eprintln!("[audio] 事件发送失败: {err}");
        }
    }
}

struct OpenedOutput {
    stream: OutputStream,
    id: String,
    name: String,
    failed: Arc<AtomicBool>,
    buffer_frames: u32,
}

fn open_output_device(device: rodio::Device, specific: bool) -> Result<OpenedOutput, String> {
    use rodio::cpal::traits::DeviceTrait;
    let name = device_label(&device);
    let failed = Arc::new(AtomicBool::new(false));
    let callback_flag = failed.clone();
    let config = device
        .default_output_config()
        .map_err(|err| format!("读取音频输出配置失败: {err}"))?;
    let buffer_frames =
        (config.sample_rate().0 as u64 * OUTPUT_BUFFER_MS / 1000).clamp(256, 8192) as u32;
    let stream = OutputStreamBuilder::default()
        .with_device(device)
        .with_supported_config(&config)
        .with_buffer_size(rodio::cpal::BufferSize::Fixed(buffer_frames))
        .with_error_callback(move |err| {
            // WASAPI 在设备失效后可能终止输出线程；这里只置位，由 auralis-audio 重建。
            callback_flag.store(true, Ordering::Release);
            eprintln!("[audio] 输出流失效: {err}");
        })
        .open_stream_or_fallback()
        .map_err(|err| format!("打开音频输出失败: {err}"))?;
    let actual_buffer = match stream.config().buffer_size() {
        rodio::cpal::BufferSize::Fixed(frames) => *frames,
        rodio::cpal::BufferSize::Default => 0,
    };
    if actual_buffer == 0 {
        eprintln!("[audio] 固定输出缓冲不可用，已回退为系统默认周期");
    }
    Ok(OpenedOutput {
        stream,
        id: if specific {
            name.clone()
        } else {
            String::new()
        },
        name,
        failed,
        buffer_frames: actual_buffer,
    })
}

fn open_output(id: &str) -> Result<OpenedOutput, String> {
    if !id.is_empty() {
        match resolve_output_device(id).and_then(|device| open_output_device(device, true)) {
            Ok(output) => return Ok(output),
            Err(err) => eprintln!("[audio] 指定输出不可用（{err}），尝试系统默认输出"),
        }
    }
    use rodio::cpal::traits::HostTrait;
    let device = rodio::cpal::default_host()
        .default_output_device()
        .ok_or_else(|| "系统默认输出设备尚未就绪".to_string())?;
    // 只在选定的默认端点上尝试不同格式，避免静默切到其它设备后仍记录成默认设备。
    open_output_device(device, false)
}

/// 枚举输出设备；渲染层用设备名当 id（枚举序号会随蓝牙重连、端点增减漂移，
/// 存下来再切会切错设备或误判「设备消失」）。
fn output_devices() -> Result<Vec<rodio::Device>, String> {
    let host = rodio::cpal::default_host();
    use rodio::cpal::traits::HostTrait;
    let devices = host
        .output_devices()
        .map_err(|e| format!("枚举输出设备失败: {e}"))?
        .collect::<Vec<_>>();
    Ok(devices)
}

fn device_label(device: &rodio::Device) -> String {
    use rodio::cpal::traits::DeviceTrait;
    device.name().unwrap_or_else(|_| "未知设备".into())
}

/// 系统默认输出设备的名称（拿不到就返回 None，按名字比较时自然跳过）。
fn default_output_label() -> Option<String> {
    use rodio::cpal::traits::HostTrait;
    rodio::cpal::default_host()
        .default_output_device()
        .map(|device| device_label(&device))
}

/// 把渲染层存的设备 id 解析成实际设备。
///
/// 现行 id 是设备名，先按名称精确匹配；旧配置里存的枚举序号（纯数字）按序号兜底，
/// 保证升级前的选择仍然可用。
fn resolve_output_device(id: &str) -> Result<rodio::Device, String> {
    let devices = output_devices()?;
    if let Some(device) = devices.iter().find(|device| device_label(device) == id) {
        return Ok(device.clone());
    }
    if let Ok(index) = id.parse::<usize>() {
        if let Some(device) = devices.get(index) {
            return Ok(device.clone());
        }
    }
    Err(format!("输出设备不存在: {id}"))
}

// ============================================================================
// Tauri 命令
// ============================================================================

#[tauri::command]
pub async fn audio_probe(app: tauri::AppHandle, url: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || probe_blocking_cached(&app, &url))
        .await
        .map_err(|e| e.to_string())?
}

/// 播放前的探测：命中磁盘缓存时直接读本地文件（快、可用），未命中照旧拉流。
/// 探测不写缓存——只为拿时长就把整首歌下到盘上不划算，真正播放时再边读边写。
fn probe_blocking_cached(app: &tauri::AppHandle, url: &str) -> Result<Value, String> {
    probe_reader(SourceReader::open_if_cached(app, url)?)
}

/// 不带缓存命中判断的探测（单测用；正式命令走 `probe_blocking_cached`）。
#[cfg(test)]
fn probe_blocking(url: &str) -> Result<Value, String> {
    // 本地文件与在线流用同一个数据源抽象，时长探测同样交给 symphonia，
    // 这样本地歌曲的时长、采样率、声道数与在线歌曲完全一致。
    probe_reader(SourceReader::open(url)?)
}

/// 真正读元数据的一步；两种探测入口（带缓存 / 不带）共用。
fn probe_reader(reader: SourceReader) -> Result<Value, String> {
    let decoder = reader
        .into_decoder()
        .map_err(|e| format!("无法解码音频: {e}"))?;
    Ok(json!({
        "durationMs": decoder.total_duration().map(|d| d.as_millis() as u64).unwrap_or(0),
        "sampleRate": decoder.sample_rate(),
        "channels": decoder.channels(),
    }))
}

#[tauri::command]
pub async fn audio_play(
    app: AppHandle,
    state: State<'_, Arc<AudioEngine>>,
    url: String,
    start_secs: Option<f64>,
    options: Option<PlayOptions>,
    track: Option<Value>,
) -> Result<Value, String> {
    let engine = state.inner().clone();
    let generation = crate::desktop::playback::invalidate();
    tauri::async_runtime::spawn_blocking(move || {
        let _commit = crate::desktop::playback::lock()?;
        if generation != crate::desktop::playback::generation() {
            return Err("播放请求已失效".into());
        }
        let info = engine.play_configured(&url, start_secs.unwrap_or(0.0), options)?;
        if let Some(track) = track {
            crate::desktop::queue::note_played(&app, &track);
            let state = app.state::<crate::AppState>();
            if let Ok(mut slot) = state.now_playing.lock() {
                *slot = Some(track);
            }
            crate::desktop::lyric::on_song_changed(&app);
            crate::desktop::tray::refresh(&app);
        }
        Ok(serde_json::to_value(info).unwrap_or(Value::Null))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_pause(state: State<'_, Arc<AudioEngine>>) -> Result<(), String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.pause())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_resume(state: State<'_, Arc<AudioEngine>>) -> Result<Value, String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine.resume()?;
        Ok(engine.status())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_stop(state: State<'_, Arc<AudioEngine>>) -> Result<(), String> {
    let generation = crate::desktop::playback::invalidate();
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _commit = crate::desktop::playback::lock()?;
        if generation != crate::desktop::playback::generation() {
            return Ok(());
        }
        engine.stop();
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn audio_seek(state: State<'_, Arc<AudioEngine>>, secs: f64) -> Result<Value, String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine
            .seek(secs)
            .map(|position| json!({ "positionSecs": position }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_set_volume(
    state: State<'_, Arc<AudioEngine>>,
    volume: f32,
) -> Result<(), String> {
    state.inner().set_volume(volume);
    Ok(())
}

#[tauri::command]
pub async fn audio_set_rate(state: State<'_, Arc<AudioEngine>>, rate: f32) -> Result<(), String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.set_rate(rate))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_set_eq(
    state: State<'_, Arc<AudioEngine>>,
    enabled: bool,
    gains: Vec<f32>,
) -> Result<(), String> {
    state.inner().set_eq(enabled, &gains);
    Ok(())
}

#[tauri::command]
pub async fn audio_devices(state: State<'_, Arc<AudioEngine>>) -> Result<Value, String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let devices = output_devices()?;
        let default_name = {
            use rodio::cpal::traits::HostTrait;
            rodio::cpal::default_host()
                .default_output_device()
                .map(|d| device_label(&d))
        };
        let list: Vec<Value> = devices
            .iter()
            .map(|device| {
                let label = device_label(device);
                json!({
                    "id": label,
                    "label": label,
                    "isDefault": default_name.as_deref() == Some(label.as_str()),
                })
            })
            .collect();
        Ok(json!({ "devices": list, "currentId": engine.current_device() }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_set_device(
    state: State<'_, Arc<AudioEngine>>,
    device_id: String,
) -> Result<String, String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.set_device(&device_id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_status(state: State<'_, Arc<AudioEngine>>) -> Result<Value, String> {
    Ok(state.inner().status())
}

#[cfg(test)]
mod tests {
    use super::{
        classify_stop, probe_blocking, Snapshot, StopKind, Worker, OUTPUT_CHECK_INTERVAL,
        SPECIFIC_CHECK_INTERVAL,
    };
    use crate::audio::eq::EqHandle;
    use crate::audio::session::PlaybackSession;
    use crate::audio::source::write_test_wav;
    use rodio::buffer::SamplesBuffer;
    use rodio::mixer::{mixer, MixerSource};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tauri::Manager;

    #[cfg(windows)]
    #[test]
    fn renderer_claim_rejects_snapshot_after_playback_finished() {
        let app = tauri::Builder::default()
            .any_thread()
            .build(tauri::generate_context!())
            .unwrap();
        let (mut worker, _samples) = test_worker(app.handle(), 1.0, false);
        let stale_revision = worker.snap.lock().unwrap().revision;
        worker.finish_playback(StopKind::Finished, 10.0);
        let (reply, result) = std::sync::mpsc::channel();
        worker.handle(super::Cmd::ClaimRenderer {
            revision: stale_revision,
            reply,
        });
        assert!(!result.recv().unwrap().unwrap());
        assert!(worker.snap.lock().unwrap().url.is_none());
    }

    /// 模拟声卡回调：解码线程完成预缓冲后应能取到非静音样本。
    #[cfg(windows)]
    fn next_audible(samples: &mut MixerSource) -> bool {
        for _ in 0..5_000 {
            if samples.next().is_some_and(|sample| sample != 0.0) {
                for _ in 0..300 {
                    let _ = samples.next();
                }
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    #[cfg(windows)]
    fn test_worker(app: &tauri::AppHandle, rate: f32, paused: bool) -> (Worker, MixerSource) {
        crate::desktop::lyric::init(app);
        let (controller, samples) = mixer(1, 8_000);
        let session = PlaybackSession::start(
            SamplesBuffer::new(1, 8_000, vec![0.5; 80_000]),
            1,
            8_000,
            0.5,
            paused,
            &controller,
        )
        .expect("创建测试会话失败");
        let worker = Worker {
            app: app.clone(),
            snap: Arc::new(Mutex::new(Snapshot {
                rate,
                ..Snapshot::default()
            })),
            eq: Arc::new(EqHandle::default()),
            stream: None,
            session: Some(session),
            url: Some("local:///C:/definitely-not-here/rate-test.wav".into()),
            duration: Duration::from_secs(10),
            sample_rate: 8_000,
            channels: 1,
            base_secs: 2.0,
            rate,
            volume: 0.5,
            paused,
            ended: false,
            device_id: String::new(),
            device_name: None,
            output_failed: Arc::new(AtomicBool::new(false)),
            buffer_frames: 0,
            recovering_output: false,
            next_output_check: Instant::now() + OUTPUT_CHECK_INTERVAL,
            next_specific_check: Instant::now() + SPECIFIC_CHECK_INTERVAL,
            last_progress: Instant::now(),
            status_file: None,
        };
        (worker, samples)
    }

    /// 离线验证重复倍速、设备失效和恢复失败时歌曲、位置及暂停状态不会丢失。
    #[cfg(windows)]
    #[test]
    fn preserves_playback_state_during_rate_repeats_and_output_failures() {
        let app = tauri::Builder::default()
            .any_thread()
            .build(tauri::generate_context!())
            .expect("创建测试应用失败");

        for rate in [1.0, 1.5] {
            for paused in [false, true] {
                let (mut worker, mut samples) = test_worker(app.handle(), rate, paused);
                if !paused {
                    assert!(next_audible(&mut samples));
                }
                let position = worker.position_secs();
                let session = worker
                    .session
                    .as_ref()
                    .expect("现有会话应保留")
                    .instance_id();
                worker.set_rate(rate).expect("相同倍速应直接成功");
                assert!(worker.stream.is_none(), "不应重新打开系统输出流");
                assert_eq!(
                    worker
                        .session
                        .as_ref()
                        .expect("现有会话应保留")
                        .instance_id(),
                    session
                );
                assert_eq!(worker.position_secs(), position);
                let session = worker.session.as_ref().expect("现有会话应保留");
                assert_eq!(session.is_paused(), paused);
                session.resume();
                // 非暂停时暂停位应解除，源保持可用并继续输出样本。
                assert!(next_audible(&mut samples));
            }
        }

        for paused in [false, true] {
            let (mut worker, mut samples) = test_worker(app.handle(), 1.5, paused);
            if !paused {
                assert!(next_audible(&mut samples));
            }
            let url = worker.url.clone();
            let position = worker.position_secs();
            worker.device_name = Some("同名蓝牙耳机".into());
            worker.output_failed.store(true, Ordering::Release);
            // 错误发生在播放/暂停期间都必须进入恢复；源不可打开则保留旧状态重试。
            worker.check_output();
            assert!(worker.recovering_output);
            assert_eq!(worker.paused, paused);
            assert_eq!(worker.position_secs(), position);
            assert_eq!(worker.url, url);
            assert!(!worker.ended);
            {
                let status = worker.snap.lock().unwrap();
                assert!(!status.playing);
                assert!(status.recovering_output);
            }
            worker.set_rate(0.75).unwrap();
            assert_eq!(worker.position_secs(), position);
            worker.seek(5.0).unwrap();
            assert_eq!(worker.position_secs(), 5.0);
            worker.pause().unwrap();
            assert!(worker.paused);
            worker.check_output();
            assert_eq!(worker.position_secs(), 5.0);
            worker.stop_playback();
            worker.check_output();
            assert!(!worker.recovering_output);
            assert!(worker.url.is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn pending_buffer_is_not_treated_as_finished() {
        let app = tauri::Builder::default()
            .any_thread()
            .build(tauri::generate_context!())
            .unwrap();
        let (mut worker, mut samples) = test_worker(app.handle(), 1.0, false);
        let position = worker.position_secs();
        let session = worker.session.as_ref().unwrap().instance_id();

        // 预缓冲尚未输出时，状态检查不应把会话当成播放结束。
        worker.tick();
        assert!(!worker.ended);
        assert!(!worker.recovering_output);
        assert_eq!(worker.position_secs(), position);
        assert!(next_audible(&mut samples));
        worker.tick();
        assert!(!worker.ended);
        assert_eq!(worker.session.as_ref().unwrap().instance_id(), session);
        assert!(worker.position_secs() > position);
    }

    /// 使用本机默认 WASAPI 输出（静音）验证错误后重建；不依赖蓝牙耳机实际断连。
    #[cfg(windows)]
    #[test]
    #[ignore = "需要本机可用的默认音频输出"]
    fn recovers_invalidated_output_on_real_device() {
        use std::io::{Seek, SeekFrom, Write};
        let app = tauri::Builder::default()
            .any_thread()
            .build(tauri::generate_context!())
            .unwrap();
        let path = std::env::temp_dir().join(format!(
            "auralis-output-recovery-{}.wav",
            std::process::id()
        ));
        write_test_wav(&path);
        app.manage(crate::media::permissions::DirectoryGrants::for_test(
            path.parent().unwrap().to_path_buf(),
        ));
        {
            let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            let bytes = 8_000u32 * 2 * 60;
            file.set_len(44 + bytes as u64).unwrap();
            file.seek(SeekFrom::Start(4)).unwrap();
            file.write_all(&(36 + bytes).to_le_bytes()).unwrap();
            file.seek(SeekFrom::Start(40)).unwrap();
            file.write_all(&bytes.to_le_bytes()).unwrap();
        }
        for paused in [false, true] {
            let (mut worker, _samples) = test_worker(app.handle(), 1.5, paused);
            worker.volume = 0.0;
            let url = path.to_string_lossy().to_string();
            worker.open_chain(&url, 2.0, paused).unwrap();
            let old_flag = worker.output_failed.clone();
            old_flag.store(true, Ordering::Release);
            worker.check_output();
            assert!(!worker.recovering_output);
            assert_eq!(worker.paused, paused);
            assert_eq!(worker.rate, 1.5);
            assert!(!Arc::ptr_eq(&old_flag, &worker.output_failed));
            assert!((worker.position_secs() - 2.0).abs() < 1.0);
            assert_eq!(
                worker.session.as_ref().unwrap().is_paused(),
                paused,
                "重建后应保持原有暂停状态"
            );
            let position = worker.position_secs();
            std::thread::sleep(Duration::from_millis(200));
            if paused {
                assert_eq!(worker.position_secs(), position);
            } else {
                assert!(
                    worker.position_secs() > position,
                    "重建后实际输出应继续推进"
                );
            }
            let session = worker.session.as_ref().unwrap().instance_id();
            old_flag.store(true, Ordering::Release);
            worker.check_output();
            assert_eq!(
                worker.session.as_ref().unwrap().instance_id(),
                session,
                "旧流错误不能触发新流重建"
            );

            // 重建暂时失败后，恢复源并重试仍能继续同一首。
            worker.url = Some("local:///C:/definitely-not-here/recovery.wav".into());
            worker.output_failed.store(true, Ordering::Release);
            worker.check_output();
            assert!(worker.recovering_output);
            let position = worker.position_secs();
            worker.url = Some(url);
            worker.next_output_check = Instant::now();
            worker.check_output();
            assert!(!worker.recovering_output);
            assert_eq!(worker.paused, paused);
            assert!((worker.position_secs() - position).abs() < 0.5);

            worker.pause().unwrap();
            worker.output_failed.store(true, Ordering::Release);
            worker.resume().unwrap();
            assert!(!worker.paused);
            assert!(!worker.recovering_output);
            let flag = worker.output_failed.clone();
            assert!(worker
                .set_device("auralis-nonexistent-device-93ca26")
                .is_err());
            assert!(Arc::ptr_eq(&flag, &worker.output_failed));
            worker.stop_playback();
        }
        std::fs::remove_file(path).unwrap();
    }

    /// `audio_probe` 是渲染层预加载必走的一步（preloadService 拿不到元数据就抛错，
    /// 播放流程根本到不了 `audio_play`）。本地歌曲必须也能返回真实时长与格式。
    #[test]
    fn probe_reads_local_wav_metadata() {
        let dir = std::env::temp_dir().join("auralis-audio-engine-probe");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auralis-probe-tone.wav");
        write_test_wav(&path);
        let url = format!("local:///{}", path.display());

        let info = probe_blocking(&url).expect("本地 WAV 应能探测");
        let duration_ms = info
            .get("durationMs")
            .and_then(|value| value.as_u64())
            .unwrap_or(0);
        assert!(
            (90..=110).contains(&duration_ms),
            "时长异常: {duration_ms}ms"
        );
        assert_eq!(
            info.get("sampleRate").and_then(|value| value.as_u64()),
            Some(8_000)
        );
        assert_eq!(
            info.get("channels").and_then(|value| value.as_u64()),
            Some(1)
        );
    }

    #[test]
    fn probe_reports_missing_local_file() {
        let err = probe_blocking("local:///C:/definitely-not-here/auralis-probe-missing.flac")
            .expect_err("不存在的本地文件应报错");
        assert!(err.contains("本地音频文件不存在"), "错误文本: {err}");
    }

    /// 只有「时长已知且位置到结尾 1 秒内」才算自然播完；中途断掉不能发 end。
    #[test]
    fn classifies_natural_end_only_when_position_reaches_duration() {
        assert_eq!(classify_stop(200.0, 200.0), StopKind::Finished);
        // 1 秒容差边界：199.0 算播完，198.9 算中断。
        assert_eq!(classify_stop(200.0, 199.0), StopKind::Finished);
        assert_eq!(classify_stop(200.0, 198.9), StopKind::Aborted);
        // 极短音频（比如提示音）整个落在容差里，不能被误判成解码失败。
        assert_eq!(classify_stop(0.1, 0.05), StopKind::Finished);
    }

    /// 解码错误 / 网络中断的特征：位置远没到结尾，或时长根本未知。
    #[test]
    fn mid_song_abort_is_not_treated_as_end() {
        assert_eq!(classify_stop(240.0, 30.0), StopKind::Aborted);
        assert_eq!(classify_stop(240.0, 0.0), StopKind::Aborted);
        assert_eq!(classify_stop(0.0, 120.0), StopKind::Aborted);
    }
}
