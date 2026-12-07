import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

import type { AmpSound, AudioOutputDevice, PreloadedTrack } from '@/types/audio';
import type { SongResult } from '@/types/music';

/** Rust 内核 audio_play / audio_probe 的返回值 */
interface AudioInfoResult {
  durationMs: number;
  sampleRate: number;
  channels: number;
}

/** Rust 内核 audio_seek 的返回值 */
interface AudioSeekResult {
  positionSecs: number;
}

/** Rust 内核 audio_devices 的返回值 */
interface AudioDeviceInfo {
  id: string;
  label: string;
  isDefault: boolean;
}

interface AudioDevicesResult {
  devices: AudioDeviceInfo[];
  currentId: string | null;
}

/** Rust 内核通过 audio:event 推送的事件 */
type KernelAudioEvent =
  | { type: 'progress'; positionSecs: number; durationSecs: number; playing: boolean }
  | {
      type: 'state';
      playing: boolean;
      positionSecs: number;
      durationSecs: number;
      recoveringOutput?: boolean;
    }
  | { type: 'end'; rendererOwned?: boolean }
  | { type: 'error'; message: string; rendererOwned?: boolean };

/** 启动时 Rust 注入的内核快照（窗口被后台策略销毁后重建时用来接管播放）。 */
interface BootstrapAudio {
  revision?: number;
  playing?: boolean;
  paused?: boolean;
  positionSecs?: number;
  durationSecs?: number;
  rate?: number;
  url?: string | null;
  /** 内核当前音量；null/缺省表示本次进程内还没设置过（冷启动）。 */
  volume?: number | null;
  deviceId?: string | null;
  recoveringOutput?: boolean;
}

interface BootstrapSnapshot {
  audio?: BootstrapAudio;
  nowPlaying?: { id?: string | number; [key: string]: unknown } | null;
}

function readBootstrap(): BootstrapSnapshot {
  return ((window as any).__AMP_BOOTSTRAP__ || {}) as BootstrapSnapshot;
}

/** EQ 频段顺序，必须与内核约定一致 */
const EQ_FREQUENCIES = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000] as const;

/** 本地检查 seek 后多久内忽略内核推来的旧位置（ms） */
const SEEK_SETTLE_MS = 400;

/**
 * 原生内核适配出来的音频对象，实现 AmpSound 接口。
 * 位置、时长等状态由 AudioService 统一维护（内核只有一条解码链）。
 */
class KernelAmpSound implements AmpSound {
  public url: string;

  public stateValue: 'loaded' | 'loading' | 'unloaded' = 'loading';

  public durationSecs = 0;

  public lastPositionSecs = 0;

  private readonly service: AudioService;

  constructor(service: AudioService, url: string) {
    this.service = service;
    this.url = url;
  }

  public state(): 'loaded' | 'loading' | 'unloaded' {
    return this.stateValue;
  }

  public seek(): number;
  public seek(to: number): void;
  public seek(to?: number): number | void {
    if (to === undefined) {
      if (this.service.getCurrentSound() === this) {
        return this.service.getCurrentPosition();
      }
      return this.lastPositionSecs;
    }
    // 只有当前活跃的 sound 才驱动内核；过期的 sound 只更新自己的本地位置
    if (this.service.getCurrentSound() === this) {
      this.service.seek(to);
    } else {
      this.lastPositionSecs = Math.max(0, to);
    }
  }

  public duration(): number {
    if (this.service.getCurrentSound() === this) {
      return this.service.getCurrentDuration();
    }
    return this.durationSecs;
  }

  public playing(): boolean {
    if (this.service.getCurrentSound() !== this) {
      return false;
    }
    return this.service.isKernelPlaying();
  }

  public play(): void {
    if (this.service.getCurrentSound() === this) this.service.resume();
  }

  public pause(): void {
    if (this.service.getCurrentSound() === this) this.service.pause();
  }

  public stop(): void {
    this.service.stopSound(this);
  }

  public unload(): void {
    this.service.unloadSound(this);
  }

  public volume(v?: number): number {
    if (v === undefined) {
      return this.service.getVolumeValue();
    }
    if (this.service.getCurrentSound() === this) this.service.setVolume(v);
    return this.service.getVolumeValue();
  }

  public rate(r?: number): void {
    if (r !== undefined && this.service.getCurrentSound() === this) {
      this.service.setPlaybackRate(r);
    }
  }
}

class AudioService {
  private rendererActive = !(window as any).__TAURI_INTERNALS__;
  private pendingEnd = false;
  public readonly kernelListenerReady: Promise<void>;
  private currentSound: KernelAmpSound | null = null;

  private currentTrack: SongResult | null = null;

  // ==================== 内核播放状态（单一解码链） ====================
  private kernelPlaying = false;

  private recoveringOutput = false;

  private resumePending = false;

  private loading = false;

  private transitioning = false;

  /** 最近一次已知的基准播放位置（秒） */
  private basePositionSecs = 0;

  /** 基准位置对应的 performance.now() 时间戳 */
  private baseTimestamp = 0;

