import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { $, browser } from '@wdio/globals';

import { channel, invoke, ready, reset, root, setQueue, until } from './app.ts';
import { duration, songsAt, startFixtureServer } from './fixtures.ts';

const songs = songsAt(root);
const readConfig = () => JSON.parse(readFileSync(join(process.env.AURALIS_E2E_APP_DATA!, 'config.json'), 'utf8'));

describe('桌面歌词冷启动', () => {
  it('恢复上次的开关状态，并保存播放栏的后续切换', async () => {
    await ready();
    await setQueue(songs);
    const button = $('.music-play-bar .ri-netease-cloud-music-line');
    const checkState = async (open: boolean) => {
      const expected = open ? '开启' : '关闭';
      await until(async () => (await channel<boolean>('lyric:is-open')) === open, `桌面歌词未${expected}`);
      await until(async () => (await button.getAttribute('class'))?.includes('text-green-500') === open,
        `播放栏未同步${expected}状态`);
      await until(() => readConfig().lyricWindowOpen === open, `${expected}状态未写入配置`);
    };

    await checkState(true);
    await button.click();
    await checkState(false);
    await button.click();
    await checkState(true);
  });
});

describe('真实应用与原生边界', () => {
  let server: Awaited<ReturnType<typeof startFixtureServer>>;

  before(async () => {
    await ready();
    server = await startFixtureServer();
  });
  beforeEach(reset);
  after(async () => { await server?.close(); });

  it('打包后的界面可操作，导航与设置保存生效', async () => {
    assert.equal(await $('.app-menu').isDisplayed(), true);
    await $('a[href="#/set"]').click();
    await until(() => browser.execute(() => location.hash === '#/set'), '设置页未打开');
    await invoke('settings_update', { patch: { musicQuality: 'standard' } });
    await until(() => browser.execute(() =>
      window.electron.ipcRenderer.sendSync('get-store-value', 'set').musicQuality === 'standard'
    ), '设置镜像未更新');
    await invoke('settings_update', { patch: { musicQuality: 'higher' } });
    await until(() => browser.execute(() =>
      window.electron.ipcRenderer.sendSync('get-store-value', 'set').musicQuality === 'higher'
    ), '设置镜像保留了旧值');
    await browser.refresh();
    await ready();
    assert.equal(await browser.execute(() => location.hash), '#/set');
    assert.equal(readConfig().set.musicQuality, 'higher');
  });

  it('授权目录可读取，页面不能扩大授权或删除未登记文件', async () => {
    const list = await channel<{ files: string[] }>('scan-local-music', join(root, 'music'));
    assert.equal(list.files.length, songs.length);
    assert.equal((await invoke<{ durationMs: number }>('audio_probe', { url: songs[0].playMusicUrl })).durationMs, duration * 1000);
    await assert.rejects(invoke('audio_probe', { url: `local:///${join(root, 'outside', 'denied.wav')}` }));
    await assert.rejects(invoke('settings_update', { patch: { downloadPath: join(root, 'outside') } }));
    await assert.rejects(invoke('settings_update', { patch: { localMusicDirs: [root] } }));
    assert.equal(await channel('delete-downloaded-music', join(root, 'music', 'fixture-0.wav')), false);
    assert.equal(existsSync(join(root, 'music', 'fixture-0.wav')), true);
    await assert.rejects(invoke('ncm_request', { request: { path: 'https://example.com' } }));
    await assert.rejects(channel('unknown-e2e-channel'));
  });

  it('自定义音源通过本地 HTTP 解析，失败请求不重复执行', async () => {
    const customApi = (apiUrl: string) => JSON.stringify({ name: 'E2E', apiUrl, method: 'post',
      params: { id: '{songId}', quality: '{quality}' }, responseUrlPath: 'url' });
    await invoke('settings_update', { patch: {
      enableMusicUnblock: false, enabledMusicSources: ['custom'], customApiPlugin: customApi(server.endpoint)
    } });
    assert.match((await invoke<{ url: string }>('resolve_track', { song: { id: 'custom-e2e', source: 'external' }, level: 'higher' })).url, /fixture\.wav$/);
    await invoke('settings_update', { patch: { customApiPlugin: customApi(server.endpoint.replace('/api/music', '/api/fail')) } });
    const before = server.requests;
    await assert.rejects(invoke('resolve_track', { song: { id: 'failed-e2e', source: 'external' }, level: 'higher' }));
    assert.equal(server.requests, before + 1);
    await assert.rejects(invoke('resolve_track', {
      song: { id: 'reparse-e2e', source: 'external', playMusicUrl: server.endpoint, expiredAt: Date.now() + 60000 },
      sources: ['custom']
    }));
  });
});
