import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { $, browser } from '@wdio/globals';
import type { AudioStatus, LyricStatus, PlayOptions, QueueState, Track } from './types.ts';

export const root = process.env.AURALIS_E2E_ROOT!;
export const invoke = async <T = unknown>(command: string, args: Record<string, unknown> = {}): Promise<T> =>
  await browser.execute(
    (command: string, args: Record<string, unknown>) => window.__TAURI__!.core!.invoke!(command, args), command, args
  ) as T;
export const channel = <T = unknown>(name: string, ...args: unknown[]) => invoke<T>('ipc_invoke', { channel: name, args });
export const send = (name: string, ...args: unknown[]) => invoke('ipc_send', { channel: name, args });
export const status = () => invoke<AudioStatus>('audio_status');
interface StatusFiles { audio: AudioStatus; lyric: LyricStatus }
export const readStatus = <K extends keyof StatusFiles>(name: K): StatusFiles[K] =>
  JSON.parse(readFileSync(join(root, `${name}-status.json`), 'utf8'));
export const until = (condition: () => boolean | Promise<boolean>, label: string, timeout = 15000) =>
  browser.waitUntil(condition, { timeout, timeoutMsg: label });

export async function ready() {
  await until(async () => (await browser.getWindowHandles()).length === 1, '主窗口未创建');
  await browser.switchToWindow((await browser.getWindowHandles())[0]);
  await until(() => browser.execute(() => !!document.querySelector('.app-container:not([inert])')), '渲染层未完成状态恢复');
  const agree = $('button*=我已阅读并同意');
  if (await agree.isExisting()) await agree.click();
  const dataDir = await browser.execute(() => window.__AURALIS_BOOTSTRAP__.appDataDir);
  assert.equal(dataDir.toLowerCase(), process.env.AURALIS_E2E_APP_DATA!.toLowerCase());
}

export async function reset() {
  await invoke('audio_stop');
  await channel('sleep-timer:sync', { type: 'none', value: 0 });
  await send('close-lyric');
  await until(async () => !(await channel('lyric:is-open')), '歌词窗口未关闭');
  await invoke('settings_update', { patch: {
    backgroundMode: 'destroy', autoPlay: false, enableDiskCache: true,
    enableMusicUnblock: false, enabledMusicSources: [], activeLxMusicApiId: null,
    lxMusicScripts: [], customApiPlugin: ''
  } });
  await browser.execute(() => {
    const pinia = document.querySelector('#app')!.__vue_app__.config.globalProperties.$pinia;
    pinia._s.get('playlist').setPlayList([]);
    pinia._s.get('playerCore').playMusic = {};
  });
  await until(async () => (await channel<QueueState>('queue:state')).songs.length === 0, '测试队列未清空');
}

export async function setQueue(songs: Track[], mode = 0, index = 0) {
  await browser.execute((songs: Track[], mode: number, index: number) => {
    const pinia = document.querySelector('#app')!.__vue_app__.config.globalProperties.$pinia;
    const playlist = pinia._s.get('playlist');
    playlist.playMode = mode;
    playlist.setPlayList(songs, true);
    playlist.playListIndex = index;
    pinia._s.get('playerCore').playMusic = songs[index];
  }, songs, mode, index);
  await until(async () => {
    const state = await channel<QueueState>('queue:state');
    return state.songs.length === songs.length && state.songs.every((song, index) => song.id === songs[index].id)
      && state.mode === mode && state.index === index;
  }, '渲染层队列未同步至原生内核');
}

export async function play(song: Track & { playMusicUrl: string }, options: Partial<PlayOptions> = {}) {
  await invoke('audio_play', {
    url: song.playMusicUrl, track: song,
    options: { volume: 0, rate: 1, paused: false, eqEnabled: false, eqGains: [], ...options }
  });
  // 经正常恢复流程接管测试准备的内核状态，随后操作真实播放器控件。
  await browser.refresh();
  await ready();
}

export async function currentSong(id: Track['id']) {
  await until(() => browser.execute((id: Track['id']) => {
    const player = document.querySelector('#app')!.__vue_app__.config.globalProperties.$pinia._s.get('playerCore');
    return player.playMusic.id === id;
  }, id), '界面未同步当前曲目');
}

export async function hide(mode: 'destroy' | 'suspend') {
  await invoke('settings_update', { patch: { backgroundMode: mode } });
  await send('mini-tray');
  await until(async () => (await browser.getWindowHandles()).length === (mode === 'destroy' ? 0 : 1), '后台窗口状态不符');
}

export async function restore() {
  await new Promise<void>((resolve, reject) => {
    const child = spawn(process.env.AURALIS_E2E_EXE!, [], { stdio: 'ignore', windowsHide: true });
    child.once('error', reject);
    child.once('exit', code => code === 0 ? resolve() : reject(new Error(`单实例唤起失败：${code}`)));
  });
  await ready();
}
