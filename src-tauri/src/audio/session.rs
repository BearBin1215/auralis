//! 解码线程与实时输出之间的 PCM 缓冲。
//!
//! 解码线程（`auralis-decode`）负责解码、EQ、变速和重采样，结果写入有界通道；
//! 声卡回调只从通道取已解码样本，不再直接读文件或解码。通道满时解码线程等待，
//! 回调始终使用非阻塞读取；开始出声前先积累预缓冲，降低启动阶段欠载的概率。

use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossbeam_channel::{bounded, unbounded, Receiver, SendTimeoutError, Sender, TryRecvError};
use rodio::mixer::Mixer;
use rodio::source::UniformSourceIterator;
use rodio::{ChannelCount, Sample, SampleRate, Source};

/// 每个 PCM 分片的目标时长（毫秒）。
const CHUNK_MS: u32 = 10;
/// 缓冲区分片数上限，决定解码线程最多领先实时输出多少。
const RING_CHUNKS: usize = 64;
/// 开始出声前至少需要预缓冲的分片数；80ms 用于兼顾起播、跳转延迟与解码线程调度余量。
const PREBUFFER_CHUNKS: usize = 8;
/// 解码线程等待缓冲区空间时的检查间隔。
const SEND_SLICE: Duration = Duration::from_millis(50);

static TOTAL_UNDERRUNS: AtomicU64 = AtomicU64::new(0);

/// 进程启动以来实时回调遇到的欠载次数。
pub fn total_underruns() -> u64 {
    TOTAL_UNDERRUNS.load(Ordering::Relaxed)
}

struct Shared {
    paused: AtomicBool,
    stopped: AtomicBool,
    eof: AtomicBool,
    drained: AtomicBool,
    volume: AtomicU32,
    frames_played: AtomicU64,
}

impl Shared {
    fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }
}

/// 一次播放会话的句柄：控制解码线程，并暴露位置与结束状态。
pub struct PlaybackSession {
    shared: Arc<Shared>,
    output_rate: SampleRate,
}

impl PlaybackSession {
    /// 启动解码线程并把只读缓冲源接入输出混音器。
    pub(super) fn start<S>(
        source: S,
        channels: ChannelCount,
        sample_rate: SampleRate,
        volume: f32,
        paused: bool,
        mixer: &Mixer,
    ) -> Result<Self, String>
    where
        S: Source<Item = Sample> + Send + 'static,
    {
        let initial_volume = volume.clamp(0.0, 1.0);
        let frames_per_chunk = ((sample_rate as u64 * CHUNK_MS as u64 / 1000) as usize).max(64);
        let shared = Arc::new(Shared {
            paused: AtomicBool::new(paused),
            stopped: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            drained: AtomicBool::new(false),
            volume: AtomicU32::new(initial_volume.to_bits()),
            frames_played: AtomicU64::new(0),
        });
        let (data_tx, data_rx) = bounded::<Vec<f32>>(RING_CHUNKS);
        let (recycle_tx, recycle_rx) = unbounded::<Vec<f32>>();
        let thread_shared = shared.clone();
        thread::Builder::new()
            .name("auralis-decode".into())
            .spawn(move || {
                decode_loop(
                    source,
                    channels,
                    sample_rate,
                    frames_per_chunk,
                    thread_shared,
                    data_tx,
                    recycle_rx,
                )
            })
            .map_err(|err| format!("解码线程启动失败: {err}"))?;
        mixer.add(PcmSource {
            shared: shared.clone(),
            data: data_rx,
            recycle: recycle_tx,
            channels,
            sample_rate,
            current: Vec::new(),
            index: 0,
            primed: false,
            underrun: false,
            samples_played: 0,
        });
        Ok(Self {
            shared,
            output_rate: sample_rate,
        })
    }

    pub fn pause(&self) {
        self.shared.paused.store(true, Ordering::Release);
    }

    pub fn resume(&self) {
        self.shared.paused.store(false, Ordering::Release);
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Release);
    }

    /// 已解码并交给声卡回调的输出帧数（不计暂停、预缓冲和欠载期间的静音）。
    pub fn frames_played(&self) -> u64 {
        self.shared.frames_played.load(Ordering::Relaxed)
    }

    pub fn output_rate(&self) -> SampleRate {
        self.output_rate
    }

    /// 缓冲已全部输出，且解码线程已经结束。
    pub fn is_drained(&self) -> bool {
        self.shared.drained.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn instance_id(&self) -> usize {
        Arc::as_ptr(&self.shared) as usize
    }
}

