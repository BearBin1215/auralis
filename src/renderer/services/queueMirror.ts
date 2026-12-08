// AURALIS-PATCH: Rust 依据镜像队列、播放模式和私人 FM 标记切歌。恢复窗口时暂停自动同步，等界面应用原生快照。
import { throttle } from 'lodash';
import { watch } from 'vue';

import { usePlayerCoreStore } from '@/store/modules/playerCore';
import { usePlaylistStore } from '@/store/modules/playlist';
import type { SongResult } from '@/types/music';
import { isElectron } from '@/utils';
import { isLocalPlaybackUrl } from '@/utils/playerUtils';

import { SongSourceConfigManager } from './SongSourceConfigManager';

/** 后台只需要曲目信息，剔除歌词等大字段。 */
const HEAVY_FIELDS = ['lyric', 'song', 'backgroundColor', 'primaryColor'] as const;

/** 合并短时间内的多次变化（切歌会同时改索引和当前歌曲）。 */
const SYNC_DELAY_MS = 400;

let lastFields = '';
let lastSongs = '';
let paused = false;
let pendingFlush: Promise<void> = Promise.resolve();
let syncNow: (() => Promise<void>) | undefined;
export const flushQueueMirror = async () => { await syncNow?.(); };
export const pauseQueueMirror = (value: boolean) => {
  paused = value;
  if (!value) void syncNow?.();
};

/**
 * 保留后台切歌需要的播放地址：本地文件一直带；在线地址只在没过期时带。
 *
 * 在线地址可能来自自定义 API / 外挂直链 / 磁盘缓存，Rust 自己解析不出来；只要
 * `expiredAt` 还没到就直接复用，过期了再让 Rust 走官方接口或外挂平台重新解析。
 */
const exportSong = (song: SongResult): Record<string, unknown> => {
  const copy: Record<string, unknown> = { ...song };
  const sources = SongSourceConfigManager.getConfig(song.id)?.sources;
  if (sources?.length) copy.enabledSources = sources;
  for (const key of HEAVY_FIELDS) {
    delete copy[key];
  }
  const url = song.playMusicUrl;
  const reusable =
    isLocalPlaybackUrl(url) ||
    (typeof url === 'string' &&
      /^https?:\/\//i.test(url) &&
      typeof song.expiredAt === 'number' &&
      song.expiredAt > Date.now());
  if (reusable && url) {
    copy.playMusicUrl = url;
  } else {
    delete copy.playMusicUrl;
  }
  return copy;
};

/** 取队列快照并发送；内容没变就不重复发。 */
const flush = async (
  playlist: ReturnType<typeof usePlaylistStore>,
  playerCore: ReturnType<typeof usePlayerCoreStore>
) => {
  const songs = (playlist.playList || []).map(exportSong);

  // 当前播放歌曲可能来自播放列表之外的入口（日推点播等），按 id 反查一次，
  // 让 Rust 的「下一首」从真实位置往后走。
  let index = playlist.playListIndex ?? 0;
  const currentId = playerCore.playMusic?.id;
  if (currentId !== undefined && currentId !== null) {
    const found = songs.findIndex((song) => String(song.id) === String(currentId));
    if (found !== -1) index = found;
  }
  if (songs.length === 0) index = 0;
  else index = Math.max(0, Math.min(index, songs.length - 1));

  const fields = {
    index,
    currentSongId: currentId ?? null,
    mode: Number(playlist.playMode) || 0,
    isFm: playerCore.isFmPlaying === true
  };
  const serializedSongs = JSON.stringify(songs);
  const serializedFields = JSON.stringify(fields);
  const songsChanged = serializedSongs !== lastSongs;
  if (!songsChanged && serializedFields === lastFields) return;

  try {
    // invoke 回复后才记录已发送内容；索引变化不重传未改变的列表。
    await window.electron.ipcRenderer.invoke('queue:sync', songsChanged ? { ...fields, songs } : fields);
    lastFields = serializedFields;
    lastSongs = serializedSongs;
  } catch (error) {
    console.warn('[queueMirror] 同步队列失败:', error);
  }
};

/** 原生队列为空的冷启动中调用，自动同步尚未启动。 */
export const syncSavedQueue = () => flush(usePlaylistStore(), usePlayerCoreStore());

/**
 * 启动队列镜像。只能在主窗口初始化时调用一次（歌词窗不需要队列）。
 */
export const initQueueMirror = () => {
  if (!isElectron || syncNow) return;

  const playlist = usePlaylistStore();
  const playerCore = usePlayerCoreStore();

  // trailing 节流而非 debounce：连续切歌时至少每 400ms 同步一次，不会被无限推迟。
  const sync = () => {
    pendingFlush = pendingFlush.then(() => {
      if (!paused) return flush(playlist, playerCore);
    });
    return pendingFlush;
  };
  syncNow = sync;
  const schedule = throttle(sync, SYNC_DELAY_MS, {
    leading: true
  });

  watch(
    [
      // playList 是 shallowRef：替换和 triggerRef 都会触发；歌曲详情回填不会，但那份数据
      // 对 Rust 只多不少（id/name/ar 已经在），不影响后台切歌。
      () => playlist.playList,
      () => playlist.playListIndex,
      () => playerCore.playMusic?.id,
      () => playlist.playMode,
      () => playerCore.isFmPlaying
    ],
    schedule,
    { immediate: true, flush: 'sync' }
  );

  const flushPending = () => {
    schedule.cancel();
    void sync();
  };
  // 关闭到托盘时可能还有尚未同步的队列变更。
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) flushPending();
  });
  window.addEventListener('pagehide', flushPending);
};
