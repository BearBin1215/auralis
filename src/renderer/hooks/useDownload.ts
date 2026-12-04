import { cloneDeep } from 'lodash';
import { useMessage } from 'naive-ui';
import { ref } from 'vue';
import { useI18n } from 'vue-i18n';

import { getMusicLrc } from '@/api/music';
import { getSongUrl } from '@/store/modules/player';
import type { SongResult } from '@/types/music';
import { isElectron } from '@/utils';

const ipcRenderer = isElectron ? window.electron.ipcRenderer : null;

// 全局下载管理（闭包模式）
const createDownloadManager = () => {
  // 本会话已发起的下载：挡住重复入队，完成或失败后释放
  const activeDownloads = new Set<string>();
  let isInitialized = false;

  return {
    addDownload: (filename: string) => {
      activeDownloads.add(filename);
    },

    hasDownload: (filename: string) => activeDownloads.has(filename),

    initEventListeners: (message: any, t: any) => {
      if (isInitialized) return;

      ipcRenderer?.on('music-download-complete', (_event: any, data: any) => {
        if (!data.filename || !activeDownloads.has(data.filename)) return;
        activeDownloads.delete(data.filename);
      });

      ipcRenderer?.on('music-download-error', (_event: any, data: any) => {
        if (!data.filename || !activeDownloads.has(data.filename)) return;
        activeDownloads.delete(data.filename);
        message.error(
          t('songItem.message.downloadFailed', {
            filename: data.filename,
            error: data.error || '未知错误'
          })
        );
      });

      isInitialized = true;
    }
  };
};

// 创建单例下载管理器
const downloadManager = createDownloadManager();

