import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { $, browser } from '@wdio/globals';

import { channel, currentSong, hide, invoke, play, readStatus, ready, reset, restore, root, send, setQueue, status, until } from './app.ts';
import { cachedLyrics, duration, lyricLines, songsAt, startFixtureServer } from './fixtures.ts';
import type { QueueState, Track } from './types.ts';

describe('播放、桌面歌词与后台生命周期', () => {
  const songs = songsAt(root);
  let server: Awaited<ReturnType<typeof startFixtureServer>>;

  before(async () => {
    await ready();
    const devices = await invoke<{ devices: { id: string; label: string }[] }>('audio_devices');
    assert.ok(devices.devices.length > 0, '播放 E2E 测试需要可用的 Windows 音频输出设备');
    server = await startFixtureServer();
  });
  beforeEach(async () => {
    await reset();
    await channel('cache-lyric', songs[1].id, cachedLyrics);
  });
  after(async () => {
    await restore();
    await reset();
    await server?.close();
  });

  it('播放器按钮驱动真实播放、暂停、恢复与切歌', async () => {
    await setQueue(songs, 0);
    await play(songs[0], { paused: true, rate: 1.5 });
    await currentSong(songs[0].id);
    await $('.music-buttons-play').click();
    await until(async () => (await status()).playing, '播放按钮未启动内核');
    const start = (await status()).positionSecs;
    await until(async () => (await status()).positionSecs > start + 0.5, '播放进度未推进');
    await $('.music-buttons-play').click();
    await until(async () => (await status()).paused, '暂停按钮未暂停内核');
    const paused = await status();
    await delay(300);
    assert.ok(Math.abs((await status()).positionSecs - paused.positionSecs) < 0.1);
    assert.equal(paused.rate, 1.5);
    await $('.music-buttons-play').click();
    await until(async () => (await status()).playing, '恢复按钮未恢复播放');
    await $('.music-buttons-next').click();
    await currentSong(songs[1].id);
    assert.equal((await channel<QueueState>('queue:state')).nowPlaying!.id, songs[1].id);
    await $('.music-buttons-prev').click();
    await currentSong(songs[0].id);
    await Promise.all([channel('queue:step', 1), channel('queue:step', 1)]);
    await currentSong(songs[2].id);
  });

  it('刷新打包后的界面时采用原生队列、暂停状态与倍速', async () => {
    await setQueue(songs, 0, 1);
    await play(songs[1], { paused: true, rate: 1.5 });
    await invoke('audio_seek', { secs: 7 });
    await browser.execute((song: Track) => {
      localStorage.setItem('player-core-store', JSON.stringify({ playMusic: song, playbackRate: 1 }));
      localStorage.setItem('playlist-store', JSON.stringify({ playList: [song], playListIndex: 0, playMode: 1 }));
    }, songs[0]);
    await browser.refresh();
    await ready();
    await currentSong(songs[1].id);
    const audio = await status();
    assert.equal(audio.paused, true);
    assert.equal(audio.rate, 1.5);
    assert.ok(audio.positionSecs >= 7);
    assert.equal((await channel<QueueState>('queue:state')).songs.length, songs.length);
    assert.equal((await $('.playback-rate-badge').getText()).trim(), '1.5x');
  });

  it('桌面歌词加载逐字数据与译文，定位、校正和重开保留状态', async () => {
    await setQueue(songs);
    await play(songs[0], { paused: true });
    await currentSong(songs[0].id);
    const button = '.music-play-bar .ri-netease-cloud-music-line';
    await $(button).click();
    await until(() => readStatus('lyric').song?.id === songs[0].id && readStatus('lyric').lineCount === 4, '原生歌词未加载');
    assert.equal(readStatus('lyric').translation, 'Translation 1');
    assert.equal(readStatus('lyric').wordCount, 2);
    assert.equal((await browser.getWindowHandles()).length, 1);
    assert.equal(await $(button).getAttribute('class').then(value => value!.includes('text-green-500')), true);
    await send('send-lyric', { playMusic: { id: songs[0].id }, lrcArray: lyricLines.map(line => ({ ...line, trText: '主窗口译文' })) });
    await until(() => readStatus('lyric').translation === '主窗口译文', '主窗口译文未同步');
    await send('send-lyric', { playMusic: { id: 'stale-track' }, lrcArray: [{ text: '旧歌词' }] });
    await delay(200);
    assert.equal(readStatus('lyric').translation, '主窗口译文');
    await invoke('audio_seek', { secs: 7 });
    await until(() => readStatus('lyric').index === 2, '暂停定位未更新歌词');
    await channel('lyric:correction', songs[0].id, 3);
    await until(() => readStatus('lyric').index === 3 && readStatus('lyric').correction === 3, '歌词校正未生效');
    await channel('lyric:correction', songs[0].id, 0);
    await until(() => readStatus('lyric').index === 2, '歌词校正未清除');
    await invoke('audio_stop');
    await send('debug-lyric-lock', true);
    await until(() => readStatus('lyric').settings.isLock, '歌词锁定未生效');
    await send('close-lyric');
    await until(async () => !(await channel('lyric:is-open')), '歌词未关闭');
    await until(async () => !(await $(button).getAttribute('class'))!.includes('text-green-500'), '播放栏未同步关闭状态');
    await send('open-lyric');
    await until(async () => await channel<boolean>('lyric:is-open') && readStatus('lyric').settings.isLock && readStatus('lyric').index === 2, '重开未保留锁定和位置');
    await send('debug-lyric-lock', false);
  });

  for (const mode of ['destroy', 'suspend'] as const) {
    it(`${mode} 后台续播与歌词继续运行，恢复界面接管最新状态`, async () => {
      await setQueue(songs);
      await play(songs[0], { rate: 1.5 });
      await send('open-lyric');
      await until(() => readStatus('lyric').song?.id === songs[0].id, '歌词未打开');
      await invoke('audio_seek', { secs: duration - 1.5 });
      await hide(mode);
      try {
        await until(() => {
          const lyric = readStatus('lyric');
          return lyric.song?.id === songs[1].id && lyric.playing && lyric.lineCount === 4;
        }, '后台未自然切歌或加载缓存歌词');
        assert.match(readStatus('lyric').text!, /缓存歌词（现场）\(live\)/);
        assert.match(readStatus('lyric').translation!, /Cached translation/);
        assert.equal(readStatus('lyric').wordCount, 2);
        const position = readStatus('lyric').positionSecs;
        await until(() => readStatus('lyric').positionSecs > position + 0.5, '后台歌词进度未推进');
      } finally {
        await restore();
      }
      await currentSong(songs[1].id);
      assert.equal((await status()).rate, 1.5);
      assert.equal((await status()).playing, true);
      await until(() => browser.execute((id: Track['id']) =>
        document.querySelector('#app')!.__vue_app__.config.globalProperties.$pinia._s.get('playHistory').musicHistory.some(song => song.id === id)
      , songs[1].id), '后台歌曲未合并至听歌历史');
      await invoke('audio_seek', { secs: duration - 0.4 });
      await currentSong(songs[2].id);
      await delay(400);
      assert.equal((await channel<QueueState>('queue:state')).nowPlaying!.id, songs[2].id);
      await invoke('audio_seek', { secs: duration - 0.4 });
      await until(async () => !(await status()).playing, '顺序列表末首未停止');
      await until(() => browser.execute(() => !document.querySelector('#app')!.__vue_app__.config.globalProperties.$pinia._s.get('playerCore').play), '界面未同步列表结束状态');
    });

    it(`${mode} 迷你窗口在后台恢复后仍可进入和退出`, async () => {
      const miniMode = () => browser.execute(() =>
        document.querySelector('#app')!.__vue_app__.config.globalProperties.$pinia._s.get('settings').isMiniMode
      );
      await send('mini-window');
      await until(miniMode, '迷你模式未进入');
      await hide(mode);
      try {
        if (mode === 'suspend') await delay(1000);
      } finally {
        await restore();
      }
      if (mode === 'destroy') {
        await until(async () => !(await miniMode()), '重建窗口未清除迷你状态');
        await send('mini-window');
        await until(miniMode, '重建窗口无法再次进入迷你模式');
      }
      await send('restore-window');
      await until(async () => !(await miniMode()), '迷你模式未退出');
      await until(() => browser.execute(() => location.hash !== '#/mini'), '退出后未恢复页面');
    });

    it(`${mode} 后台定时暂停在主窗口恢复后保持完成状态`, async () => {
      await setQueue(songs);
      await play(songs[0]);
      await send('open-lyric');
      await until(() => readStatus('lyric').playing, '歌词播放状态未更新');
      await channel('sleep-timer:sync', { type: 'time', value: 1, endTime: Date.now() + 1500 });
      await hide(mode);
      try {
        await until(() => readStatus('audio').paused && !readStatus('lyric').playing, '后台定时暂停未执行');
      } finally {
        await restore();
      }
      assert.equal((await status()).paused, true);
      assert.equal((await channel<{ sleepTimer: { type: string } }>('renderer:state')).sleepTimer.type, 'none');
    });

    it(`${mode} 后台通过 LX 音源解析下一首并实际播放`, async () => {
      await invoke('settings_update', { patch: {
        enableMusicUnblock: true, enabledMusicSources: ['lxMusic'], activeLxMusicApiId: 'e2e',
        lxMusicScripts: [{ id: 'e2e', script: server.lxScript }]
      } });
      const next = { id: `background-lx-${mode}`, name: '后台 LX', source: 'external', ar: [{ name: 'E2E' }], dt: duration * 1000 };
      await setQueue([songs[0], next]);
      await play(songs[0]);
      const before = server.requests;
      await invoke('audio_seek', { secs: duration - 1.5 });
      await hide(mode);
      try {
        await until(() => server.requests > before && readStatus('audio').playing && readStatus('audio').url?.endsWith('/fixture.wav') === true, '后台 LX 未解析或播放');
      } finally {
        await restore();
      }
      await currentSong(next.id);
    });
  }
});
