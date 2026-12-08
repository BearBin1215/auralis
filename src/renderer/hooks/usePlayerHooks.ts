import { cloneDeep } from 'lodash';
import { createDiscreteApi } from 'naive-ui';

import i18n from '@/../i18n/renderer';
import { getMusicLrc, getMusicUrl, getParsingMusicUrl } from '@/api/music';
import { playbackRequestManager } from '@/services/playbackRequestManager';
import { parseLyricDocument, parseLyricSection } from '@/services/lyricLoader';
import { SongSourceConfigManager } from '@/services/SongSourceConfigManager';
import type { ILyric, SongResult } from '@/types/music';
import { getImgUrl, isElectron } from '@/utils';
import { getImageLinearBackground } from '@/utils/linearColor';
import { isLocalPlaybackUrl } from '@/utils/playerUtils';

const { message } = createDiscreteApi(['message']);

type DiskCacheResolveResult = {
  url?: string;
  cached?: boolean;
  queued?: boolean;
};

const getSongArtistText = (songData: SongResult): string => {
  if (songData?.ar?.length) {
    return songData.ar.map((artist) => artist.name).join(' / ');
  }

  if (songData?.song?.artists?.length) {
    return songData.song.artists.map((artist) => artist.name).join(' / ');
  }

  return '';
};

const resolveCachedPlaybackUrl = async (
  url: string | null | undefined,
  songData: SongResult
): Promise<string | null | undefined> => {
  if (!url || !isElectron || !/^https?:\/\//i.test(url)) {
    return url;
  }

  try {
    const result = (await window.electron.ipcRenderer.invoke('resolve-cached-music-url', {
      songId: Number(songData.id),
      source: songData.source,
      url,
      title: songData.name,
      artist: getSongArtistText(songData)
    })) as DiskCacheResolveResult;

    if (result?.url) {
      return result.url;
    }
  } catch (error) {
    console.warn('解析缓存播放地址失败，回退到在线地址:', error);
  }

  return url;
};

/**
 * 获取歌曲播放URL（独立函数）
 */
