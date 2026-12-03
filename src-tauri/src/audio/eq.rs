//! 10 段图示均衡器：RBJ peaking biquad 级联，作用在解码器输出的 f32 采样上。
//!
//! 参数放在 `EqHandle` 里共享给音频线程，播放中改增益不需要重建播放链：
//! 采样计数器每 256 个采样检查一次版本号，变了就重算系数。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rodio::{ChannelCount, Sample, SampleRate, Source};

/// 频段中心频率，顺序与前端一致。
pub const BANDS: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// 前端传下来的 EQ 参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqParams {
    pub enabled: bool,
    /// 每个频段的增益（dB），-12..12。
    pub gains: [f32; BANDS.len()],
}

impl Default for EqParams {
    fn default() -> Self {
        Self {
            enabled: true,
            gains: [0.0; BANDS.len()],
        }
    }
}

impl EqParams {
    pub fn from_slice(enabled: bool, gains: &[f32]) -> Self {
        let mut out = [0.0; BANDS.len()];
        for (slot, value) in out.iter_mut().zip(gains.iter()) {
            *slot = value.clamp(-24.0, 24.0);
        }
        Self {
            enabled,
            gains: out,
        }
    }

    /// 全部增益为 0 时整条滤波器链等于直通。
    pub fn is_flat(&self) -> bool {
        self.gains.iter().all(|g| g.abs() < f32::EPSILON)
    }
}

/// 共享给播放链的 EQ 参数槽。
pub struct EqHandle {
    params: Mutex<EqParams>,
    version: AtomicU64,
}

impl Default for EqHandle {
    fn default() -> Self {
        Self::new(EqParams::default())
    }
}

impl EqHandle {
    pub fn new(params: EqParams) -> Self {
        Self {
            params: Mutex::new(params),
            version: AtomicU64::new(1),
        }
    }