impl Drop for PlaybackSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn decode_loop<S>(
    source: S,
    channels: ChannelCount,
    sample_rate: SampleRate,
    frames_per_chunk: usize,
    shared: Arc<Shared>,
    data: Sender<Vec<f32>>,
    recycle: Receiver<Vec<f32>>,
) where
    S: Source<Item = Sample> + Send + 'static,
{
    let mut reader = UniformSourceIterator::new(source, channels, sample_rate);
    let chunk_samples = frames_per_chunk.saturating_mul(channels as usize).max(1);
    loop {
        if shared.stopped.load(Ordering::Acquire) {
            return;
        }
        let mut chunk = match recycle.try_recv() {
            Ok(mut chunk) => {
                chunk.clear();
                chunk
            }
            Err(_) => Vec::with_capacity(chunk_samples),
        };
        let mut eof = false;
        while chunk.len() < chunk_samples {
            match reader.next() {
                Some(sample) => chunk.push(sample),
                None => {
                    eof = true;
                    break;
                }
            }
            if chunk.len() % 1024 == 0 && shared.stopped.load(Ordering::Relaxed) {
                return;
            }
        }
        if !chunk.is_empty() && !send_chunk(&data, chunk, &shared) {
            return;
        }
        if eof {
            shared.eof.store(true, Ordering::Release);
            return;
        }
    }
}