  private durationSecs = 0;

  private playbackRate = 1.0;

  private volumeValue = 1;

  private bypass = false;

  private outputDeviceReady?: Promise<string | null>;

  /** 最近一次本地发起 seek 的时间戳，用于忽略内核短时间内的旧位置 */
  private lastLocalSeekTimestamp = 0;

  private seekRequestId = 0;

  private pendingPlayReject: ((error: Error) => void) | null = null;

  /** 播放请求序号，用于丢弃被新请求取代的旧加载链 */
  private playSequence = 0;

  /** 重建后的第一次播放尝试是否已经检查过内核接管 */
  private adoptChecked = false;

  private unlistenKernel: UnlistenFn | null = null;

  private retryCount = 0;

  // 预设的 EQ 频段
  private readonly frequencies: readonly number[] = EQ_FREQUENCIES;

  // 默认的 EQ 设置
  private defaultEQSettings: { [key: string]: number } = {
    '31': 0,
    '62': 0,
    '125': 0,
    '250': 0,
    '500': 0,
    '1000': 0,
    '2000': 0,
    '4000': 0,
    '8000': 0,
    '16000': 0
  };

  // 添加操作锁防止并发操作
  private operationLock = false;
  private operationLockTimer: ReturnType<typeof setTimeout> | null = null;
  private operationLockTimeout = 5000; // 5秒超时
  private operationLockStartTime: number = 0;
  private operationLockId: string = '';

  // 事件处理相关
  private callbacks: { [key: string]: Function[] } = {};

  constructor() {
    if ('mediaSession' in navigator) {
      this.initMediaSession();
    }

    // 从本地存储加载 EQ 开关状态
    const bypassState = localStorage.getItem('eqBypass');
    this.bypass = bypassState ? JSON.parse(bypassState) : false;

    // 从本地存储加载音量（内核是唯一音量通道）
    const savedVolume = localStorage.getItem('volume');
    const parsedVolume = savedVolume ? parseFloat(savedVolume) : 1;
    this.volumeValue = Number.isFinite(parsedVolume)
      ? Math.max(0, Math.min(1, parsedVolume))
      : 1;

    // 界面重建时沿用内核倍速，保证进度插值与实际播放一致。
    const kernelAudio = readBootstrap().audio;
    if (
      kernelAudio?.url &&
      typeof kernelAudio.rate === 'number' &&
      Number.isFinite(kernelAudio.rate) &&
      kernelAudio.rate > 0
    ) {
      this.playbackRate = kernelAudio.rate;
    }

    // 后台快捷键可能已改过音量：重建时以内核为准，冷启动则恢复持久化值。
    const kernelVolume = kernelAudio?.volume;
    if (typeof kernelVolume === 'number') {
      this.volumeValue = Math.max(0, Math.min(1, kernelVolume));
      localStorage.setItem('volume', this.volumeValue.toString());
    } else if (!(window.location?.hash || '').includes('/lyric')) {
      invoke('audio_set_volume', { volume: this.volumeValue }).catch((error) => {
        console.warn('初始化内核音量失败:', error);
      });
    }

    // 页面加载时立即强制重置操作锁
    this.forceResetOperationLock();

    // 添加页面卸载事件，确保离开页面时清除锁
    window.addEventListener('beforeunload', () => {
      this.forceResetOperationLock();
    });

    // 订阅内核事件（进度 / 状态 / 结束 / 错误）
    this.kernelListenerReady = this.initKernelEventListener();
  }

  // ==================== 内核事件 ====================

  private async initKernelEventListener() {
    try {
      this.unlistenKernel = await listen<KernelAudioEvent>('audio:event', (event) => {
        this.handleKernelEvent(event.payload);
      });
    } catch (error) {
      console.error('注册音频内核事件监听失败:', error);
    }
  }

  private handleKernelEvent(event: KernelAudioEvent) {
    if (!event || typeof event !== 'object') return;

    switch (event.type) {
      case 'progress':
      case 'state': {
        if (event.type === 'state') {
          this.recoveringOutput = event.recoveringOutput === true;
        }
        this.updateFromKernel(
          event.positionSecs,
          event.durationSecs,
          event.playing,
          this.rendererActive && !this.transitioning
        );
        break;
      }
      case 'end': {
        if (event.rendererOwned === false) return;
        if (!this.rendererActive) { this.pendingEnd = true; return; }
        if (this.transitioning) return;
        this.handleKernelEnd();
        break;
      }
      case 'error': {
        if (event.rendererOwned === false) return;
        if (!this.rendererActive) return;
        if (this.transitioning) return;
        const message = typeof event.message === 'string' ? event.message : String(event.message);
        console.error('音频内核报错:', message);
        if (this.kernelPlaying) {
          this.kernelPlaying = false;
          this.emit('playerror', { track: this.currentTrack, error: message });
        }
        this.emit('audio_error', { type: 'kernel_error', message });
        break;
      }
      default:
        break;
    }
  }

