/**
 * 主窗口歌词解析（AURALIS-PATCH）。原生桌面歌词由 Rust 解析；主窗口可推送已翻译的歌词。
 */
import type { ILyricText } from '@/types/music';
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
