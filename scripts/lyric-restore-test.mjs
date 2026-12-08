// 歌词恢复回归：运行真实 MusicHook，模拟原生 IPC 与异步翻译。
// 用法：node --test scripts/lyric-restore-test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

import lodash from 'lodash';
import ts from 'typescript';
import { computed, effectScope, nextTick, reactive, ref, watch } from 'vue';

const hookPath = new URL('../src/renderer/hooks/MusicHook.ts', import.meta.url);
const parserPath = new URL('../src/renderer/utils/yrcParser.ts', import.meta.url);
const compile = (path) =>
  ts.transpileModule(readFileSync(path, 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
  }).outputText;
const hookCode = compile(hookPath);
const parser = {};
runInNewContext(compile(parserPath), { exports: parser, console });

const lyrics = (text) => ({
  lrcArray: [{ text, trText: '' }, { text: text + ' next', trText: '' }],
  lrcTimeArray: [0, 10]
});
const song = (id, lyric) => ({ id, name: 'song ' + id, lyric });
const flush = async () => {
  await nextTick();
  await new Promise(setImmediate);
};

async function setup({ savedSong = song(1), kernelSong = savedSong, translate } = {}) {
  const sent = [];
  const errors = [];
  const timers = new Map();
  const storage = new Map();
  const windowListeners = new Map();
  let timerId = 0;
  let ready;
  let currentTrack = null;
  const store = reactive({ playMusic: savedSong, play: true });
  const deps = {
    lodash,
    vue: { computed, nextTick, ref, watch, onUnmounted() {} },
    'naive-ui': { createDiscreteApi: () => ({ message: {} }) },
    '@/hooks/IndexDBHook': { default: async () => ({}) },
    '@/services/audioService': {
      audioService: { getCurrentSound: () => null, getCurrentTrack: () => currentTrack, on() {} }
    },
    '@/utils': { isElectron: true, isLyricWindow: { value: false } },
    '@/utils/linearColor': { getTextColors: () => ({}) },
    '@/utils/yrcParser': parser,
    '@/services/lyricTranslation': {
      translateLyrics: translate || (async (lines) => lines.map((line) => ({ ...line })))
    }
  };
  const sandbox = {
    exports: {},
    require: (specifier) => {
      assert.ok(Object.hasOwn(deps, specifier), '未模拟的依赖: ' + specifier);
      return deps[specifier];
    },
    console: { log() {}, warn() {}, error: (...args) => errors.push(args) },
    performance,
    document: {},
    localStorage: {
      getItem: (key) => storage.get(key) ?? null,
      setItem: (key, value) => storage.set(key, value)
    },
    setTimeout: (callback) => { timers.set(++timerId, callback); return timerId; },
    setInterval: () => ++timerId,
    clearInterval() {},
    window: {
      __AURALIS_BOOTSTRAP__: { audio: { url: 'test://audio' }, nowPlaying: kernelSong },
      addEventListener: (event, callback) => windowListeners.set(event, callback),
      setInterval: () => ++timerId,
      clearInterval() {},
      api: {
        openLyric() {},
        onLyricWindowClosed() {},
        onLyricWindowReady: (callback) => { ready = callback; },
        sendLyric: (data) => sent.push(JSON.parse(data))
      },
      electron: { ipcRenderer: { on() {}, invoke: async () => true } }
    }
  };
  const hook = await runInNewContext('(async () => {' + hookCode + '; return exports; })()', sandbox);
  const scope = effectScope();
  scope.run(() => hook.initMusicHook(store));
  return {
    hook, store, sent, errors, ready,
    setCurrentTrack: (track) => { currentTrack = track; },
    audioReady: () => windowListeners.get('audio-ready')({
      detail: { sound: { seek: () => 10, duration: () => 100 } }
    }),
    dispose: () => scope.stop(),
    runDelayed: () => {
      const pending = [...timers.values()];
      timers.clear();
      pending.forEach((callback) => callback());
    }
  };
}

test('主窗口恢复期间不发送无歌词占位，加载完成后再推送', async (t) => {
  const state = await setup();
  t.after(state.dispose);
  await flush();
  state.ready();
  state.hook.sendLyricToWin();
  state.runDelayed();
  assert.equal(state.sent.length, 0);

  state.store.playMusic.lyric = lyrics('restored');
  await flush();
  assert.ok(state.sent.length > 0);
  assert.ok(state.sent.every((data) => data.type === 'full' && data.lrcArray[0].text === 'restored'));
  assert.equal(state.errors.length, 0);
});