  public setRendererActive(active: boolean) {
    this.rendererActive = active;
    if (active && this.pendingEnd) {
      this.pendingEnd = false;
      this.handleKernelEnd();
    }
  }

  public async continueTrackEnd() {
    await Promise.all((this.callbacks.end || []).map((callback) => callback()));
  }

  // AMP-PATCH: 窗口恢复或 resume 时直接接管最新快照，不重新启动解码链。
  public adoptSnapshot(audio: BootstrapAudio, track: SongResult): AmpSound | null {
    this.cancelPendingPlay();
    const boot = readBootstrap();
    boot.audio = audio;
    boot.nowPlaying = { ...track };
    this.adoptChecked = false;
    this.pendingEnd = false;
    this.playbackRate = audio.rate || 1;
    if (typeof audio.volume === 'number') this.volumeValue = audio.volume;
    if (!audio.url) {
      if (this.currentSound) this.currentSound.stateValue = 'unloaded';
      this.currentSound = null;
      this.currentTrack = track;
      this.kernelPlaying = false;
      this.transitioning = false;
      this.loading = false;
      this.durationSecs = audio.durationSecs || 0;
      this.basePositionSecs = audio.positionSecs || 0;
      return null;
    }
    return this.tryAdoptKernel(track);
  }

  private cancelPendingPlay() {
    ++this.playSequence;
    ++this.seekRequestId;
    const reject = this.pendingPlayReject;
    this.pendingPlayReject = null;
    reject?.(new Error('操作锁激活：播放请求已失效'));
  }

  /**
   * 用内核推来的数据更新本地位置/状态。
   * allowEmit=false 时只同步状态，不对外派发 play/pause（用于切歌加载中）。
   */
  private updateFromKernel(
    positionSecs: number,
    durationSecs: number,
    playing: boolean,
    allowEmit: boolean
  ) {
    const previousPlaying = this.kernelPlaying;
    const now = performance.now();

    if (typeof durationSecs === 'number' && Number.isFinite(durationSecs) && durationSecs > 0) {
      this.durationSecs = durationSecs;
      if (this.currentSound) {
        this.currentSound.durationSecs = durationSecs;
      }
    }

    const skipPosition = now - this.lastLocalSeekTimestamp < SEEK_SETTLE_MS;

    if (previousPlaying && !playing) {
      // 输出失效时以内核最后实际播放的位置冻结，避免界面继续显示虚假的进度。
      this.basePositionSecs =
        this.recoveringOutput && Number.isFinite(positionSecs)
          ? Math.max(0, positionSecs)
          : this.getCurrentPosition();
      this.baseTimestamp = now;
    } else if (!skipPosition && typeof positionSecs === 'number' && Number.isFinite(positionSecs)) {
      this.basePositionSecs = Math.max(0, positionSecs);
      this.baseTimestamp = now;
    }

    this.kernelPlaying = playing;
    if (this.currentSound) {
      this.currentSound.lastPositionSecs = this.basePositionSecs;
    }

    if (!allowEmit || previousPlaying === playing) return;

    if (playing) {
      this.updateMediaSessionState(true);
      this.emit('play');
    } else {
      this.updateMediaSessionState(false);
      this.emit('pause');
    }
  }

  private handleKernelEnd() {
    const sound = this.currentSound;
    if (!sound) return;

    const now = performance.now();
    this.kernelPlaying = false;
    this.basePositionSecs = this.durationSecs;
    this.baseTimestamp = now;
    sound.lastPositionSecs = this.basePositionSecs;

    if ('mediaSession' in navigator) {
      navigator.mediaSession.playbackState = 'none';
    }

    void this.continueTrackEnd().catch((error) => console.error('处理播完事件失败:', error));
  }

  private initMediaSession() {
    navigator.mediaSession.setActionHandler('play', () => {
      // 恢复播放，而不是重新走 play(url) 的加载流程
      this.resume();
    });

    navigator.mediaSession.setActionHandler('pause', () => {
      this.pause();
    });

    navigator.mediaSession.setActionHandler('stop', () => {
      this.stop();
    });

    navigator.mediaSession.setActionHandler('seekto', (event) => {
      if (event.seekTime && this.currentSound) {
        this.seek(event.seekTime);
      }
    });

    navigator.mediaSession.setActionHandler('seekbackward', (event) => {
      if (this.currentSound) {
        const currentTime = this.getCurrentPosition();
        this.seek(currentTime - (event.seekOffset || 10));
      }
    });

    navigator.mediaSession.setActionHandler('seekforward', (event) => {
      if (this.currentSound) {
        const currentTime = this.getCurrentPosition();
        this.seek(currentTime + (event.seekOffset || 10));
      }
    });

    navigator.mediaSession.setActionHandler('previoustrack', () => {
      this.emit('previoustrack');
    });

    navigator.mediaSession.setActionHandler('nexttrack', () => {
      this.emit('nexttrack');
    });
  }

