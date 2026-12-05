//! 播放内核：rodio 输出 + 自建解码链（HTTP Range 流 + symphonia + 10 段 EQ）。
//!
//! 线程模型：所有 rodio / cpal 对象（`OutputStream`、`Sink` 都不保证 Send）只活在
//! 一条名为 `amp-audio` 的线程里，命令通过 mpsc 送进去、用一次性通道回收结果。
//! 渲染层只跟 `AudioEngine` 交互，因此窗口隐藏、WebView 挂起都不会打断播放。

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink, Source};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

use super::eq::{EqHandle, EqParams, EqSource};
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
/// 解码链刚挂上时的启动宽限。
///
/// 极少数设备上 sink 刚 append 时会有一个很短的空窗口，这段时间内位置还在起点附近
/// 就先不下结论，避免把「还没开始出声」误判成异常中止。
const STARTUP_GRACE: Duration = Duration::from_secs(2);
/// 启动宽限内认为「位置还在起点」的阈值（秒）。
const STARTUP_POSITION: f64 = 0.2;

/// 「一首歌自然播完」的回调：主窗口被销毁时由 Rust 接管队列推进，界面在时渲染层自己处理。
///
/// 用进程级静态量而不是塞进 `AudioEngine`：内核线程在启动时就跑起来了，注册发生在
/// `setup` 里稍晚一点，回调只需要「有就调用」，不必改内核构造参数。
static END_HOOK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// 注册播完回调（只允许注册一次，重复注册会被忽略）。
pub fn set_end_hook(hook: impl Fn() + Send + Sync + 'static) {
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
    /// 当前输出流实际打开的设备名（后台设备监测拿它和系统默认/现存设备比较）。
    device_name: Option<String>,
}

enum Cmd {
    Play {
        url: String,
        start_secs: f64,
        reply: Sender<Result<PlayInfo, String>>,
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
    /// 枚举输出设备（后台设备监测用）。
    ProbeDefault(Sender<Result<Value, String>>),
    /// 指定设备是否还在（只在不使用默认设备时才枚举）。
    CheckDevice {
        name: String,
        reply: Sender<Result<bool, String>>,
    },
    /// 输出设备消失 / 默认设备变化：在默认设备上重建输出流继续播。
    RestartOutput(Sender<Result<(), String>>),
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
            sink: None,
            url: None,
            duration: Duration::ZERO,
            sample_rate: 44100,
            channels: 2,
            base_secs: 0.0,
            opened_at: Instant::now(),
            rate: 1.0,
            volume: 1.0,
            paused: false,
            ended: true,
            device_id: String::new(),
            device_name: None,
            last_progress: Instant::now(),
            status_file: std::env::var("AMP_AUDIO_STATUS_FILE").ok(),
        };

        thread::Builder::new()
            .name("amp-audio".into())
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
        let url = url.to_string();
        self.request(
            move |reply| Cmd::Play {
                url,
                start_secs,
                reply,
            },
            Duration::from_secs(30),
        )
    }

    pub fn pause(&self) -> Result<(), String> {
        self.request(Cmd::Pause, Duration::from_secs(5))
    }

    pub fn resume(&self) -> Result<(), String> {
        self.request(Cmd::Resume, Duration::from_secs(5))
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
            "playing": snap.playing,
            "paused": snap.paused,
            "positionSecs": snap.position_secs,
            "durationSecs": snap.duration_secs,
            "rate": snap.rate,
            "url": snap.url,
            "volume": snap.volume,
            "deviceId": snap.device_id,
            "deviceName": snap.device_name,
        })
    }

    /// 只读系统默认输出设备的名字（不枚举其它端点，代价小）。
    pub fn probe_default_device(&self) -> Result<Value, String> {
        self.request(Cmd::ProbeDefault, Duration::from_secs(5))
    }

    /// 指定输出设备是否还在（会枚举一次，调用方要控制频率）。
    pub fn has_output_device(&self, name: &str) -> Result<bool, String> {
        let name = name.to_string();
        self.request(
            move |reply| Cmd::CheckDevice { name, reply },
            Duration::from_secs(5),
        )
    }

    /// 后台检测到当前输出设备没了/默认设备变了：在默认设备上重建输出流并续播。
    pub fn restart_output(&self) -> Result<(), String> {
        self.request(Cmd::RestartOutput, Duration::from_secs(30))
    }
}

