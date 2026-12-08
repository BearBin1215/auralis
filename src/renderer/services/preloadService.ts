import { invoke } from '@tauri-apps/api/core';

import type { PreloadedTrack } from '@/types/audio';
import type { SongResult } from '@/types/music';

/** Rust 内核 audio_probe 的返回值 */
interface AudioProbeResult {
  durationMs: number;
  sampleRate: number;
  channels: number;
}

class PreloadService {
  private loadingPromises: Map<string | number, Promise<PreloadedTrack>> = new Map();
  private preloadedTracks: Map<string | number, PreloadedTrack> = new Map();

  /**
   * 加载并验证音频（使用内核 audio_probe 只探测元数据）
   * 如果已经在加载中，返回现有的 Promise
   * 如果已经加载完成，返回缓存的 PreloadedTrack
   */
  public async load(song: SongResult): Promise<PreloadedTrack> {
    if (!song || !song.id) {
      throw new Error('无效的歌曲对象');
    }

    // 1. 检查是否有正在进行的加载
    if (this.loadingPromises.has(song.id)) {
      console.log(`[PreloadService] 歌曲 ${song.name} 正在加载中，复用现有请求`);
      return this.loadingPromises.get(song.id)!;
    }

    // 2. 检查是否有已完成的缓存
    if (this.preloadedTracks.has(song.id)) {
      const track = this.preloadedTracks.get(song.id)!;
      if (track.state() === 'loaded') {
        console.log(`[PreloadService] 歌曲 ${song.name} 已预加载完成，直接使用`);
        return track;
      } else {
        // 如果缓存的音频状态不正常，清理并重新加载
        this.preloadedTracks.delete(song.id);
      }
    }

    // 3. 开始新的加载过程
    const loadPromise = this._performLoad(song);
    this.loadingPromises.set(song.id, loadPromise);

    try {
      const track = await loadPromise;
      this.preloadedTracks.set(song.id, track);
      return track;
    } finally {
      this.loadingPromises.delete(song.id);
    }
  }

  /**
   * 执行实际的探测和校验逻辑
   */
  private async _performLoad(song: SongResult): Promise<PreloadedTrack> {
    console.log(`[PreloadService] 开始加载歌曲: ${song.name}`);

    if (!song.playMusicUrl) {
      throw new Error('歌曲没有 URL');
    }

    const url = song.playMusicUrl;

    // 界面重建后内核可能还在播这首歌：直接用内核的地址与时长，不再发探测请求。
    const boot = ((window as any).__AURALIS_BOOTSTRAP__ || {}) as {
      audio?: { playing?: boolean; url?: string | null; durationSecs?: number };
      nowPlaying?: { id?: string | number } | null;
    };
    const kernelAudio = boot.audio;
    if (
      kernelAudio?.playing &&
      kernelAudio.url &&
      boot.nowPlaying?.id !== undefined &&
      String(boot.nowPlaying.id) === String(song.id)
    ) {
      const durationSecs = kernelAudio.durationSecs || 0;
      console.log(`[PreloadService] 复用内核正在播放的音频: ${song.name}`);
      return {
        url: kernelAudio.url,
        durationSecs,
        state: () => 'loaded' as const,
        duration: () => durationSecs
      };
    }

    // 用内核探测元数据（不占解码链）
    const probe = await invoke<AudioProbeResult>('audio_probe', { url });
    const duration = (probe?.durationMs || 0) / 1000;
    const expectedDuration = (song.dt || 0) / 1000;

    if (expectedDuration > 0 && duration > 0) {
      const durationDiff = Math.abs(duration - expectedDuration);
      // 如果实际时长远小于预期（可能是试听版），记录警告
      if (duration < expectedDuration * 0.5 && durationDiff > 10) {
        console.warn(
          `[PreloadService] 时长严重不足：实际 ${duration.toFixed(1)}s, 预期 ${expectedDuration.toFixed(1)}s (${song.name})，可能是试听版`
        );
        // 通过自定义事件通知上层，可用于后续自动切换音源
        window.dispatchEvent(
          new CustomEvent('audio-duration-mismatch', {
            detail: {
              songId: song.id,
              songName: song.name,
              actualDuration: duration,
              expectedDuration
            }
          })
        );
      } else if (durationDiff > 5) {
        console.warn(
          `[PreloadService] 时长差异警告：实际 ${duration.toFixed(1)}s, 预期 ${expectedDuration.toFixed(1)}s (${song.name})`
        );
      }
    }

    return {
      url,
      durationSecs: duration,
      state: () => 'loaded' as const,
      duration: () => duration
    };
  }

  /**
   * 取消特定歌曲的预加载
   * 注意：Promise 无法真正取消，但我们可以清理结果
   */
  public cancel(songId: string | number) {
    if (this.preloadedTracks.has(songId)) {
      this.preloadedTracks.delete(songId);
      console.log(`[PreloadService] 取消预加载: ${songId}`);
    }
    // loadingPromises 中的任务会继续执行，但因为 preloadedTracks 中没有记录，
    // 下次请求时会重新加载
  }

  /**
   * 获取已预加载的音频元数据（如果存在）
   */
  public getPreloadedSound(songId: string | number): PreloadedTrack | undefined {
    return this.preloadedTracks.get(songId);
  }

  /**
   * 消耗（使用）已预加载的音频
   * 从缓存中移除（生命周期由调用方管理）
   * @returns 预加载的 PreloadedTrack，如果没有则返回 undefined
   */
  public consume(songId: string | number): PreloadedTrack | undefined {
    const track = this.preloadedTracks.get(songId);
    if (track) {
      this.preloadedTracks.delete(songId);
      console.log(`[PreloadService] 消耗预加载的歌曲: ${songId}`);
      return track;
    }
    return undefined;
  }

  /**
   * 清理所有预加载资源
   */
  public clearAll() {
    this.preloadedTracks.clear();
    this.loadingPromises.clear();
  }
}

export const preloadService = new PreloadService();