/// 把分片放进缓冲；缓冲区满时按切片等待，并留意停止请求。
fn send_chunk(data: &Sender<Vec<f32>>, mut chunk: Vec<f32>, shared: &Shared) -> bool {
    loop {
        if shared.stopped.load(Ordering::Acquire) {
            return false;
        }
        match data.send_timeout(chunk, SEND_SLICE) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(next)) => chunk = next,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

struct PcmSource {
    shared: Arc<Shared>,
    data: Receiver<Vec<f32>>,
    recycle: Sender<Vec<f32>>,
    channels: ChannelCount,
    sample_rate: SampleRate,
    current: Vec<f32>,
    index: usize,
    primed: bool,
    underrun: bool,
    samples_played: u64,
}

impl PcmSource {
    fn publish_frames(&self) {
        let channels = self.channels.max(1) as u64;
        self.shared
            .frames_played
            .store(self.samples_played / channels, Ordering::Relaxed);
    }

    fn finish(&mut self) {
        self.publish_frames();
        self.shared.drained.store(true, Ordering::Release);
    }
}

impl Iterator for PcmSource {
    type Item = Sample;

    fn next(&mut self) -> Option<Self::Item> {
        if self.shared.stopped.load(Ordering::Acquire) {
            return None;
        }
        if self.shared.paused.load(Ordering::Acquire) {
            return Some(0.0);
        }
        if !self.primed {
            let buffered = self.data.len();
            if buffered >= PREBUFFER_CHUNKS
                || (buffered > 0 && self.shared.eof.load(Ordering::Acquire))
            {
                self.primed = true;
            } else if self.shared.eof.load(Ordering::Acquire) {
                self.finish();
                return None;
            } else {
                return Some(0.0);
            }
        }
        loop {
            if self.index < self.current.len() {
                let sample = self.current[self.index];
                self.index += 1;
                self.samples_played += 1;
                if self.index == self.current.len() {
                    let old = mem::take(&mut self.current);
                    let _ = self.recycle.try_send(old);
                    self.index = 0;
                    self.publish_frames();
                }
                return Some(sample * self.shared.volume());
            }
            match self.data.try_recv() {
                Ok(chunk) => {
                    self.current = chunk;
                    self.index = 0;
                    self.underrun = false;
                }
                Err(TryRecvError::Empty) => {
                    if self.shared.eof.load(Ordering::Acquire) {
                        self.finish();
                        return None;
                    }
                    if !self.underrun {
                        self.underrun = true;
                        TOTAL_UNDERRUNS.fetch_add(1, Ordering::Relaxed);
                    }
                    return Some(0.0);
                }
                Err(TryRecvError::Disconnected) => {
                    self.finish();
                    return None;
                }
            }
        }
    }
}

impl Source for PcmSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::buffer::SamplesBuffer;
    use rodio::mixer::mixer;
    use std::sync::mpsc;
    use std::time::Instant;

    struct SlowSource {
        remaining: usize,
        release: Option<mpsc::Receiver<()>>,
    }

    impl Iterator for SlowSource {
        type Item = Sample;

        fn next(&mut self) -> Option<Self::Item> {
            if self.remaining == 0 {
                return None;
            }
            if let Some(release) = self.release.take() {
                let _ = release.recv_timeout(Duration::from_millis(500));
            }
            self.remaining -= 1;
            Some(0.5)
        }
    }

    impl Source for SlowSource {
        fn current_span_len(&self) -> Option<usize> {
            Some(self.remaining)
        }

        fn channels(&self) -> ChannelCount {
            1
        }

        fn sample_rate(&self) -> SampleRate {
            8_000
        }

        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    #[test]
    fn callback_does_not_wait_for_slow_decoding() {
        let (controller, mut output) = mixer(1, 8_000);
        let (release_tx, release_rx) = mpsc::channel();
        let session = PlaybackSession::start(
            SlowSource {
                remaining: 16_000,
                release: Some(release_rx),
            },
            1,
            8_000,
            1.0,
            false,
            &controller,
        )
        .unwrap();
        let started = Instant::now();
        assert_eq!(output.next(), Some(0.0));
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "实时回调不应等待解码线程"
        );
        release_tx.send(()).unwrap();
        let mut heard = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if output.next().is_some_and(|sample| sample != 0.0) {
                heard = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(heard, "解码完成后应开始输出样本");
        for _ in 0..512 {
            let _ = output.next();
            if session.frames_played() > 0 {
                break;
            }
        }
        assert!(session.frames_played() > 0);
    }

    #[test]
    fn pause_does_not_advance_position_and_volume_takes_effect() {
        let (controller, mut output) = mixer(1, 8_000);
        let session = PlaybackSession::start(
            SamplesBuffer::new(1, 8_000, vec![0.5; 16_000]),
            1,
            8_000,
            0.5,
            true,
            &controller,
        )
        .unwrap();
        for _ in 0..4_000 {
            assert_eq!(output.next(), Some(0.0));
        }
        assert_eq!(session.frames_played(), 0);
        thread::sleep(Duration::from_millis(20));
        session.resume();
        let mut heard = None;
        for _ in 0..4_000 {
            let sample = output.next().unwrap();
            if sample != 0.0 {
                heard = Some(sample);
                break;
            }
        }
        assert!((heard.unwrap() - 0.25).abs() < 1e-6);
        for _ in 0..4_000 {
            let _ = output.next();
        }
        let played = session.frames_played();
        assert!(played > 0);
        session.pause();
        for _ in 0..4_000 {
            assert_eq!(output.next(), Some(0.0));
        }
        assert_eq!(session.frames_played(), played);
        session.set_volume(0.2);
        session.resume();
        let mut heard = None;
        for _ in 0..256 {
            let sample = output.next().unwrap();
            if sample != 0.0 {
                heard = Some(sample);
                break;
            }
        }
        assert!((heard.unwrap() - 0.1).abs() < 1e-6);
    }

    #[test]
    fn empty_buffer_returns_silence_and_marks_underrun() {
        let (data_tx, data_rx) = bounded::<Vec<f32>>(2);
        let (recycle_tx, _recycle_rx) = unbounded::<Vec<f32>>();
        let shared = Arc::new(Shared {
            paused: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            drained: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            frames_played: AtomicU64::new(0),
        });
        let mut source = PcmSource {
            shared: shared.clone(),
            data: data_rx,
            recycle: recycle_tx,
            channels: 1,
            sample_rate: 8_000,
            current: Vec::new(),
            index: 0,
            primed: true,
            underrun: false,
            samples_played: 0,
        };
        // 缓冲为空时立即返回静音，不阻塞回调，并把本轮欠载标记一次。
        assert_eq!(source.next(), Some(0.0));
        assert!(source.underrun);
        data_tx.send(vec![0.5; 8]).unwrap();
        for _ in 0..8 {
            assert_eq!(source.next(), Some(0.5));
        }
        assert!(!source.underrun);
        assert_eq!(source.next(), Some(0.0));
        assert!(source.underrun);
        drop(data_tx);
        assert_eq!(source.next(), None);
        assert!(shared.drained.load(Ordering::Acquire));
    }

    #[test]
    fn short_source_drains_and_stop_ends_source() {
        let (controller, mut output) = mixer(1, 8_000);
        let session = PlaybackSession::start(
            SamplesBuffer::new(1, 8_000, vec![0.5; 100]),
            1,
            8_000,
            1.0,
            false,
            &controller,
        )
        .unwrap();
        let mut count = 0;
        for _ in 0..10_000 {
            if output.next().is_none() {
                break;
            }
            count += 1;
        }
        assert!(session.is_drained());
        assert_eq!(session.frames_played(), 100);
        assert!(count >= 100);

        let (controller, mut output) = mixer(1, 8_000);
        let session = PlaybackSession::start(
            SamplesBuffer::new(1, 8_000, vec![0.5; 16_000]),
            1,
            8_000,
            1.0,
            false,
            &controller,
        )
        .unwrap();
        session.stop();
        assert!(output.next().is_none());
    }
}