  private updateMediaSessionMetadata(track: SongResult) {
    try {
      if (!('mediaSession' in navigator)) return;

      // AMP-PATCH: 上游假定 track.song / track.al 一定存在；本地音乐、外挂音源、
      // 队列里裁剪过的歌曲对象都可能缺字段，这里全部按可选处理，别让播放链抛错。
      const artists = track.ar?.length
        ? track.ar.map((a) => a.name)
        : (track.song?.artists?.map((a) => a.name) ?? []);
      const album = track.al?.name ?? track.song?.album?.name ?? '';
      const artwork = track.picUrl
        ? ['96', '128', '192', '256', '384', '512'].map((size) => ({
            src: `${track.picUrl}?param=${size}y${size}`,
            type: 'image/jpg',
            sizes: `${size}x${size}`
          }))
        : [];
      const metadata = {
        title: track.name || '',
        artist: artists ? artists.join(',') : '',
        album: album || '',
        artwork
      };

      navigator.mediaSession.metadata = new window.MediaMetadata(metadata);
    } catch (error) {
      console.error('更新媒体会话元数据时出错:', error);
    }
  }

  private updateMediaSessionState(isPlaying: boolean) {
    try {
      if (!('mediaSession' in navigator)) return;
      navigator.mediaSession.playbackState = isPlaying ? 'playing' : 'paused';
      this.updateMediaSessionPositionState();
    } catch (error) {
      console.error('更新媒体会话状态时出错:', error);
    }
  }

  private updateMediaSessionPositionState() {
    try {
      if (!this.currentSound || !('mediaSession' in navigator)) return;
      if (!('setPositionState' in navigator.mediaSession)) return;

      const duration = this.getCurrentDuration();
      const position = this.getCurrentPosition();
      if (!Number.isFinite(duration) || duration <= 0) return;

      navigator.mediaSession.setPositionState({
        duration,
        playbackRate: this.playbackRate,
        position: Math.max(0, Math.min(position, duration))
      });
    } catch (error) {
      console.error('更新媒体会话位置状态时出错:', error);
    }
  }

  // 事件处理相关
  private emit(event: string, ...args: any[]) {
    const eventCallbacks = this.callbacks[event];
    if (eventCallbacks) {
      eventCallbacks.forEach((callback) => callback(...args));
    }
  }

  on(event: string, callback: Function) {
    if (!this.callbacks[event]) {
      this.callbacks[event] = [];
    }
    this.callbacks[event].push(callback);
  }

  off(event: string, callback: Function) {
    const eventCallbacks = this.callbacks[event];
    if (eventCallbacks) {
      this.callbacks[event] = eventCallbacks.filter((cb) => cb !== callback);
    }
  }

  clearAllListeners() {
    this.callbacks = {};
  }

  // ==================== EQ 相关方法 ====================

  public isEQEnabled(): boolean {
    return !this.bypass;
  }

  public setEQEnabled(enabled: boolean) {
    this.bypass = !enabled;
    localStorage.setItem('eqBypass', JSON.stringify(this.bypass));
    this.applyEQ();
  }

  public setEQFrequencyGain(frequency: string, gain: number) {
    const filterIndex = this.frequencies.findIndex((f) => f.toString() === frequency);
    if (filterIndex === -1) return;

    const clampedGain = Math.max(-12, Math.min(12, gain));
    this.saveEQSettings(frequency, clampedGain);
    this.applyEQ();
  }

  public resetEQ() {
    localStorage.removeItem('eqSettings');
    this.applyEQ();
  }

  public getAllEQSettings(): { [key: string]: number } {
    return this.loadEQSettings();
  }

  private saveEQSettings(frequency: string, gain: number) {
    const settings = this.loadEQSettings();
    settings[frequency] = gain;
    localStorage.setItem('eqSettings', JSON.stringify(settings));
  }

  private loadEQSettings(): { [key: string]: number } {
    const savedSettings = localStorage.getItem('eqSettings');
    try {
      return savedSettings ? JSON.parse(savedSettings) : { ...this.defaultEQSettings };
    } catch {
      return { ...this.defaultEQSettings };
    }
  }

  /** 把 10 个频段的增益合成数组，一次性下发给内核 */
  private getEQGains(): number[] {
    const settings = this.loadEQSettings();
    return this.frequencies.map((freq) => {
      const value = Number(settings[freq.toString()]);
      return Number.isFinite(value) ? Math.max(-12, Math.min(12, value)) : 0;
    });
  }

  private applyEQ() {
    const payload = { enabled: !this.bypass, gains: this.getEQGains() };
    invoke('audio_set_eq', payload).catch((error) => {
      console.warn('下发 EQ 设置失败:', error);
    });
  }

  // ==================== 操作锁 ====================