export const useDownload = () => {
  const { t } = useI18n();
  const message = useMessage();
  const isDownloading = ref(false);

  // 初始化事件监听器
  downloadManager.initEventListeners(message, t);

  /**
   * 下载单首音乐
   * @param song 歌曲信息
   * @returns Promise<void>
   */
  const downloadMusic = async (song: SongResult) => {
    if (isDownloading.value) {
      message.warning(t('songItem.message.downloading'));
      return;
    }

    try {
      isDownloading.value = true;

      const musicUrl = (await getSongUrl(song.id as number, cloneDeep(song), true)) as any;
      if (!musicUrl) {
        throw new Error(t('songItem.message.getUrlFailed'));
      }

      // 构建文件名
      const artistNames = (song.ar || song.song?.artists)?.map((a) => a.name).join(',');
      const filename = `${song.name} - ${artistNames}`;

      // 检查是否已在下载
      if (downloadManager.hasDownload(filename)) {
        isDownloading.value = false;
        return;
      }

      // 添加到活动下载集合
      downloadManager.addDownload(filename);

      const songData = cloneDeep(song);
      songData.ar = songData.ar || songData.song?.artists;

      // 发送下载请求
      ipcRenderer?.send('download-music', {
        url: typeof musicUrl === 'string' ? musicUrl : musicUrl.url,
        filename,
        songInfo: {
          ...songData,
          downloadTime: Date.now()
        },
        type: musicUrl.type
      });

      message.success(t('songItem.message.downloadQueued'));

      // 简化的监听逻辑，基本通知由全局监听器处理
      setTimeout(() => {
        isDownloading.value = false;
      }, 2000);
    } catch (error: any) {
      console.error('Download error:', error);
      isDownloading.value = false;
      message.error(error.message || t('songItem.message.downloadFailed'));
    }
  };

  /**
   * 批量下载音乐。
   *
   * 先核对下载记录跳过已下载，再并行取直链入队，最后按实际结果提示。
   */
  const batchDownloadMusic = async (songs: SongResult[]) => {
    if (isDownloading.value) {
      message.warning(t('favorite.downloading'));
      return;
    }

    if (songs.length === 0) {
      message.warning(t('favorite.selectSongsFirst'));
      return;
    }

    try {
      isDownloading.value = true;

      // 先查已下载（文件仍存在才算）：重试下载时不重复入队，也不再收到「该歌曲已下载」的拒绝
      let downloadedIds = new Set<number>();
      try {
        const ids = await ipcRenderer?.invoke('get-downloaded-ids');
        if (Array.isArray(ids)) {
          downloadedIds = new Set(ids.map((id) => Number(id)));
        }
      } catch (error) {
        console.warn('查询已下载歌曲失败，按未下载处理:', error);
      }

      const pendingSongs = songs.filter((song) => !downloadedIds.has(Number(song.id)));
      if (pendingSongs.length === 0) {
        message.info(t('favorite.allDownloaded'));
        return;
      }

      // 并行获取下载链接；`getSongUrl` 在下载模式下可能返回字符串，也可能返回 { url, type }
      const resolved = await Promise.all(
        pendingSongs.map(async (song) => {
          try {
            const data = (await getSongUrl(song.id, song, true)) as any;
            const url = typeof data === 'string' ? data : data?.url;
            const type = typeof data === 'string' ? undefined : data?.type;
            return { song, url: url || null, type };
          } catch (error) {
            console.error(`获取歌曲 ${song.name} 下载链接失败:`, error);
            return { song, url: null as string | null, type: undefined };
          }
        })
      );

      const failedNames: string[] = [];
      let queuedCount = 0;

      resolved.forEach(({ song, url, type }) => {
        if (!url) {
          failedNames.push(song.name);
          return;
        }
        // 本地地址说明文件本来就在盘上，不需要再走下载队列
        if (/^(local|file):\/\//i.test(url)) {
          return;
        }

        const songData = cloneDeep(song);
        const filename = `${song.name} - ${(song.ar || song.song?.artists)?.map((a) => a.name).join(',')}`;

        // 已在本次队列中（比如连点两次）就不重复入队
        if (downloadManager.hasDownload(filename)) {
          return;
        }

        downloadManager.addDownload(filename);
        ipcRenderer?.send('download-music', {
          url,
          filename,
          songInfo: {
            ...songData,
            ar: songData.ar || songData.song?.artists,
            downloadTime: Date.now()
          },
          type
        });
        queuedCount++;
      });

      if (queuedCount > 0) {
        message.success(t('favorite.downloadQueued', { count: queuedCount }));
      }
      if (failedNames.length > 0) {
        // 列出前几首失败歌名，帮用户定位是哪些歌取不到下载地址
        const shown = failedNames.slice(0, 3).join('、');
        const names = failedNames.length > 3 ? `${shown}…` : shown;
        message.warning(
          t('favorite.getUrlFailed', { count: failedNames.length, names })
        );
      }
      if (queuedCount === 0 && failedNames.length === 0) {
        // 全部都在下载队列里了
        message.warning(t('favorite.downloading'));
      }
    } catch (error) {
      console.error('批量下载失败:', error);
      message.error(t('favorite.downloadFailed'));
    } finally {
      isDownloading.value = false;
    }
  };

  /**
   * 下载单首歌曲的歌词（.lrc 文件）
   * @param song 歌曲信息
   */
  const downloadLyric = async (song: SongResult) => {
    try {
      const res = await getMusicLrc(song.id as number);
      const lyricData = res?.data;

      if (!lyricData?.lrc?.lyric) {
        message.warning(t('songItem.message.noLyric'));
        return;
      }

      // 构建 LRC 内容：保留原始歌词，如有翻译则合并
      let lrcContent = lyricData.lrc.lyric;
      if (lyricData.tlyric?.lyric) {
        lrcContent = mergeLrcWithTranslation(lyricData.lrc.lyric, lyricData.tlyric.lyric);
      }

      // 构建文件名
      const artistNames = (song.ar || song.song?.artists)?.map((a) => a.name).join(',');
      const filename = `${song.name} - ${artistNames}`;

      const result = await ipcRenderer?.invoke('save-lyric-file', { filename, lrcContent });

      if (result?.success) {
        message.success(t('songItem.message.lyricDownloaded'));
      } else {
        message.error(t('songItem.message.lyricDownloadFailed'));
      }
    } catch (error) {
      console.error('Download lyric error:', error);
      message.error(t('songItem.message.lyricDownloadFailed'));
    }
  };

  return {
    isDownloading,
    downloadMusic,
    downloadLyric,
    batchDownloadMusic
  };
};

/**
 * 将原文歌词和翻译歌词合并为一个 LRC 字符串
 */
function mergeLrcWithTranslation(originalText: string, translationText: string): string {
  const originalMap = parseLrcText(originalText);
  const translationMap = parseLrcText(translationText);

  const mergedLines: string[] = [];

  for (const [timeTag, content] of originalMap.entries()) {
    mergedLines.push(`${timeTag}${content}`);
    const translated = translationMap.get(timeTag);
    if (translated) {
      mergedLines.push(`${timeTag}${translated}`);
    }
  }

  // 按时间排序
  mergedLines.sort((a, b) => {
    const ta = a.match(/\[\d{2}:\d{2}(\.\d{1,3})?\]/)?.[0] || '';
    const tb = b.match(/\[\d{2}:\d{2}(\.\d{1,3})?\]/)?.[0] || '';
    return ta.localeCompare(tb);
  });

  return mergedLines.join('\n');
}

/**
 * 解析 LRC 文本为 Map<timeTag, content>
 */
function parseLrcText(text: string): Map<string, string> {
  const map = new Map<string, string>();
  for (const line of text.split('\n')) {
    const tags = line.match(/\[\d{2}:\d{2}(\.\d{1,3})?\]/g);
    if (!tags) continue;
    const content = line.replace(/\[\d{2}:\d{2}(\.\d{1,3})?\]/g, '').trim();
    if (!content) continue;
    for (const tag of tags) {
      map.set(tag, content);
    }
  }
  return map;
}