export const getSongUrl = async (
  id: string | number,
  songData: SongResult,
  isDownloaded: boolean = false,
  requestId?: string
) => {
  const numericId = typeof id === 'string' ? parseInt(id, 10) : id;

  // 动态导入 settingsStore
  const { useSettingsStore } = await import('@/store/modules/settings');
  const settingsStore = useSettingsStore();

  try {
    // 在开始处理前验证请求
    if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
      console.log(`[getSongUrl] 请求已失效: ${requestId}`);
      throw new Error('Request cancelled');
    }

    // 本地曲库与下载页播放传入的本地地址不需要取址与缓存解析
    if (isLocalPlaybackUrl(songData.playMusicUrl)) {
      return songData.playMusicUrl;
    }

    // 已下载且文件仍在：直接读本地文件。优先于在线直链与备用音源——
    // 在线取流会和下载队列抢带宽（边下边播、下载没结束时会一顿一顿），离线时也播不了。
    if (!isDownloaded && isElectron) {
      try {
        const downloadedPath = await window.electron.ipcRenderer.invoke(
          'get-downloaded-path',
          numericId
        );
        if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
          throw new Error('Request cancelled');
        }
        if (typeof downloadedPath === 'string' && downloadedPath) {
          // 原始路径直传：`local://` 是自定义协议，Rust 侧直接按路径打开；
          // URL 编码会把盘符冒号变成 %3A，反而打不开文件
          return `local:///${downloadedPath}`;
        }
      } catch (error) {
        if ((error as Error).message === 'Request cancelled') {
          throw error;
        }
        console.warn('查询已下载文件失败，按在线播放处理:', error);
      }
    }

    if (songData.playMusicUrl) {
      if (isDownloaded) return songData.playMusicUrl;
      return await resolveCachedPlaybackUrl(songData.playMusicUrl, songData);
    }
    // 下载仍优先请求会员下载接口，保留上游返回的音质与文件信息。
    if (isDownloaded && (window as any).__AURALIS_BOOTSTRAP__) {
      try {
        const response = await getMusicUrl(numericId, true);
        const detail = response.data?.data?.[0];
        if (detail?.url && !detail.freeTrialInfo) return detail;
      } catch { /* 下载接口不可用时继续使用共享解析链。 */ }
    }
    // AURALIS-PATCH: 前台点播与后台切歌使用同一原生解析链。
    if ((window as any).__AURALIS_BOOTSTRAP__) {
      const { invoke } = await import('@tauri-apps/api/core');
      const sources = SongSourceConfigManager.getConfig(id)?.sources;
      const result = await invoke<{ url: string }>('resolve_track', {
        song: { ...cloneDeep(songData), ...(sources ? { enabledSources: sources } : {}) },
        level: settingsStore.setData.musicQuality
      });
      if (requestId && !playbackRequestManager.isRequestValid(requestId)) throw new Error('Request cancelled');
      return isDownloaded ? { url: result.url } : resolveCachedPlaybackUrl(result.url, songData);
    }

    // ==================== 自定义API最优先 ====================
    const globalSources = settingsStore.setData.enabledMusicSources || [];
    const useCustomApiGlobally = globalSources.includes('custom');

    const songConfig = SongSourceConfigManager.getConfig(id);
    const useCustomApiForSong = songConfig?.sources.includes('custom' as any) ?? false;

    // 如果全局或歌曲专属设置中启用了自定义API，则最优先尝试
    if ((useCustomApiGlobally || useCustomApiForSong) && settingsStore.setData.customApiPlugin) {
      console.log(`优先级 1: 尝试使用自定义API解析歌曲 ${id}...`);
      try {
        const { parseFromCustomApi } = await import('@/api/parseFromCustomApi');
        const customResult = await parseFromCustomApi(
          numericId,
          cloneDeep(songData),
          settingsStore.setData.musicQuality || 'higher'
        );

        // 验证请求
        if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
          console.log(`[getSongUrl] 自定义API解析后请求已失效: ${requestId}`);
          throw new Error('Request cancelled');
        }

        if (
          customResult &&
          customResult.data &&
          customResult.data.data &&
          customResult.data.data.url
        ) {
          console.log('自定义API解析成功！');
          if (isDownloaded) return customResult.data.data as any;
          return await resolveCachedPlaybackUrl(customResult.data.data.url, songData);
        } else {
          console.log('自定义API解析失败，将使用默认降级流程...');
          message.warning(i18n.global.t('player.reparse.customApiFailed'));
        }
      } catch (error) {
        console.error('调用自定义API时发生错误:', error);
        if ((error as Error).message === 'Request cancelled') {
          throw error;
        }
        message.error(i18n.global.t('player.reparse.customApiError'));
      }
    }

    // 如果有自定义音源设置，直接使用getParsingMusicUrl获取URL
    if (songConfig) {
      try {
        console.log(`使用自定义音源解析歌曲 ID: ${id}`);
        const res = await getParsingMusicUrl(numericId, cloneDeep(songData));
        console.log('res', res);

        // 验证请求
        if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
          console.log(`[getSongUrl] 自定义音源解析后请求已失效: ${requestId}`);
          throw new Error('Request cancelled');
        }

        if (res && res.data && res.data.data && res.data.data.url) {
          return await resolveCachedPlaybackUrl(res.data.data.url, songData);
        }
        console.warn('自定义音源解析失败，使用默认音源');
      } catch (error) {
        console.error('error', error);
        if ((error as Error).message === 'Request cancelled') {
          throw error;
        }
        console.error('自定义音源解析出错:', error);
      }
    }

    // 正常获取URL流程
    const { data } = await getMusicUrl(numericId, isDownloaded);

    // 验证请求
    if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
      console.log(`[getSongUrl] 获取官方URL后请求已失效: ${requestId}`);
      throw new Error('Request cancelled');
    }

    if (data && data.data && data.data[0]) {
      const songDetail = data.data[0];
      const hasNoUrl = !songDetail.url;
      const isTrial = !!songDetail.freeTrialInfo;

      if (hasNoUrl || isTrial) {
        console.log(`官方URL无效 (无URL: ${hasNoUrl}, 试听: ${isTrial})，进入内置备用解析...`);
        const res = await getParsingMusicUrl(numericId, cloneDeep(songData));
        // 验证请求
        if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
          console.log(`[getSongUrl] 备用解析后请求已失效: ${requestId}`);
          throw new Error('Request cancelled');
        }
        if (isDownloaded) return res?.data?.data as any;
        const parsedUrl = res?.data?.data?.url || null;
        return await resolveCachedPlaybackUrl(parsedUrl, songData);
      }

      console.log('官方API解析成功！');
      if (isDownloaded) return songDetail as any;
      return await resolveCachedPlaybackUrl(songDetail.url, songData);
    }

    console.log('官方API返回数据结构异常，进入内置备用解析...');
    const res = await getParsingMusicUrl(numericId, cloneDeep(songData));
    // 验证请求
    if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
      console.log(`[getSongUrl] 备用解析后请求已失效: ${requestId}`);
      throw new Error('Request cancelled');
    }
    if (isDownloaded) return res?.data?.data as any;
    const parsedUrl = res?.data?.data?.url || null;
    return await resolveCachedPlaybackUrl(parsedUrl, songData);
  } catch (error) {
    if ((error as Error).message === 'Request cancelled') {
      throw error;
    }
    // AURALIS-PATCH: 原生链已执行全部备用音源，失败后不要再从浏览器启动另一轮解析。
    if ((window as any).__AURALIS_BOOTSTRAP__) throw error;
    console.error('官方API请求失败，进入内置备用解析流程:', error);
    const res = await getParsingMusicUrl(numericId, cloneDeep(songData));
    if (isDownloaded) return res?.data?.data as any;
    const parsedUrl = res?.data?.data?.url || null;
    return await resolveCachedPlaybackUrl(parsedUrl, songData);
  }
};

