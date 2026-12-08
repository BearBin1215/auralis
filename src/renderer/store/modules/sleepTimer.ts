import { isTauri } from '@tauri-apps/api/core';
import { defineStore } from 'pinia';
import { computed, ref } from 'vue';

import i18n from '@/../i18n/renderer';
import { getLocalStorageItem } from '@/utils/playerUtils';

// 定时关闭类型
export enum SleepTimerType {
  NONE = 'none',
  TIME = 'time',
  SONGS = 'songs',
  PLAYLIST_END = 'end'
}

// 定时关闭信息
export interface SleepTimerInfo {
  revision?: number;
  type: SleepTimerType;
  value: number;
  endTime?: number;
  startSongIndex?: number;
  remainingSongs?: number;
}

/**
 * 定时关闭管理 Store
 * 负责：定时关闭功能
 */
export const useSleepTimerStore = defineStore('sleepTimer', () => {
  const nativeTimer = isTauri();
  // ==================== 状态 ====================
  const sleepTimer = ref<SleepTimerInfo>(
    getLocalStorageItem('sleepTimer', {
      type: SleepTimerType.NONE,
      value: 0
    })
  );
  const showSleepTimer = ref(false);
  const timerInterval = ref<number | null>(null);
  let kernelRevision = -1;

  /**
   * 把定时状态同步给 Rust（AURALIS-PATCH）。
   *
   * Rust 统一执行到期暂停与曲数递减；渲染层只在用户修改时提交，收到状态后不再回传。
   */
  const applyKernelSleepTimer = (state: SleepTimerInfo | null) => {
    if (!state || (state.revision !== undefined && state.revision < kernelRevision)) return;
    if (state.revision !== undefined) kernelRevision = state.revision;
    sleepTimer.value = state;
  };

  const syncKernelSleepTimer = async () => {
    const electron = (window as any).electron;
    if (!electron?.ipcRenderer) return;
    const timer = sleepTimer.value;
    const payload: Record<string, unknown> = { type: timer.type, value: timer.value };
    if (timer.type === SleepTimerType.TIME && timer.endTime) {
      payload.endTime = timer.endTime;
    }
    if (timer.type === SleepTimerType.SONGS) {
      payload.remainingSongs = timer.remainingSongs || 0;
    }
    try {
      if (nativeTimer) {
        applyKernelSleepTimer(await electron.ipcRenderer.invoke('sleep-timer:sync', payload));
      } else {
        electron.ipcRenderer.send('sleep-timer:sync', payload);
      }
    } catch (error) {
      console.warn('[sleepTimer] 同步定时状态到内核失败:', error);
    }
  };

  // AURALIS-PATCH: Rust 统一计时与计数，恢复窗口只读取状态，避免重新启用已完成的定时器。
  if (nativeTimer) {
    window.electron.ipcRenderer.on('sleep-timer:state', (_, state) => applyKernelSleepTimer(state));
  }

  // ==================== Computed ====================
  const currentSleepTimer = computed(() => sleepTimer.value);
  const hasSleepTimerActive = computed(() => sleepTimer.value.type !== SleepTimerType.NONE);

  const sleepTimerRemainingTime = computed(() => {
    if (sleepTimer.value.type === SleepTimerType.TIME && sleepTimer.value.endTime) {
      const remaining = Math.max(0, sleepTimer.value.endTime - Date.now());
      return Math.ceil(remaining / 60000);
    }
    return 0;
  });

  const sleepTimerRemainingSongs = computed(() => {
    if (sleepTimer.value.type === SleepTimerType.SONGS) {
      return sleepTimer.value.remainingSongs || 0;
    }
    return 0;
  });

  // ==================== Actions ====================

  /**
   * 按时间设置定时关闭
   */
  const setSleepTimerByTime = (minutes: number) => {
    if (minutes <= 0) {
      return false;
    }
    clearSleepTimer(false);

    const endTime = Date.now() + minutes * 60 * 1000;

    sleepTimer.value = {
      type: SleepTimerType.TIME,
      value: minutes,
      endTime
    };

    if (!nativeTimer) timerInterval.value = window.setInterval(() => {
      checkSleepTimer();
    }, 1000) as unknown as number;

    syncKernelSleepTimer();
    console.log(`设置定时关闭: ${minutes}分钟后`);
    return true;
  };

  /**
   * 按歌曲数设置定时关闭
   */
  const setSleepTimerBySongs = async (songs: number) => {
    if (songs <= 0) {
      return false;
    }
    clearSleepTimer(false);

    const { usePlaylistStore } = await import('./playlist');
    const playlistStore = usePlaylistStore();

    sleepTimer.value = {
      type: SleepTimerType.SONGS,
      value: songs,
      startSongIndex: playlistStore.playListIndex,
      remainingSongs: songs
    };

    syncKernelSleepTimer();
    console.log(`设置定时关闭: 再播放${songs}首歌后`);
    return true;
  };

  /**
   * 播放列表结束时关闭
   */
  const setSleepTimerAtPlaylistEnd = () => {
    clearSleepTimer(false);

    sleepTimer.value = {
      type: SleepTimerType.PLAYLIST_END,
      value: 0
    };

    syncKernelSleepTimer();
    console.log('设置定时关闭: 播放列表结束时');
    return true;
  };

  /**
   * 取消定时关闭
   */
  const clearSleepTimer = (sync = true) => {
    if (timerInterval.value) {
      window.clearInterval(timerInterval.value);
      timerInterval.value = null;
    }

    sleepTimer.value = {
      type: SleepTimerType.NONE,
      value: 0
    };

    if (sync) void syncKernelSleepTimer();
    console.log('取消定时关闭');
    return true;
  };

  /**
   * 检查定时关闭是否应该触发
   */
  const checkSleepTimer = () => {
    if (nativeTimer) return;
    if (sleepTimer.value.type === SleepTimerType.NONE) {
      return;
    }

    if (sleepTimer.value.type === SleepTimerType.TIME && sleepTimer.value.endTime) {
      if (Date.now() >= sleepTimer.value.endTime) {
        stopPlayback();
      }
    }
  };

  /**
   * 停止播放并清除定时器
   */
  const stopPlayback = async () => {
    if (nativeTimer) {
      applyKernelSleepTimer(await window.electron.ipcRenderer.invoke('sleep-timer:stop'));
      return;
    }
    console.log('定时器触发：停止播放');

    const { usePlayerCoreStore } = await import('./playerCore');
    const playerCore = usePlayerCoreStore();
    const { audioService } = await import('@/services/audioService');

    if (playerCore.isPlaying) {
      playerCore.setIsPlay(false);
      audioService.pause();
    }

    // 发送通知
    if (window.electron?.ipcRenderer) {
      window.electron.ipcRenderer.send('show-notification', {
        title: i18n.global.t('player.sleepTimer.timerEnded'),
        body: i18n.global.t('player.sleepTimer.playbackStopped')
      });
    }

    clearSleepTimer();
  };

  /**
   * 监听歌曲变化，处理按歌曲数定时和播放列表结束定时
   */
  const handleSongChange = async () => {
    if (nativeTimer) {
      applyKernelSleepTimer(await window.electron.ipcRenderer.invoke('sleep-timer:track-changed'));
      return;
    }
    console.log('歌曲已切换，检查定时器状态:', sleepTimer.value);

    // 处理按歌曲数定时
    if (
      sleepTimer.value.type === SleepTimerType.SONGS &&
      sleepTimer.value.remainingSongs !== undefined
    ) {
      sleepTimer.value.remainingSongs--;
      console.log(`剩余歌曲数: ${sleepTimer.value.remainingSongs}`);

      if (sleepTimer.value.remainingSongs <= 0) {
        console.log('已播放完设定的歌曲数，停止播放');
        stopPlayback();
        setTimeout(() => {
          stopPlayback();
        }, 1000);
      } else {
        // 后台切歌时 Rust 会自己递减；这里把最新剩余数同步过去，避免两边算错。
        syncKernelSleepTimer();
      }
    }

    // 处理播放列表结束定时
    if (sleepTimer.value.type === SleepTimerType.PLAYLIST_END) {
      const { usePlaylistStore } = await import('./playlist');
      const playlistStore = usePlaylistStore();

      const isLastSong = playlistStore.playListIndex === playlistStore.playList.length - 1;

      if (isLastSong && playlistStore.playMode !== 1) {
        console.log('已到达播放列表末尾，将在当前歌曲结束后停止播放');
        sleepTimer.value = {
          type: SleepTimerType.SONGS,
          value: 1,
          remainingSongs: 1
        };
      }
    }
  };

  /**
   * 设置定时器弹窗显示状态
   */
  const setShowSleepTimer = (value: boolean) => {
    showSleepTimer.value = value;
  };

  return {
    // 状态
    sleepTimer,
    showSleepTimer,

    // Computed
    currentSleepTimer,
    hasSleepTimerActive,
    sleepTimerRemainingTime,
    sleepTimerRemainingSongs,

    // Actions
    setSleepTimerByTime,
    setSleepTimerBySongs,
    setSleepTimerAtPlaylistEnd,
    clearSleepTimer,
    checkSleepTimer,
    stopPlayback,
    handleSongChange,
    syncKernelSleepTimer,
    applyKernelSleepTimer,
    setShowSleepTimer
  };
}, {
  persist: {
    key: 'sleep-timer-store',
    storage: localStorage,
    pick: ['sleepTimer']
  }
});