  // 设置操作锁，带超时自动释放
  private setOperationLock(): boolean {
    // 生成唯一的锁ID
    const lockId = Date.now().toString() + Math.random().toString(36).substring(2, 9);

    // 如果锁已经存在，检查是否超时
    if (this.operationLock) {
      const currentTime = Date.now();
      const lockDuration = currentTime - this.operationLockStartTime;

      // 如果锁持续时间超过2秒，直接强制重置
      if (lockDuration > 2000) {
        console.warn(`操作锁已激活 ${lockDuration}ms，超过安全阈值，强制重置`);
        this.forceResetOperationLock();
      } else {
        console.log(`操作锁激活中，持续时间 ${lockDuration}ms`);
        return false;
      }
    }

    this.operationLock = true;
    this.operationLockStartTime = Date.now();
    this.operationLockId = lockId;

    // 将锁信息存储到 localStorage（仅用于调试，实际不依赖此值）
    try {
      localStorage.setItem(
        'audioOperationLock',
        JSON.stringify({
          id: this.operationLockId,
          startTime: this.operationLockStartTime
        })
      );
    } catch (error) {
      console.error('存储操作锁信息失败:', error);
    }

    // 清除之前的定时器
    if (this.operationLockTimer) {
      clearTimeout(this.operationLockTimer);
    }

    // 设置超时自动释放锁
    this.operationLockTimer = setTimeout(() => {
      console.warn('操作锁超时自动释放');
      this.releaseOperationLock();
    }, this.operationLockTimeout);

    return true;
  }

  // 释放操作锁
  public releaseOperationLock(): void {
    this.operationLock = false;
    this.operationLockStartTime = 0;

    // 从 localStorage 中移除锁信息
    try {
      localStorage.removeItem('audioOperationLock');
    } catch (error) {
      console.error('清除存储的操作锁信息失败:', error);
    }

    if (this.operationLockTimer) {
      clearTimeout(this.operationLockTimer);
      this.operationLockTimer = null;
    }
  }

  // 强制重置操作锁，用于特殊情况
  public forceResetOperationLock(): void {
    console.log('强制重置操作锁');
    this.operationLock = false;
    this.operationLockStartTime = 0;
    this.operationLockId = '';

    if (this.operationLockTimer) {
      clearTimeout(this.operationLockTimer);
      this.operationLockTimer = null;
    }

    try {
      localStorage.removeItem('audioOperationLock');
    } catch (error) {
      console.error('清除存储的操作锁信息失败:', error);
    }
  }

  // ==================== 播放控制 ====================

  /**
   * 接上仍在播放的内核（窗口重建场景）。
   * 只在重建后第一次 play 时尝试，且歌曲 id 必须与内核记录的一致。
   */
  private tryAdoptKernel(track: SongResult | null): KernelAmpSound | null {
    if (this.adoptChecked) return null;
    this.adoptChecked = true;

    const boot = readBootstrap();
    const audio = boot.audio;
    if (!audio || !audio.url) {
      return null;
    }

    const kernelId = boot.nowPlaying?.id;
    const requestedId = (track as any)?.id;
    if (kernelId !== undefined && requestedId !== undefined && String(kernelId) !== String(requestedId)) {
      console.log('audioService: 内核在播的是另一首歌，走正常播放流程');
      return null;
    }

    const sound = new KernelAmpSound(this, audio.url);
    sound.stateValue = 'loaded';
    sound.durationSecs = audio.durationSecs ?? 0;
    sound.lastPositionSecs = audio.positionSecs ?? 0;

    this.currentSound = sound;
    this.currentTrack = track;
    this.durationSecs = audio.durationSecs ?? 0;
    this.basePositionSecs = audio.positionSecs ?? 0;
    this.baseTimestamp = performance.now();
    this.lastLocalSeekTimestamp = performance.now();
    this.kernelPlaying = audio.playing === true;
    this.recoveringOutput = audio.recoveringOutput === true;
    this.loading = false;
    this.transitioning = false;

    console.log('audioService: 接管仍在播放的内核', {
      position: this.basePositionSecs,
      duration: this.durationSecs,
      playing: this.kernelPlaying
    });

    if (track) {
      this.updateMediaSessionMetadata(track);
    }
    this.updateMediaSessionState(this.kernelPlaying);
    this.emit('load');
    if (this.kernelPlaying) {
      this.emit('play');
    } else {
      this.emit('pause');
    }
    return sound;
  }

