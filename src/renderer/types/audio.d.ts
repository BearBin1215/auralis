// 扩展 AudioContext 以支持 setSinkId (Chromium 110+)
interface AudioContext {
  setSinkId(sinkId: string): Promise<void>;
  readonly sinkId: string;
}

// 音频输出设备类型
export type AudioOutputDevice = {
  deviceId: string;
  label: string;
  isDefault: boolean;
};

/**
 * 原生播放内核（Rust 侧）对应的音频对象，替代原先基于 Web Audio 的播放库对象。
 * 上层组件只使用这里列出的成员，不感知内核实现。
 */
export interface AuralisSound {
  url: string;
  /** 解码器状态：loaded 表示可以播放，loading 表示 audio_play 尚未完成 */
  state(): 'loaded' | 'loading' | 'unloaded';
  /** 无参：返回当前播放位置（秒，带插值） */
  seek(): number;
  /** 带参：跳转到指定位置（秒） */
  seek(to: number): void;
  /** 总时长（秒） */
  duration(): number;
  playing(): boolean;
  /** 恢复播放（内核处于暂停态时） */
  play(): void;
  pause(): void;
  stop(): void;
  unload(): void;
  /** 无参读音量，带参设置音量（0-1） */
  volume(v?: number): number;
  rate(r?: number): void;
}

/**
 * 预加载结果。只描述音频元数据（由 audio_probe 探测），
 * 不持有解码器实例；真正播放时由 audio_play 重新创建解码链。
 */
export interface PreloadedTrack {
  url: string;
  durationSecs: number;
  state(): 'loaded' | 'loading' | 'unloaded';
  duration(): number;
}