/**
 * useSongUrl hook（兼容旧代码）
 */
export const useSongUrl = () => {
  return { getSongUrl };
};

/**
 * 使用新的 yrcParser 解析歌词（独立函数）
 *
 * 解析实现放在 `services/lyricLoader.ts`：桌面歌词窗在后台自取歌词时用的是同一份，
 * 逐字歌词与翻译行对齐的规则不会两边走样。
 */
const parseLyrics = parseLyricSection;

/**
 * 加载歌词（独立函数）
 */
export const loadLrc = async (id: string | number): Promise<ILyric> => {
  try {
    const numericId = typeof id === 'string' ? parseInt(id, 10) : id;
    // 本地曲库使用非网易云 ID，不向在线歌词接口传 NaN。
    if (!Number.isFinite(numericId) || numericId <= 0) return parseLyricDocument({});
    let lyricData: any;

    if (isElectron) {
      try {
        lyricData = await window.electron.ipcRenderer.invoke('get-cached-lyric', numericId);
      } catch (error) {
        console.warn('读取磁盘歌词缓存失败:', error);
      }
    }

    if (!lyricData) {
      const { data } = await getMusicLrc(numericId);
      lyricData = data;

      if (isElectron && lyricData) {
        void window.electron.ipcRenderer
          .invoke('cache-lyric', numericId, lyricData)
          .catch((error) => console.warn('写入磁盘歌词缓存失败:', error));
      }
    }

    return parseLyricDocument(lyricData ?? {});
  } catch (err) {
    console.error('Error loading lyrics:', err);
    return {
      lrcTimeArray: [],
      lrcArray: [],
      hasWordByWord: false
    };
  }
};

/**
 * useLyrics hook（兼容旧代码）
 */
export const useLyrics = () => {
  return { loadLrc, parseLyrics };
};

/**
 * 获取歌曲详情
 */
export const useSongDetail = () => {
  const { getSongUrl } = useSongUrl();

  const getSongDetail = async (playMusic: SongResult, requestId?: string) => {
    // 验证请求
    if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
      console.log(`[getSongDetail] 请求已失效: ${requestId}`);
      throw new Error('Request cancelled');
    }

    if (playMusic.expiredAt && playMusic.expiredAt < Date.now()) {
      // 本地音乐（local:// 协议）不会过期，跳过清除
      if (!isLocalPlaybackUrl(playMusic.playMusicUrl)) {
        console.info(`歌曲已过期，重新获取: ${playMusic.name}`);
        playMusic.playMusicUrl = undefined;
      }
    }

    try {
      const playMusicUrl =
        playMusic.playMusicUrl || (await getSongUrl(playMusic.id, playMusic, false, requestId));

      // 验证请求
      if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
        console.log(`[getSongDetail] URL获取后请求已失效: ${requestId}`);
        throw new Error('Request cancelled');
      }

      playMusic.createdAt = Date.now();
      // 半小时后过期
      playMusic.expiredAt = playMusic.createdAt + 1800000;
      const { backgroundColor, primaryColor } =
        playMusic.backgroundColor && playMusic.primaryColor
          ? playMusic
          : await getImageLinearBackground(getImgUrl(playMusic?.picUrl, '30y30'));

      // 验证请求
      if (requestId && !playbackRequestManager.isRequestValid(requestId)) {
        console.log(`[getSongDetail] 背景色获取后请求已失效: ${requestId}`);
        throw new Error('Request cancelled');
      }

      playMusic.playLoading = false;
      return { ...playMusic, playMusicUrl, backgroundColor, primaryColor } as SongResult;
    } catch (error) {
      if ((error as Error).message === 'Request cancelled') {
        throw error;
      }
      console.error('获取音频URL失败:', error);
      playMusic.playLoading = false;
      throw error;
    }
  };

  return { getSongDetail };
};