  public play(
    url: string,
    track: SongResult,
    isPlay: boolean = true,
    seekTime: number = 0,
    existingSound?: PreloadedTrack | null
  ): Promise<AmpSound> {
    // 如果没有提供新的 URL 和 track，且当前有音频实例，则继续播放当前音频
    if (this.currentSound && !url && !track) {
      this.currentSound.play();
      return Promise.resolve(this.currentSound);
    }

    // 界面被后台策略销毁过、内核还在播：直接接管，不重启解码链。
    const adopted = this.tryAdoptKernel(track);
    if (adopted) {
      return Promise.resolve(adopted);
    }

    // 新播放请求：强制重置旧锁，确保不会被遗留锁阻塞
    this.forceResetOperationLock();

    // 获取操作锁
    if (!this.setOperationLock()) {
      // 理论上不会到这里（刚刚 forceReset 过），但作为防御性编程
      console.warn('audioService: 获取操作锁失败，强制继续');
      this.forceResetOperationLock();
      this.setOperationLock();
    }

    // 如果没有提供必要的参数，返回错误
    if (!url || !track) {
      this.releaseOperationLock();
      return Promise.reject(new Error('缺少必要参数: url和track'));
    }

    // 如果有尚未结束的上一次播放请求，直接终结它，避免两条加载链互相覆盖
    if (this.pendingPlayReject) {
      const rejectPending = this.pendingPlayReject;
      this.pendingPlayReject = null;
      rejectPending(new Error('操作锁激活：新的播放请求已取代当前请求'));
    }

    const isHotSwap = !!(this.currentTrack && this.currentSound && this.currentTrack.id === track.id);

    if (isHotSwap) {
      console.log('audioService: 检测到同一首歌曲的源切换，启用无缝切换模式');
    }

    // 预加载探测出的时长作为兜底
    let fallbackDuration = 0;
    try {
      if (existingSound) {
        fallbackDuration = existingSound.duration() || 0;
      }
    } catch {
      fallbackDuration = 0;
    }

    const maxRetries = 1;
    const sequence = ++this.playSequence;
    ++this.seekRequestId;

    const playPromise = new Promise<AmpSound>((resolve, reject) => {
      let retryCount = 0;

      const finalize = () => {
        this.pendingPlayReject = null;
        this.transitioning = false;
        this.loading = false;
      };

      /** 若本次请求已被更晚的播放请求取代，则安静地终结自己 */
      const abortIfStale = (): boolean => {
        if (sequence === this.playSequence) return false;
        console.warn('audioService: 本次播放请求已被新的请求取代，丢弃旧加载链');
        if (this.pendingPlayReject === reject) {
          this.pendingPlayReject = null;
        }
        reject(new Error('操作锁激活：播放请求已被新的请求取代'));
        return true;
      };

      const attempt = async () => {
        if (abortIfStale()) return;

        try {
          await this.outputDeviceReady;
          if (abortIfStale()) return;

          this.transitioning = true;
          this.loading = true;

          const oldSound = this.currentSound;

          // 计算起点位置：热切换沿用当前播放位置
          let targetPosition = 0;
          if (isHotSwap) {
            if (seekTime > 0) {
              targetPosition = seekTime;
              console.log(`audioService: 使用指定的 seekTime: ${seekTime}s`);
            } else {
              targetPosition = this.getCurrentPosition();
            }
          } else {
            targetPosition = Math.max(0, seekTime);
          }

          // 内核 audio_play 内部会先停掉旧的解码链（单解码链内核），这里只同步本地引用
          if (oldSound) {
            oldSound.stateValue = 'unloaded';
          }

          this.currentTrack = track;

          const newSound = new KernelAmpSound(this, url);
          newSound.stateValue = 'loading';
          newSound.durationSecs = fallbackDuration;
          this.currentSound = newSound;
          this.durationSecs = fallbackDuration;
          this.pendingPlayReject = reject;

          // AMP-PATCH: 初始音量、倍速、EQ 与暂停态随播放命令一起提交，不再在加载完成后补发。
          const { lyric: _lyric, song: _song, ...metadata } = track;
          const args = { url, startSecs: targetPosition, track: metadata, options: {
            paused: !isPlay, volume: this.volumeValue, rate: this.playbackRate,
            eqEnabled: !this.bypass, eqGains: this.getEQGains()
          } };
          if (targetPosition > 0) {
            args.startSecs = targetPosition;
          }

          console.log('audioService: 调用内核 audio_play 开始解码');
          const info = await invoke<AudioInfoResult>('audio_play', args);

          if (abortIfStale()) return;

          const durationSecs = (info?.durationMs || 0) / 1000;
          this.durationSecs = durationSecs > 0 ? durationSecs : fallbackDuration;
          newSound.durationSecs = this.durationSecs;
          newSound.stateValue = 'loaded';
          newSound.lastPositionSecs = Math.max(0, targetPosition);

          this.basePositionSecs = Math.max(0, targetPosition);
          this.baseTimestamp = performance.now();
          this.lastLocalSeekTimestamp = performance.now();
          this.retryCount = 0;


          // 更新 MediaSession
          this.updateMediaSessionMetadata(track);
          this.updateMediaSessionPositionState();

          this.emit('load');

          if (isPlay) {
            this.kernelPlaying = true;
            this.transitioning = false;
            this.loading = false;
            this.pendingPlayReject = null;
            this.updateMediaSessionState(true);
            this.emit('play');
            resolve(newSound);
          } else {
            this.kernelPlaying = false;
            finalize();
            resolve(newSound);
          }
        } catch (error) {
          if (abortIfStale()) return;
          if (String(error).includes('播放请求已失效')) {
            this.kernelPlaying = false;
            finalize();
            reject(error);
            return;
          }

          console.error('Audio load error:', error);
          this.emit('loaderror', { track, error });

          if (retryCount < maxRetries) {
            retryCount++;
            this.retryCount = retryCount;
            console.log(`Retrying playback (${retryCount}/${maxRetries})...`);
            setTimeout(() => {
              void attempt();
            }, 1000 * retryCount);
            return;
          }

          this.emit('url_expired', track);
          this.kernelPlaying = false;
          if (this.currentSound) {
            this.currentSound.stateValue = 'unloaded';
            this.currentSound.durationSecs = 0;
          }
          finalize();
          reject(new Error('音频加载失败，请尝试切换其他歌曲'));
        }
      };

      void attempt();
    });

    return playPromise.finally(() => {
      // 无论成功或失败都解除操作锁
      if (sequence === this.playSequence) this.releaseOperationLock();
    });
  }