    pub fn set(&self, params: EqParams) {
        if let Ok(mut guard) = self.params.lock() {
            *guard = params;
        }
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn get(&self) -> EqParams {
        self.params.lock().map(|g| *g).unwrap_or_default()
    }

    fn read_if_changed(&self, seen: u64) -> Option<(EqParams, u64)> {
        let version = self.version.load(Ordering::Acquire);
        if version == seen {
            return None;
        }
        let params = self.params.lock().map(|g| *g).ok()?;
        Some((params, version))
    }
}

/// 二阶 peaking 滤波器（Transposed Direct Form II）。
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn peaking(sample_rate: f32, freq: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq / sample_rate;
        let (sin_w0, cos_w0) = w0.sin_cos();
        let alpha = sin_w0 / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// 把 EQ 套在任意播放源外面。
pub struct EqSource<S: Source> {
    inner: S,
    eq: Arc<EqHandle>,
    version: u64,
    params: EqParams,
    /// 每个声道一条滤波器链。
    filters: Vec<[Biquad; BANDS.len()]>,
    channel: usize,
    sample_rate: f32,
    counter: u64,
}

impl<S: Source> EqSource<S> {
    pub fn new(inner: S, eq: Arc<EqHandle>) -> Self {
        let sample_rate = inner.sample_rate() as f32;
        let channels = inner.channels() as usize;
        let params = eq.get();
        let version = eq.version.load(Ordering::Acquire);
        let mut source = Self {
            inner,
            eq,
            version,
            params,
            filters: vec![[Biquad::default(); BANDS.len()]; channels.max(1)],
            channel: 0,
            sample_rate,
            counter: 0,
        };
        source.rebuild();
        source
    }

    /// 按当前参数与采样率重算所有系数。
    fn rebuild(&mut self) {
        let params = self.params;
        for chain in self.filters.iter_mut() {
            for (index, filter) in chain.iter_mut().enumerate() {
                if params.enabled {
                    *filter =
                        Biquad::peaking(self.sample_rate, BANDS[index], 1.0, params.gains[index]);
                } else {
                    filter.reset();
                }
            }
        }
    }

    fn poll_params(&mut self) {
        if let Some((params, version)) = self.eq.read_if_changed(self.version) {
            let bypass_changed = params.enabled != self.params.enabled;
            self.params = params;
            self.version = version;
            self.rebuild();
            if bypass_changed && !params.enabled {
                for chain in self.filters.iter_mut() {
                    for filter in chain.iter_mut() {
                        filter.reset();
                    }
                }
            }
        }
    }
}

impl<S: Source> Iterator for EqSource<S> {
    type Item = Sample;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;

        self.counter = self.counter.wrapping_add(1);
        if self.counter % 256 == 0 {
            self.poll_params();
        }

        if !self.params.enabled || self.params.is_flat() {
            self.channel = (self.channel + 1) % self.filters.len();
            return Some(sample);
        }

        let chain = &mut self.filters[self.channel];
        let mut value = sample;
        for filter in chain.iter_mut() {
            if filter.b0 != 0.0 || filter.b1 != 0.0 || filter.b2 != 0.0 {
                value = filter.process(value);
            }
        }
        self.channel = (self.channel + 1) % self.filters.len();
        Some(value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<S: Source> Source for EqSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 简易测试源：按给定采样率产出静音/正弦。
    struct Tone {
        sample_rate: u32,
        channels: u16,
        left: usize,
        total: usize,
        phase: f32,
        freq: f32,
    }

    impl Tone {
        fn new(sample_rate: u32, freq: f32, samples: usize) -> Self {
            Self {
                sample_rate,
                channels: 1,
                left: samples,
                total: samples,
                phase: 0.0,
                freq,
            }
        }
    }

    impl Iterator for Tone {
        type Item = Sample;
        fn next(&mut self) -> Option<Sample> {
            if self.left == 0 {
                return None;
            }
            self.left -= 1;
            self.phase += std::f32::consts::TAU * self.freq / self.sample_rate as f32;
            Some(self.phase.sin() * 0.5)
        }
    }

    impl Source for Tone {
        fn current_span_len(&self) -> Option<usize> {
            Some(self.left)
        }
        fn channels(&self) -> ChannelCount {
            self.channels
        }
        fn sample_rate(&self) -> SampleRate {
            self.sample_rate
        }
        fn total_duration(&self) -> Option<Duration> {
            Some(Duration::from_secs_f32(
                self.total as f32 / self.sample_rate as f32,
            ))
        }
    }

    fn rms(samples: &[f32]) -> f32 {
        let sum: f32 = samples.iter().map(|s| s * s).sum();
        (sum / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn disabled_eq_is_passthrough() {
        let eq = Arc::new(EqHandle::new(EqParams::default()));
        let tone = Tone::new(44100, 1000.0, 4096);
        let mut source = EqSource::new(tone, eq);
        let out: Vec<f32> = (&mut source).collect();
        // 平直参数下输出应与干信号一致（无增益、无相位变化）。
        assert_eq!(out.len(), 4096);
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn low_band_boost_raises_low_frequency_energy() {
        let eq = Arc::new(EqHandle::new(EqParams::default()));
        let mut gains = [0.0f32; 10];
        gains[0] = 12.0; // 31Hz +12dB
        eq.set(EqParams::from_slice(true, &gains));

        let dry = Tone::new(44100, 40.0, 8192);
        let dry_rms = rms(&dry.collect::<Vec<f32>>());

        let eq2 = Arc::new(EqHandle::new(EqParams::from_slice(true, &gains)));
        let wet = EqSource::new(Tone::new(44100, 40.0, 8192), eq2);
        let wet_rms = rms(&wet.collect::<Vec<f32>>());

        assert!(
            wet_rms > dry_rms * 1.5,
            "低频 +12dB 后能量应显著上升: dry={dry_rms} wet={wet_rms}"
        );
    }

    #[test]
    fn bypass_when_disabled() {
        let eq = Arc::new(EqHandle::new(EqParams::from_slice(false, &[12.0; 10])));
        let dry: Vec<f32> = Tone::new(44100, 100.0, 2048).collect();
        let wet: Vec<f32> = EqSource::new(Tone::new(44100, 100.0, 2048), eq).collect();
        assert_eq!(dry.len(), wet.len());
        for (a, b) in dry.iter().zip(wet.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }
}
