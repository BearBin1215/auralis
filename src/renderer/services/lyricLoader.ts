/**
 * 歌词文本的获取与解析（AURALIS-PATCH，主窗口与桌面歌词窗共用）。
 *
 * 背景：歌词文本一直由主界面渲染层取好、解析好再推给桌面歌词窗。后台 `destroy` /
 * `suspend` 策略下主界面已被销毁或冻结，歌词窗没有推送来源（托盘新开是空的、后台
 * 切歌停在上首）。歌词窗要自己取，但解析规则（逐字歌词、翻译行按时间戳对齐）不能
 * 和主窗口两套，所以把这块从 `hooks/usePlayerHooks.ts` 抽到这里共用。
 */
import type { ILyricText } from '@/types/music';
import { isElectron } from '@/utils';
import request from '@/utils/request';
import { parseLyrics } from '@/utils/yrcParser';

export interface LoadedLyric {
  lrcTimeArray: number[];
  lrcArray: ILyricText[];
  hasWordByWord: boolean;
}

/** 把一段 LRC / YRC 文本解析成行数组与时间数组（秒）。 */
export const parseLyricSection = (
  lyricsString?: string
): { lyrics: ILyricText[]; times: number[] } => {
  if (!lyricsString || typeof lyricsString !== 'string') {
    return { lyrics: [], times: [] };
  }

  try {
    const parseResult = parseLyrics(lyricsString);

    if (!parseResult.success) {
      console.error('歌词解析失败:', parseResult.error.message);
      return { lyrics: [], times: [] };
    }

    const lyrics: ILyricText[] = [];
    const times: number[] = [];
    for (const line of parseResult.data.lyrics) {
      const hasWords = line.words && line.words.length > 0;
      lyrics.push({
        text: line.fullText,
        trText: '',
        words: hasWords ? line.words.map((word) => ({ ...word })) : undefined,
        hasWordByWord: hasWords,
        startTime: line.startTime,
        duration: line.duration
      });
      // 时间数组统一用秒，与播放进度（audio_status.positionSecs）对齐。
      times.push(line.startTime / 1000);
    }
    return { lyrics, times };
  } catch (error) {
    console.error('解析歌词时发生错误:', error);
    return { lyrics: [], times: [] };
  }
};

/** 解析接口返回的歌词对象：主歌词 + 逐行对齐的翻译。 */
export const parseLyricDocument = (data: any): LoadedLyric => {
  const { lyrics, times } = parseLyricSection(data?.yrc?.lyric || data?.lrc?.lyric);

  let hasWordByWord = false;
  for (const lyric of lyrics) {
    if (lyric.hasWordByWord) {
      hasWordByWord = true;
      break;
    }
  }

  if (data?.tlyric?.lyric) {
    const { lyrics: tLyrics } = parseLyricSection(data.tlyric.lyric);

    if (tLyrics.length === lyrics.length) {
      // 数量相同，直接按索引一一对应。
      lyrics.forEach((item, index) => {
        item.trText = item.text && tLyrics[index] ? tLyrics[index].text : '';
      });
    } else {
      // 数量不同，按时间戳找最近的翻译（最大允许差 2 秒），沿用上游规则。
      const tLyricMap = new Map<number, string>();
      tLyrics.forEach((lyric) => {
        if (lyric.text && lyric.startTime !== undefined) {
          tLyricMap.set(lyric.startTime / 1000, lyric.text);
        }
      });

      lyrics.forEach((item, index) => {
        if (!item.text) {
          item.trText = '';
          return;
        }

        const currentTime = times[index];
        let closestTime = -1;
        let minDiff = 2.0;

        for (const [tTime] of tLyricMap.entries()) {
          const diff = Math.abs(tTime - currentTime);
          if (diff < minDiff) {
            minDiff = diff;
            closestTime = tTime;
          }
        }

        item.trText = closestTime !== -1 ? tLyricMap.get(closestTime) || '' : '';
      });
    }
  } else {
    lyrics.forEach((item) => {
      item.trText = '';
    });
  }

  return { lrcTimeArray: times, lrcArray: lyrics, hasWordByWord };
};

/**
 * 取歌词原始对象：先读磁盘缓存，再请求本地 API，成功后回写磁盘缓存。
 *
 * 与主窗口 `getMusicLrc` 的 IndexedDB 缓存互不影响；命中磁盘缓存就不会重复请求。
 */
export const fetchLyricDocument = async (id: number): Promise<any> => {
  if (!Number.isFinite(id) || id <= 0) return {};
  let lyricData: any = null;

  if (isElectron) {
    try {
      lyricData = await window.electron.ipcRenderer.invoke('get-cached-lyric', id);
    } catch (error) {
      console.warn('读取磁盘歌词缓存失败:', error);
    }
  }

  if (lyricData) return lyricData;

  const response = await request.get('/lyric/new', { params: { id } });
  lyricData = response?.data;
  if (isElectron && lyricData) {
    void window.electron.ipcRenderer
      .invoke('cache-lyric', id, lyricData)
      .catch((error) => console.warn('写入磁盘歌词缓存失败:', error));
  }
  return lyricData;
};

/**
 * 取并解析一首歌的歌词。
 *
 * 取歌词失败（网络/接口错误）会向上抛，让调用方决定是否重试；只有「接口正常返回但
 * 确实没有歌词」才返回空歌词。
 */
export const loadLyricText = async (id: number): Promise<LoadedLyric> => {
  const lyricData = await fetchLyricDocument(id);
  return parseLyricDocument(lyricData ?? {});
};