  public getCurrentSound(): AmpSound | null {
    return this.currentSound;
  }

  public getCurrentTrack() {
    return this.currentTrack;
  }

  /** 恢复播放（内核当前处于暂停态时使用），不重新加载 URL */
  public resume(): void {
    this.forceResetOperationLock();

    if (this.kernelPlaying || this.resumePending) return;

    void this.resumeKernelPlayback();
  }

  private async resumeKernelPlayback(): Promise<void> {
    const sequence = this.playSequence;
    this.resumePending = true;
    try {
      const state = await invoke<BootstrapAudio>('audio_resume').catch(async (error) => {
        console.error('恢复播放失败:', error);
        // 失败回复与恢复事件可能交错，重新读取内核实际状态。
        return invoke<BootstrapAudio>('audio_status').catch(() => null);
      });
      if (!state || sequence !== this.playSequence) return;

      this.recoveringOutput = state.recoveringOutput === true;
      this.updateFromKernel(
        state.positionSecs ?? this.basePositionSecs,
        state.durationSecs ?? this.durationSecs,
        state.playing === true,
        true
      );
    } finally {
      this.resumePending = false;
    }
  }

  public stop() {
    this.cancelPendingPlay();
    // 强制重置操作锁并继续执行
    this.forceResetOperationLock();

    try {
      if (this.currentSound) {
        invoke('audio_stop').catch((error) => {
          console.error('停止音频失败:', error);
        });
        this.currentSound.stateValue = 'unloaded';
      }

      this.currentSound = null;
      this.currentTrack = null;
      this.kernelPlaying = false;
      this.recoveringOutput = false;
      this.loading = false;
      this.basePositionSecs = 0;
      this.baseTimestamp = 0;
      this.durationSecs = 0;

      if ('mediaSession' in navigator) {
        navigator.mediaSession.playbackState = 'none';
      }
    } catch (error) {
      console.error('停止音频时发生错误:', error);
    }
  }

  /** AmpSound.stop() 的实现入口：停止当前内核播放，但保留 sound 引用（与旧实现一致） */
  public stopSound(sound: KernelAmpSound): void {
    if (this.currentSound !== sound) { sound.stateValue = 'unloaded'; return; }
    this.cancelPendingPlay();
    this.forceResetOperationLock();

    if (sound.stateValue !== 'unloaded') {
      invoke('audio_stop').catch((error) => {
        console.error('停止音频失败:', error);
      });
    }

    sound.stateValue = 'unloaded';
    sound.lastPositionSecs = 0;

    if (this.currentSound === sound) {
      this.kernelPlaying = false;
      this.basePositionSecs = 0;
      this.baseTimestamp = performance.now();
    }
  }

  /** AmpSound.unload() 的实现入口：释放内核资源并清空当前引用 */
  public unloadSound(sound: KernelAmpSound): void {
    this.stopSound(sound);
    sound.stateValue = 'unloaded';
    sound.durationSecs = 0;

    if (this.currentSound === sound) {
      this.currentSound = null;
      this.kernelPlaying = false;
      this.loading = false;
      this.basePositionSecs = 0;
      this.durationSecs = 0;
    }
  }

  setVolume(volume: number) {
    const normalizedVolume = Math.max(0, Math.min(1, volume));
    this.volumeValue = normalizedVolume;
    localStorage.setItem('volume', normalizedVolume.toString());

    invoke('audio_set_volume', { volume: normalizedVolume }).catch((error) => {
      console.warn('设置音量失败:', error);
    });
  }

  public getVolumeValue(): number {
    return this.volumeValue;
  }

  seek(time: number) {
    // 直接强制重置操作锁
    this.forceResetOperationLock();

    const target = Math.max(0, Number.isFinite(time) ? time : 0);
    const now = performance.now();

    // 先让 UI 立刻跟手
    this.emit('seek_start', target);
    this.basePositionSecs = target;
    this.baseTimestamp = now;
    this.lastLocalSeekTimestamp = now;

    if (!this.currentSound) return;

    this.currentSound.lastPositionSecs = target;

    const requestId = ++this.seekRequestId;
    invoke<AudioSeekResult>('audio_seek', { secs: target })
      .then((result) => {
        if (requestId !== this.seekRequestId) return;

        const positionSecs =
          typeof result?.positionSecs === 'number' && Number.isFinite(result.positionSecs)
            ? Math.max(0, result.positionSecs)
            : target;

        this.basePositionSecs = positionSecs;
        this.baseTimestamp = performance.now();
        this.lastLocalSeekTimestamp = performance.now();
        if (this.currentSound) {
          this.currentSound.lastPositionSecs = positionSecs;
        }

        this.updateMediaSessionPositionState();
        this.emit('seek', positionSecs);
      })
      .catch((error) => {
        console.error('Seek操作失败:', error);
        this.emit('audio_error', { type: 'seek_failed', error });
      });
  }