test('解析尚未完成时不推送占位，完成后发送匹配的歌词和时间', async (t) => {
  let finishTranslation;
  const state = await setup({
    savedSong: song(1, lyrics('pending')),
    translate: (lines) => new Promise((resolve) => { finishTranslation = () => resolve(lines); })
  });
  t.after(state.dispose);
  await flush();
  state.ready();
  state.hook.sendLyricToWin();
  assert.equal(state.sent.length, 0);
  finishTranslation();
  await flush();
  assert.equal(state.sent.at(-1).lrcArray[0].text, 'pending');
  assert.deepEqual(state.sent.at(-1).lrcTimeArray, [0, 10]);
});

test('后台已切歌时，忽略主窗口保存的旧歌，等待当前歌歌词', async (t) => {
  const state = await setup({ savedSong: song(1, lyrics('old')), kernelSong: song(2) });
  t.after(state.dispose);
  await flush();
  state.ready();
  state.runDelayed();
  assert.equal(state.sent.length, 0);

  state.store.playMusic = song(2);
  await flush();
  state.hook.sendLyricToWin();
  assert.equal(state.sent.length, 0);
  state.store.playMusic.lyric = lyrics('current');
  await flush();
  assert.ok(state.sent.length > 0);
  assert.ok(state.sent.every((data) => data.playMusic.id === 2 && data.lrcArray[0].text === 'current'));
});

test('确认无歌词后仍发送无歌词提示', async (t) => {
  const state = await setup();
  t.after(state.dispose);
  await flush();
  state.store.playMusic.lyric = { lrcArray: [], lrcTimeArray: [] };
  await flush();
  assert.equal(state.sent.at(-1)?.type, 'empty');
  assert.equal(state.sent.at(-1)?.lrcArray[0].text, '当前歌曲暂无歌词');
});

test('歌词加载期间手动打开歌词窗，也不发送加载占位', async (t) => {
  const state = await setup();
  t.after(state.dispose);
  await flush();
  state.hook.isLyricWindowOpen.value = false;
  state.hook.openLyric();
  state.ready();
  state.runDelayed();
  assert.equal(state.sent.length, 0);
  state.store.playMusic.lyric = lyrics('loaded');
  await flush();
  assert.equal(state.sent.at(-1)?.type, 'full');
});

test('连续切歌时丢弃较晚完成的旧歌解析', async (t) => {
  const translations = new Map();
  const state = await setup({
    savedSong: song(1, lyrics('old')),
    translate: (lines) => new Promise((resolve) => translations.set(lines[0].text, () => resolve(lines)))
  });
  t.after(state.dispose);
  await flush();
  state.store.playMusic = song(2, lyrics('new'));
  state.setCurrentTrack(state.store.playMusic);
  await flush();
  translations.get('new')();
  await flush();
  translations.get('old')();
  await flush();
  state.runDelayed();
  assert.ok(state.sent.length > 0);
  assert.ok(state.sent.every((data) => data.playMusic.id === 2 && data.lrcArray[0].text === 'new'));
  assert.equal(state.hook.lrcArray.value[0].text, 'new');
});

test('已有歌词恢复后仍支持歌词窗 ready 补发和同曲歌词更新', async (t) => {
  const state = await setup({ savedSong: song(1, lyrics('saved')) });
  t.after(state.dispose);
  await flush();
  state.sent.length = 0;
  state.ready();
  assert.equal(state.sent.at(-1)?.lrcArray[0].text, 'saved');
  state.store.playMusic.lyric = lyrics('updated');
  await flush();
  assert.equal(state.sent.at(-1)?.lrcArray[0].text, 'updated');
});

test('新歌歌词先准备好时，等待音频就绪后补发', async (t) => {
  const state = await setup({ savedSong: song(1, lyrics('old')) });
  t.after(state.dispose);
  await flush();
  state.sent.length = 0;
  state.setCurrentTrack(state.store.playMusic);
  state.store.playMusic = song(2, lyrics('new'));
  await flush();
  assert.equal(state.sent.length, 0);
  state.setCurrentTrack(state.store.playMusic);
  state.audioReady();
  assert.equal(state.sent.at(-1)?.playMusic.id, 2);
  assert.equal(state.sent.at(-1)?.lrcArray[0].text, 'new');
});