struct Worker {
    app: AppHandle,
    snap: Arc<Mutex<Snapshot>>,
    eq: Arc<EqHandle>,
    stream: Option<OutputStream>,
    sink: Option<Sink>,
    url: Option<String>,
    duration: Duration,
    /// 解码器给的采样率与声道数（用于回报给渲染层）。
    sample_rate: u32,
    channels: u16,
    /// 当前链从哪一秒开始（重建/跳转后 sink 位置归零，用它换算真实进度）。
    base_secs: f64,
    /// 当前解码链挂到输出上的时刻（用于启动宽限，见 `STARTUP_GRACE`）。
    opened_at: Instant,
    rate: f32,
    volume: f32,
    paused: bool,
    ended: bool,
    device_id: String,
    /// 当前输出流实际打开的设备名：切换设备前用它判断「目标其实是同一台」，
    /// 避免蓝牙端点因为枚举序号变化被无谓地重建（重建会让声音停几秒）。
    device_name: Option<String>,
    last_progress: Instant,
    /// 排障用：设置 AMP_AUDIO_STATUS_FILE 时，把播放状态按 250ms 写进该文件。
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
                reply,
            } => {
                let result = self.play(&url, start_secs);
                let _ = reply.send(result);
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
                self.stop_playback();
                self.emit_state();
            }
            Cmd::Seek { secs, reply } => {
                let result = self.seek(secs);
                let _ = reply.send(result);
            }
            Cmd::SetVolume(volume) => {
                self.volume = volume;
                if let Some(sink) = &self.sink {
                    sink.set_volume(volume);
                }
            }
            Cmd::SetRate { rate, reply } => {
                let result = self.set_rate(rate);
                let _ = reply.send(result);
            }
            Cmd::SetDevice { id, reply } => {
                let result = self.set_device(&id).map(|()| self.sync_device_selection());
                let _ = reply.send(result);
            }
            Cmd::ProbeDefault(reply) => {
                let _ = reply.send(self.probe_default_device());
            }
            Cmd::CheckDevice { name, reply } => {
                let _ = reply.send(self.output_device_exists(&name));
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

    /// 建解码链并挂到输出上；`start_secs` 是媒体时间（秒）。
    fn open_chain(&mut self, url: &str, start_secs: f64, paused: bool) -> Result<PlayInfo, String> {
        self.ensure_stream()?;
        // 地址形态（在线流 / 本地 local://、file://、裸路径）由 source 模块识别，
        // 解码链看到的只是一个 Read + Seek 数据源。在线地址在这里先查磁盘缓存：
        // 命中就开本地文件（毫秒级、可精确 seek），未命中才建 HTTP 连接并边读边写缓存。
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

        let Some(stream) = &self.stream else {
            return Err("音频输出未就绪".into());
        };
        let sink = Sink::connect_new(stream.mixer());
        sink.set_volume(self.volume);
        sink.append(chain);
        if paused {
            sink.pause();
        }

        self.sink = Some(sink);
        self.url = Some(url.to_string());
        self.duration = duration;
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.base_secs = start_secs;
        self.opened_at = Instant::now();
        self.paused = paused;
        self.ended = false;
        self.last_progress = Instant::now();
        self.update_snapshot(start_secs);

        Ok(PlayInfo {
            duration_ms: duration.as_millis() as u64,
            sample_rate,
            channels,
        })
    }

    fn ensure_stream(&mut self) -> Result<(), String> {
        if self.stream.is_some() {
            return Ok(());
        }
        let (stream, device_name) = if self.device_id.is_empty() {
            let stream = OutputStreamBuilder::open_default_stream()
                .map_err(|e| format!("打开默认音频输出失败: {e}"))?;
            (stream, default_output_label())
        } else {
            // 指定设备：优先按名称解析（旧配置里的序号也兼容）。
            // 设备已经不在时回退到系统默认，避免拔掉设备后播放彻底失败。
            match resolve_output_device(&self.device_id).and_then(|device| {
                let name = device_label(&device);
                let builder = OutputStreamBuilder::from_device(device)
                    .map_err(|e| format!("读取输出设备失败: {e}"))?;
                let stream = builder
                    .open_stream_or_fallback()
                    .map_err(|e| format!("打开输出设备失败: {e}"))?;
                Ok((stream, Some(name)))
            }) {
                Ok(output) => output,
                Err(err) => {
                    eprintln!("[audio] 指定的输出设备不可用（{err}），回退到默认设备");
                    // 记住回退结果：后续重建解码链直接走默认设备，不用每次枚举试探。
                    self.device_id.clear();
                    self.sync_device_selection();
                    let stream = OutputStreamBuilder::open_default_stream()
                        .map_err(|e| format!("打开默认音频输出失败: {e}"))?;
                    (stream, default_output_label())
                }
            }
        };
        println!(
            "[audio] 输出流已打开 sr={} ch={} device={}",
            stream.config().sample_rate(),
            stream.config().channel_count(),
            device_name.as_deref().unwrap_or("默认")
        );
        self.device_name = device_name.clone();
        self.stream = Some(stream);
        if let Ok(mut snap) = self.snap.lock() {
            snap.device_name = device_name;
        }
        Ok(())
    }

    fn pause(&mut self) -> Result<(), String> {
        if let Some(sink) = &self.sink {
            sink.pause();
            self.paused = true;
            self.emit_state();
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        if let Some(sink) = &self.sink {
            sink.play();
            self.paused = false;
            self.ended = false;
            self.last_progress = Instant::now();
            self.emit_state();
        }
        Ok(())
    }

    fn stop_playback(&mut self) {
        self.sink = None;
        self.url = None;
        self.duration = Duration::ZERO;
        self.base_secs = 0.0;
        self.paused = false;
        self.ended = true;
        if let Ok(mut snap) = self.snap.lock() {
            // 停播后保留音量、输出设备设置与设备名（后台设备监测还要用）。
            let volume = snap.volume;
            let device_id = snap.device_id.take();
            let device_name = snap.device_name.take();
            *snap = Snapshot {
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
        let was_paused = self.paused;
        self.sink = None;
        self.open_chain(&url, target, was_paused)?;
        self.emit_state();
        Ok(target)
    }

    fn set_rate(&mut self, rate: f32) -> Result<(), String> {
        let old = self.rate;
        self.rate = rate;
        if self.sink.is_none() {
            self.update_snapshot(0.0);
            return Ok(());
        }
        let Some(url) = self.url.clone() else {
            return Ok(());
        };
        let position = self.position_secs();
        let was_paused = self.paused;
        self.sink = None;
        if let Err(err) = self.open_chain(&url, position, was_paused) {
            self.rate = old;
            return Err(err);
        }
        self.update_snapshot(position);
        self.emit_state();
        Ok(())
    }

    fn set_device(&mut self, id: &str) -> Result<(), String> {
        let id = if id == "default" { "" } else { id };
        if id == self.device_id {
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
        if next == self.device_id {
            return Ok(());
        }
        // 目标与当前实际打开的是同一台设备（例如旧序号恰好指向同一台）：
        // 只更新记录，不重建输出流——重建会让蓝牙端点重新协商，声音一停就是几秒。
        if target_name.is_some() && self.device_name == target_name {
            self.device_id = next;
            return Ok(());
        }
        let resume = self.url.clone();
        let position = self.position_secs();
        let was_paused = self.paused;
        let was_playing = self.sink.is_some();
        self.sink = None;
        self.stream = None;
        self.device_name = None;
        self.device_id = next;
        if !was_playing {
            return Ok(());
        }
        let Some(url) = resume else {
            return Ok(());
        };
        self.open_chain(&url, position, was_paused)?;
        self.update_snapshot(position);
        self.emit_state();
        Ok(())
    }

    /// 只读系统默认输出设备名，供后台设备监测比较（不枚举其它端点）。
    fn probe_default_device(&self) -> Result<Value, String> {
        Ok(json!({ "defaultName": default_output_label() }))
    }

    /// 指定设备是否还在。只有用户选了非默认设备时才会走到这里，调用方控制频率。
    fn output_device_exists(&self, name: &str) -> Result<bool, String> {
        let devices = output_devices()?;
        Ok(devices.iter().any(|device| device_label(device) == name))
    }

    /// 在默认设备上重建输出流并从当前位置续播。
    ///
    /// 关键点：先在新流上把解码链完整建好（含 seek），成功后才丢掉旧流。任何一步失败都
    /// 直接返回错误，旧流原样保留——绝不能出现「设备没换成、播放也停了」。
    fn restart_output(&mut self) -> Result<(), String> {
        let Some(url) = self.url.clone() else {
            return Ok(());
        };
        if self.sink.is_none() {
            return Ok(());
        }
        let position = self.position_secs();
        let was_paused = self.paused;

        let stream = OutputStreamBuilder::open_default_stream()
            .map_err(|err| format!("重建输出流失败: {err}"))?;
        let device_name = default_output_label();

        let reader = SourceReader::open_cached(&self.app, &url)?;
        let mut decoder = reader
            .into_decoder()
            .map_err(|err| format!("解码器初始化失败: {err}"))?;
        let duration = decoder.total_duration().unwrap_or(Duration::ZERO);
        let sample_rate = decoder.sample_rate();
        let channels = decoder.channels();
        if position > 0.5 {
            decoder
                .try_seek(Duration::from_secs_f64(position))
                .map_err(|err| format!("跳转失败: {err}"))?;
        }
        let eq_source = EqSource::new(decoder, self.eq.clone());
        let chain: Chain = eq_source.speed(self.rate);
        let sink = Sink::connect_new(stream.mixer());
        sink.set_volume(self.volume);
        sink.append(chain);
        if was_paused {
            sink.pause();
        }

        // 新链已经就绪：从这里开始替换旧输出流，不再有失败分支。
        self.sink = None;
        self.stream = Some(stream);
        self.sink = Some(sink);
        self.device_id.clear();
        self.device_name = device_name.clone();
        self.duration = duration;
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.base_secs = position;
        self.opened_at = Instant::now();
        self.paused = was_paused;
        self.ended = false;
        self.last_progress = Instant::now();
        if let Ok(mut snap) = self.snap.lock() {
            snap.device_id = Some("default".into());
            snap.device_name = device_name;
        }
        self.update_snapshot(position);
        self.emit_state();
        println!("[audio] 输出设备已重建，从 {position:.1}s 续播");
        Ok(())
    }

    fn sync_device_selection(&self) -> String {
        let id = if self.device_id.is_empty() {
            "default".into()
        } else {
            self.device_id.clone()
        };
        if let Ok(mut snap) = self.snap.lock() {
            snap.device_id = Some(id.clone());
        }
        id
    }

    fn duration_secs(&self) -> f64 {
        self.duration.as_secs_f64()
    }

    fn position_secs(&self) -> f64 {
        match &self.sink {
            Some(sink) => self.base_secs + sink.get_pos().as_secs_f64() * self.rate as f64,
            None => 0.0,
        }
    }

    fn update_snapshot(&mut self, position: f64) {
        let playing = self.sink.is_some() && !self.paused;
        if let Ok(mut snap) = self.snap.lock() {
            snap.playing = playing;
            snap.paused = self.paused;
            snap.position_secs = position;
            snap.duration_secs = self.duration_secs();
            snap.rate = self.rate;
            snap.url = self.url.clone();
        }
    }

    fn tick(&mut self) {
        if self.sink.is_none() {
            return;
        }
        let position = self.position_secs();
        let duration = self.duration_secs();

        // 输出队列耗尽检测：正常播完和「解码/网络中断」在这里长得很像，
        // 必须用「位置是否到了结尾」区分，不能一律当成 end 发出去。
        if !self.paused && !self.ended {
            let empty = self.sink.as_ref().map(Sink::empty).unwrap_or(true);
            if empty {
                // 启动宽限内位置还在起点：先观察，避免把「还没开始出声」判成失败。
                let warming_up =
                    position <= STARTUP_POSITION && self.opened_at.elapsed() < STARTUP_GRACE;
                if !warming_up {
                    let kind = classify_stop(duration, position);
                    self.finish_playback(kind, position);
                    return;
                }
            }
        }

        self.update_snapshot(position);

        if !self.paused && self.last_progress.elapsed() >= PROGRESS_INTERVAL {
            self.last_progress = Instant::now();
            self.emit(&json!({
                "type": "progress",
                "positionSecs": position,
                "durationSecs": duration,
                "playing": true,
            }));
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
        let duration = self.duration_secs();
        let final_position = match kind {
            StopKind::Finished => duration.max(position),
            StopKind::Aborted => position,
        };
        self.sink = None;
        self.url = None;
        if let Ok(mut snap) = self.snap.lock() {
            snap.playing = false;
            snap.paused = false;
            snap.position_secs = final_position;
            snap.duration_secs = duration;
            snap.url = None;
        }

        match kind {
            StopKind::Finished => {
                self.emit(&json!({ "type": "end" }));
                // 界面还在时渲染层自己推进队列；界面销毁时由 END_HOOK（queue 模块）
                // 接管下一首。hook 内部会判断窗口是否存在，两条路径都调用它。
                self.call_end_hook();
            }
            StopKind::Aborted => {
                // 解码错误 / 网络中断也会让 sink 变空。发 end 会让渲染层把整张列表
                // 一路跳过去，必须发 error，交给渲染层的 error 分支处理。
                self.emit(&json!({
                    "type": "error",
                    "message": "播放中断（解码或网络错误）",
                }));
                // 界面不在时仍触发 END_HOOK，让后台队列跳过这首坏歌继续往下播；
                // 界面在时 hook 内发现窗口存在会直接返回，提示交给渲染层 error 分支。
                self.call_end_hook();
            }
        }
        self.dump_status(final_position);
    }

    /// 通知「一首歌结束」的回调；没有注册时什么都不做。
    fn call_end_hook(&self) {
        if let Some(hook) = END_HOOK.get() {
            hook();
        }
    }

    fn emit_state(&mut self) {
        let position = self.position_secs();
        self.update_snapshot(position);
        self.dump_status(position);
        self.emit(&json!({
            "type": "state",
            "playing": self.sink.is_some() && !self.paused,
            "paused": self.paused,
            "positionSecs": position,
            "durationSecs": self.duration_secs(),
        }));
    }

    /// 排障用状态落盘（只在 AMP_AUDIO_STATUS_FILE 设置时生效）。
    fn dump_status(&self, position: f64) {
        let Some(path) = &self.status_file else {
            return;
        };
        let payload = json!({
            "playing": self.sink.is_some() && !self.paused,
            "paused": self.paused,
            "positionSecs": position,
            "durationSecs": self.duration_secs(),
            "rate": self.rate,
            "url": self.url,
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

impl Drop for Worker {
    fn drop(&mut self) {
        self.sink = None;
        self.stream = None;
    }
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
    state: State<'_, Arc<AudioEngine>>,
    url: String,
    start_secs: Option<f64>,
) -> Result<Value, String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine
            .play(&url, start_secs.unwrap_or(0.0))
            .map(|info| serde_json::to_value(info).unwrap_or(Value::Null))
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
pub async fn audio_resume(state: State<'_, Arc<AudioEngine>>) -> Result<(), String> {
    let engine = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.resume())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_stop(state: State<'_, Arc<AudioEngine>>) -> Result<(), String> {
    state.inner().stop();
    Ok(())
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
    use super::{classify_stop, probe_blocking, StopKind};
    use crate::audio::source::write_test_wav;

    /// `audio_probe` 是渲染层预加载必走的一步（preloadService 拿不到元数据就抛错，
    /// 播放流程根本到不了 `audio_play`）。本地歌曲必须也能返回真实时长与格式。
    #[test]
    fn probe_reads_local_wav_metadata() {
        let dir = std::env::temp_dir().join("amp-audio-engine-probe");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("amp-probe-tone.wav");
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
        let err = probe_blocking("local:///C:/definitely-not-here/amp-probe-missing.flac")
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