  pause() {
    this.forceResetOperationLock();

    const sound = this.currentSound;
    if (!sound) return;

    try {
      const frozen = this.getCurrentPosition();
      const now = performance.now();

      this.kernelPlaying = false;
      this.basePositionSecs = frozen;
      this.baseTimestamp = now;
      sound.lastPositionSecs = frozen;

      this.updateMediaSessionState(false);
      this.emit('pause');

      invoke('audio_pause').catch((error) => {
        console.error('暂停音频失败:', error);
      });
    } catch (error) {
      console.error('暂停音频失败:', error);
    }
  }

  public getCurrentPreset(): string | null {
    return localStorage.getItem('currentPreset');
  }

  public setCurrentPreset(preset: string): void {
    localStorage.setItem('currentPreset', preset);
  }

  public setPlaybackRate(rate: number) {
    const targetRate = Number.isFinite(rate) && rate > 0 ? rate : 1;
    if (targetRate === this.playbackRate) return;

    // 先把当前插值位置结算掉，避免换速率后位置跳变
    const currentPosition = this.getCurrentPosition();
    this.basePositionSecs = currentPosition;
    this.baseTimestamp = performance.now();
    this.playbackRate = targetRate;

    if ('mediaSession' in navigator && 'setPositionState' in navigator.mediaSession) {
      this.updateMediaSessionPositionState();
    }

    if (!this.currentSound) return;

    invoke('audio_set_rate', { rate: targetRate }).catch((error) => {
      console.warn('设置播放速率失败:', error);
      this.emit('audio_error', { type: 'rate_failed', error });
    });
  }

  public getPlaybackRate(): number {
    return this.playbackRate;
  }

  // ==================== 位置 / 时长 ====================

  /** 当前播放位置（秒，带插值；暂停时冻结） */
  public getCurrentPosition(): number {
    const sound = this.currentSound;
    if (!sound) return 0;

    let position = this.basePositionSecs;
    if (this.kernelPlaying && this.baseTimestamp > 0) {
      position += ((performance.now() - this.baseTimestamp) / 1000) * this.playbackRate;
    }

    if (this.durationSecs > 0) {
      position = Math.min(position, this.durationSecs);
    }

    return Math.max(0, position);
  }

  public getCurrentDuration(): number {
    return this.durationSecs;
  }

  public isKernelPlaying(): boolean {
    return this.kernelPlaying;
  }

  // ==================== 音频输出设备管理 ====================

  /**
   * 读取内核的可用输出设备和当前选择。
   */
  public async getAudioOutputDevices(): Promise<{
    devices: AudioOutputDevice[];
    currentId: string | null;
  } | null> {
    try {
      const { devices, currentId } = await invoke<AudioDevicesResult>('audio_devices');
      return {
        devices: devices.map((device, index) => ({
          deviceId: device.id,
          label: device.label || `Speaker ${index + 1}`,
          isDefault: device.isDefault
        })),
        currentId
      };
    } catch (error) {
      console.error('枚举音频设备失败:', error);
      return null;
    }
  }

  public initializeOutputDevice(savedId: string): Promise<string | null> {
    return (this.outputDeviceReady ??= (async () => {
      // 窗口重建时沿用内核的设备，避免打断托盘中的播放。
      const kernelId = readBootstrap().audio?.deviceId;
      if (kernelId) return kernelId;

      const selected = await this.applyOutputDevice(savedId);
      if (selected || savedId === 'default') return selected;
      return this.applyOutputDevice('default');
    })());
  }

  public async setAudioOutputDevice(deviceId: string): Promise<string | null> {
    await this.outputDeviceReady;
    return this.applyOutputDevice(deviceId);
  }

  private async applyOutputDevice(deviceId: string): Promise<string | null> {
    try {
      return await invoke<string>('audio_set_device', { deviceId });
    } catch (error) {
      console.error('设置音频输出设备失败:', error);
      return null;
    }
  }

  // ==================== 状态查询 ====================

  // 检查当前音频是否在加载状态（audio_play 尚未完成）
  isLoading(): boolean {
    if (this.loading) return true;
    return this.currentSound?.stateValue === 'loading';
  }

  // 检查音频是否真正在播放：内核 playing + 已加载 + 未暂停
  isActuallyPlaying(): boolean {
    const sound = this.currentSound;
    if (!sound) return false;
    if (this.isLoading()) return false;
    if (sound.stateValue !== 'loaded') return false;
    return this.kernelPlaying;
  }

  /** 供调试/外部查看是否还有内核事件订阅 */
  public disposeKernelListener(): void {
    if (this.unlistenKernel) {
      this.unlistenKernel();
      this.unlistenKernel = null;
    }
  }
}

export const audioService = new AudioService();
export type { AmpSound };
