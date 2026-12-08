/**
 * 后台播放记录补记（AURALIS-PATCH）
 *
 * 界面销毁期间由 Rust 推进的歌曲不会经过 `handlePlayMusic`，听歌历史/播放次数会
 * 漏记。Rust 把后台切到的歌按顺序存在应用数据目录，界面重建或下次启动时在这里
 * 取走并合并进 playHistory。
 */
import { usePlayHistoryStore } from '@/store/modules/playHistory';
import type { SongResult } from '@/types/music';
import { isElectron } from '@/utils';

export const applyBackgroundHistory = async (pending?: SongResult[]) => {
  if (!isElectron) return;
  const electron = (window as any).electron;
  if (!electron?.ipcRenderer) return;

  try {
    const songs = (pending ?? await electron.ipcRenderer.invoke('background-history:take')) as
      | SongResult[]
      | null;
    if (!Array.isArray(songs) || songs.length === 0) return;
    const playHistoryStore = usePlayHistoryStore();
    // 文件按播放顺序存，addMusic 会 unshift，最终最新的记录排在前面。
    songs.forEach((song) => {
      if (song && song.id !== undefined && song.id !== null) {
        playHistoryStore.addMusic(song);
      }
    });
    console.log('[history] 已合并后台播放记录:', songs.length);
  } catch (error) {
    console.warn('[history] 合并后台播放记录失败:', error);
  }
};
