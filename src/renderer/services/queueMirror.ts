/**
 * 播放队列镜像（AMP-PATCH）
 *
 * 界面被后台策略销毁后，托盘与系统媒体键的上一首/下一首由 Rust 接管；那边不知道
 * 播放列表，所以这里把「歌曲列表 + 当前索引 + 音质档位 + 登录 cookie」同步过去
 * （通道 queue:sync）。Rust 侧存在进程级静态变量里，跟窗口生命周期无关；
 * 界面重建先读取 Rust 快照，再启动镜像；恢复期间暂停发送。
 *
 * 播放模式与私人 FM 标志也要同步：后台播完一首时 Rust 要按和渲染层
 * `MusicHook.ts` 的 `end` 处理一样的语义决定下一首（单曲循环重播、FM 再取一首、
 * 其它按列表推进），只看歌曲列表是判断不出来的。
 *
 * 挂在渲染层 store 的现有状态上（不新建 store），只在队列/当前曲目/音质变化时发。
 */
import { throttle } from 'lodash';
import { watch } from 'vue';

import { usePlayerCoreStore } from '@/store/modules/playerCore';
import { usePlaylistStore } from '@/store/modules/playlist';
import { useSettingsStore } from '@/store/modules/settings';
import { useUserStore } from '@/store/modules/user';
import type { SongResult } from '@/types/music';
import { isElectron } from '@/utils';
import { isLocalPlaybackUrl } from '@/utils/playerUtils';

/** 后台只需要曲目信息，剔除歌词等大字段。 */
const HEAVY_FIELDS = ['lyric', 'song', 'backgroundColor', 'primaryColor'] as const;

/** 合并短时间内的多次变化（切歌会同时改索引和当前歌曲）。 */
const SYNC_DELAY_MS = 400;

let started = false;
let lastSerialized = '';
let lastSongs = '';
let paused = false;
let pendingFlush: Promise<void> = Promise.resolve();
let syncNow: (() => Promise<void>) | undefined;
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
  playerCore: ReturnType<typeof usePlayerCoreStore>,
  settings: ReturnType<typeof useSettingsStore>
) => {
  if (paused) return;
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

  const cookie = localStorage.getItem('token') || '';
  const payload: Record<string, unknown> = {
    songs,
    index,
    level: settings.setData?.musicQuality || 'higher',
    // 播放模式：0 列表循环 / 1 单曲循环 / 2 随机 / 3 心动（取值见 usePlayMode.ts）。
    // 后台播完时 Rust 靠它决定重播、随机还是顺序推进。
    mode: Number(playlist.playMode) || 0,
    // 私人 FM 的队列只有 1 首，播完不是「重播」而是「再取一首」，必须显式告诉 Rust。
    isFm: playerCore.isFmPlaying === true,
    // 启用的外挂音源：官方接口拿不到地址时，Rust 按这个名单兜底解析（空数组＝全关）。
    sources: settings.setData?.enabledMusicSources || []
  };
  // 没登录就不带 cookie 字段（空串对 Rust 没意义）。
  if (cookie) payload.cookie = cookie;

  const serializedSongs = JSON.stringify(songs);
  const serialized = JSON.stringify(payload);
  if (serialized === lastSerialized) return;
  if (serializedSongs === lastSongs) delete payload.songs;

  try {
    // invoke 回复后才记录已发送内容；索引变化不重传未改变的列表。
    await (window as any).electron?.ipcRenderer?.invoke('queue:sync', payload);
    lastSerialized = serialized;
    lastSongs = serializedSongs;
  } catch (error) {
    console.warn('[queueMirror] 同步队列失败:', error);
  }
};

/**
 * 启动队列镜像。只能在主窗口初始化时调用一次（歌词窗不需要队列）。
 */
export const initQueueMirror = () => {
  if (!isElectron || started) return;
  started = true;

  const playlist = usePlaylistStore();
  const playerCore = usePlayerCoreStore();
  const settings = useSettingsStore();
  const user = useUserStore();

  // trailing 节流而非 debounce：连续切歌时至少每 400ms 同步一次，不会被无限推迟。
  const sync = () => {
    pendingFlush = pendingFlush.then(() => flush(playlist, playerCore, settings));
    return pendingFlush;
  };
  syncNow = sync;
  const schedule = throttle(sync, SYNC_DELAY_MS, {
    leading: false
  });

  watch(
    [
      // playList 是 shallowRef：替换和 triggerRef 都会触发；歌曲详情回填不会，但那份数据
      // 对 Rust 只多不少（id/name/ar 已经在），不影响后台切歌。
      () => playlist.playList,
      () => playlist.playListIndex,
      () => playerCore.playMusic?.id,
      () => settings.setData?.musicQuality,
      // 这两个值变了也要立刻同步：托盘/后台播完的决策完全靠它们。
      () => playlist.playMode,
      () => playerCore.isFmPlaying,
      () => JSON.stringify(settings.setData?.enabledMusicSources),
      () => user.user?.userId,
      () => user.loginType
    ],
    schedule,
    { immediate: true }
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
