// 原生边界模拟；执行实际 shim、Pinia store 和镜像模块，控制回复顺序。
// node --test scripts/ipc-sync-test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import lodash from 'lodash';
import { createPinia, defineStore } from 'pinia';
import ts from 'typescript';
import { computed, effectScope, nextTick, reactive, ref, watch } from 'vue';

const read = (path) => readFileSync(new URL('../' + path, import.meta.url), 'utf8');
const compile = (source) => ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
}).outputText;
const quiet = { log() {}, warn() {}, error() {}, info() {}, debug() {} };
const settle = async () => { await nextTick(); await new Promise(setImmediate); };

function shim() {
  let nextId = 0;
  const callbacks = new Map();
  const listens = [];
  const unlistens = [];
  const window = { __AURALIS_BOOTSTRAP__: { set: {} }, addEventListener() {} };
  const deps = {
    '@tauri-apps/api/core': { isTauri: () => true, invoke: async () => null },
    '@tauri-apps/api/window': { getCurrentWindow: () => ({ label: 'lyric' }) },
    '@tauri-apps/api/event': { listen: (event, callback, options) => {
      const id = ++nextId; callbacks.set(id, callback);
      return new Promise((resolve, reject) => listens.push({ args: { event, target: options.target, handler: id },
        resolve: (eventId) => resolve(() => { callbacks.delete(id); if (eventId !== 0) unlistens.push({ eventId }); }),
        reject: (error) => { callbacks.delete(id); reject(error); } }));
    } }
  };
  runInNewContext(compile(read('src/renderer/platform/bridge.ts')), { exports: {},
    require: (name) => deps[name], window, console: quiet,
    location: { href: 'http://tauri.localhost/#/lyric' }, navigator: {},
    document: { readyState: 'loading', addEventListener() {} }, setTimeout() {}, URL });
  // 配置和登录状态是常驻订阅，不参与每个业务通道的资源计数。
  for (const entry of listens.splice(0)) { entry.resolve(0); callbacks.delete(entry.args.handler); }
  return { ipc: window.electron.ipcRenderer, callbacks, listens, unlistens };
}

test('同一通道同时订阅只注册一次，两个回调各收到一次，目标限定为当前窗口', async () => {
  const { ipc, callbacks, listens } = shim();
  let count = 0;
  ipc.on('download', () => count++);
  ipc.on('download', () => count++);
  assert.equal(listens.length, 1);
  assert.equal(listens[0].args.target.kind, 'WebviewWindow');
  assert.equal(listens[0].args.target.label, 'lyric');
  listens[0].resolve(10);
  await ipc.ready();
  callbacks.get(listens[0].args.handler)({ payload: 'done' });
  assert.equal(count, 2);
});

test('注册完成前取消并重新订阅，不遗留原生监听或 JS 回调', async () => {
  const { ipc, callbacks, listens, unlistens } = shim();
  const off = ipc.on('test', () => assert.fail('旧回调不应执行'));
  off();
  ipc.on('test', () => {});
  listens[0].resolve(1);
  listens[1].resolve(2);
  await ipc.ready();
  await settle();
  assert.equal(unlistens.length, 1);
  assert.equal(unlistens[0].eventId, 1);
  assert.equal(callbacks.size, 1);
  ipc.removeAllListeners();
  assert.equal(callbacks.size, 0);
  assert.equal(unlistens.length, 2);
});

test('注册失败清理资源，之后允许重新订阅', async () => {
  const { ipc, callbacks, listens } = shim();
  ipc.on('test', () => {});
  listens[0].reject(new Error('failed'));
  await settle();
  assert.equal(callbacks.size, 0);
  ipc.on('test', () => {});
  assert.equal(listens.length, 2);
  listens[1].resolve(2);
  await ipc.ready();
});

test('Tauri 定时器只发送最终设置，不创建前端计时器；后台完成后按快照清除', async () => {
  const calls = [];
  const handlers = new Map();
  const deps = { pinia: { defineStore }, vue: { computed, ref }, '@tauri-apps/api/core': { isTauri: () => true },
    '@/../i18n/renderer': { default: {} },
    '@/utils/playerUtils': { getLocalStorageItem: (_, fallback) => fallback } };
  const exports = {};
  runInNewContext(compile(read('src/renderer/store/modules/sleepTimer.ts')), { exports,
    require: (name) => deps[name], console: quiet, localStorage: {},
    window: { __TAURI_INTERNALS__: {},
      setInterval() { assert.fail('原生定时器不应启动 JS interval'); }, clearInterval() {},
      electron: { ipcRenderer: { on: (name, callback) => handlers.set(name, callback),
        invoke: async (channel, payload) => { calls.push({ channel, payload }); return payload; } } } }
  });
  const store = exports.useSleepTimerStore(createPinia());
  store.setSleepTimerByTime(10);
  await settle();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].payload.type, 'time');
  assert.equal(store.hasSleepTimerActive, true);
  handlers.get('sleep-timer:state')({}, { type: 'none', value: 0, revision: 2 });
  store.applyKernelSleepTimer({ type: 'time', value: 10, endTime: Date.now() + 60000, revision: 1 });
  assert.equal(store.hasSleepTimerActive, false);
  assert.equal(calls.length, 1, '接收原生状态不应回传');
});

function settingsFixture(invokeOverride) {
  const calls = [];
  const handlers = new Map();
  const exports = {};
  const deps = { lodash, pinia: { defineStore }, vue: { ref, watch },
    '@tauri-apps/api/core': { invoke: async (command, args) => { calls.push(JSON.parse(JSON.stringify([command, args]))); return invokeOverride?.(command, args); } },
    '@shared/set.json': { default: { language: 'en', proxyConfig: { enabled: false } } },
    '@/router/home': { default: [] }, '@/store/modules/menu': { useMenuStore: () => ({ setMenus() {} }) }, '@/utils': { isElectron: true },
    '@/utils/theme': { getCurrentTheme: () => 'dark' },
    '../../../shared/appUpdate': { createDefaultAppUpdateState: () => ({}) } };
  runInNewContext(compile(read('src/renderer/store/modules/settings.ts')), { exports,
    require: (name) => deps[name], console: quiet, localStorage: {}, navigator: { userAgent: '' },
    document: { documentElement: { classList: { add() {}, remove() {} } } },
    window: { innerWidth: 1200, addEventListener() {}, electron: { ipcRenderer: {
      sendSync: () => ({ language: 'en', proxyConfig: { enabled: false } }),
      on: (name, handler) => handlers.set(name, handler), send: (...args) => calls.push(JSON.parse(JSON.stringify(args)))
    } } } });
  const store = exports.useSettingsStore(createPinia());
  return { store, calls, emit: (settings) => handlers.get('settings:changed')({}, settings) };
}

test('设置初始化不回写整份配置，原地修改嵌套字段也能提交差量', async () => {
  const { store, calls } = settingsFixture();
  assert.equal(calls.length, 0);
  store.setData.proxyConfig.enabled = true;
  store.setSetData(store.setData);
  await settle();
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], ['settings_update', { patch: { proxyConfig: { enabled: true } } }]);
  store.setSetData(store.setData);
  await settle();
  assert.equal(calls.length, 1);
});

test('设置保存的旧回复和事件不能覆盖更新的待提交值，失败后允许重试', async () => {
  const pending = [];
  const { store, calls, emit } = settingsFixture((_command, args) => new Promise((resolve, reject) => pending.push({ ...args, resolve, reject })));
  store.setSetData({ language: 'zh-CN' });
  store.setSetData({ language: 'ja' });
  await settle();
  emit({ language: 'zh-CN', localMusicDirs: ['D:/Music'] });
  assert.equal(store.setData.language, 'ja');
  assert.deepEqual(Array.from(store.setData.localMusicDirs), ['D:/Music']);
  pending[0].resolve({ language: 'zh-CN' });
  await settle();
  assert.equal(store.setData.language, 'ja');
  pending[1].reject(new Error('disk full'));
  await settle();
  store.setSetData({ language: 'ja' });
  await settle();
  assert.equal(calls.length, 3);
  pending[2].resolve({ language: 'ja' });
  await settle();
  assert.equal(store.setData.language, 'ja');
});

test('曲库目录由原生维护，设置页整份保存不能提交目录授权', async () => {
  const {store,calls} = settingsFixture();
  await store.setSetData({ language:'ja', localMusicDirs:['C:/'] });
  assert.equal(calls.length,1);
  assert.deepEqual(calls[0][1].patch,{language:'ja'});
});

test('歌词窗旧翻译完成后不能覆盖主窗口已推送的新歌曲', async () => {
  const source = read('src/renderer/views/lyric/index.vue');
  const begin = source.indexOf('const selfLoadLyric = async');
  const end = source.indexOf('/** 问 Rust', begin);
  let finishTranslation;
  const sandbox = {
    exports: {}, require: (name) => name.endsWith('lyricLoader')
      ? { loadLyricText: async () => ({ lrcArray: [{ text: 'old' }], lrcTimeArray: [0] }) }
      : { translateLyrics: () => new Promise((resolve) => { finishTranslation = resolve; }) },
    console: quiet, SELF_RETRY_DELAY: 5000, canPollKernel: false,
    songKey: (song) => String(song?.id ?? ''), hostLyricSongId: '', selfLoadingSongId: '',
    selfLoadedSongId: '', selfRetryAt: 0, selfLoadGeneration: 0, kernelSong: { id: 1 },
    staticData: { value: { allTime: 100 } }
  };
  runInNewContext(compile(source.slice(begin, end) + '; exports.load = selfLoadLyric;'), sandbox);
  const pending = sandbox.exports.load({ id: 1 });
  await settle();
  sandbox.kernelSong = { id: 2 };
  sandbox.hostLyricSongId = '2';
  sandbox.selfLoadGeneration++;
  sandbox.staticData.value = { lrcArray: [{ text: 'new' }] };
  finishTranslation([{ text: 'old translated' }]);
  await pending;
  assert.equal(sandbox.staticData.value.lrcArray[0].text, 'new');
});

async function lyricKernelSync() {
  const source = read('src/renderer/views/lyric/index.vue');
  const begin = source.indexOf('const syncIndexFromKernelTime =');
  const end = source.indexOf('// 只放在开发构建里', begin);
  let listener;
  let status = { url: 'local:///song.wav', positionSecs: 25, durationSecs: 100, playing: true, paused: false, rate: 1 };
  const dynamicData = ref({ nowTime: 0, isPlay: false });
  const currentIndex = ref(0);
  const exports = {};
  runInNewContext(compile(source.slice(begin, end) + `
    exports.start = startKernelSync;
    exports.poll = pollKernelStatus;
    exports.time = () => lastKernelTime;
    exports.rate = () => kernelRate;
  `), { exports, dynamicData, currentIndex, canPollKernel: true,
    staticData: ref({ lrcTimeArray: [0, 10, 20, 30], allTime: 100 }),
    invoke: async () => status,
    listen: async (_, callback) => { listener = callback; return () => {}; } });
  await exports.start();
  return {
    emit: (payload) => listener({ payload }),
    poll: async (snapshot) => { status = snapshot; await exports.poll(); },
    state: () => ({ nowTime: dynamicData.value.nowTime, isPlay: dynamicData.value.isPlay,
      index: currentIndex.value, lastKernelTime: exports.time(), rate: exports.rate() })
  };
}

test('歌词窗收到停止事件或空音源快照时冻结当前行，播完后调音量也不回到首行', async () => {
  const lyric = await lyricKernelSync();
  const stopped = { positionSecs: 0, durationSecs: 0, playing: false, paused: false, rate: 1 };
  const frozen = { ...lyric.state(), isPlay: false };
  lyric.emit({ type: 'state', ...stopped });
  assert.deepEqual(lyric.state(), frozen);
  await lyric.poll({ ...stopped, url: null });
  assert.deepEqual(lyric.state(), frozen);

  lyric.emit({ type: 'progress', positionSecs: 40, durationSecs: 100, playing: true, rate: 1 });
  lyric.emit({ type: 'end' });
  const ended = lyric.state();
  lyric.emit({ type: 'state', ...stopped, durationSecs: 100 });
  assert.deepEqual(lyric.state(), ended);
  assert.equal(lyric.state().index, 3);
});

test('歌词窗仍同步暂停中的定位和新歌从零播放', async () => {
  const lyric = await lyricKernelSync();
  lyric.emit({ type: 'state', positionSecs: 0, durationSecs: 100, playing: false, paused: true, rate: 1 });
  assert.deepEqual(lyric.state(), { nowTime: 0, isPlay: false, index: 0, lastKernelTime: 0, rate: 1 });
  await lyric.poll({ url: 'local:///song.wav', positionSecs: 35, durationSecs: 100, playing: false, paused: true, rate: 1 });
  assert.equal(lyric.state().index, 3);
  lyric.emit({ type: 'state', positionSecs: 0, durationSecs: 80, playing: true, paused: false, rate: 1.5 });
  assert.deepEqual(lyric.state(), { nowTime: 0, isPlay: true, index: 0, lastKernelTime: 0, rate: 1.5 });
});

test('歌词窗保留输出恢复中的有效位置，错误事件只停止动画', async () => {
  const lyric = await lyricKernelSync();
  lyric.emit({ type: 'state', positionSecs: 35, durationSecs: 100, playing: false, paused: false, recoveringOutput: true, rate: 1.5 });
  const recovering = { nowTime: 35, isPlay: false, index: 3, lastKernelTime: 35, rate: 1.5 };
  assert.deepEqual(lyric.state(), recovering);
  lyric.emit({ type: 'error' });
  assert.deepEqual(lyric.state(), recovering);
});

test('队列索引只发送轻量更新，音源设置不重复镜像，首次失败后重发列表', async (t) => {
  const calls = [];
  let fail = true;
  let flush;
  const playlist = reactive({ playList: [{ id: 1, lyric: 'large' }, { id: 2 }], playListIndex: 0, playMode: 0 });
  const player = reactive({ playMusic: { id: 1 }, isFmPlaying: false });
  const settings = reactive({ setData: { enabledMusicSources: ['kuwo'] } });
  const deps = { lodash: { throttle: (callback) => { flush = callback; callback.cancel = () => {}; return callback; } },
    vue: { watch }, '@/utils': { isElectron: true },
    './SongSourceConfigManager': { SongSourceConfigManager: { getConfig: () => null } },
    '@/utils/playerUtils': { isLocalPlaybackUrl: () => false },
    '@/store/modules/playlist': { usePlaylistStore: () => playlist },
    '@/store/modules/playerCore': { usePlayerCoreStore: () => player },
    '@/store/modules/settings': { useSettingsStore: () => settings },
    '@/store/modules/user': { useUserStore: () => reactive({ user: null }) } };
  const exports = {};
  runInNewContext(compile(read('src/renderer/services/queueMirror.ts')), { exports, console: quiet,
    require: (name) => deps[name], console: quiet, localStorage: { getItem: () => null },
    document: { addEventListener() {} }, window: { addEventListener() {}, electron: { ipcRenderer: {
      invoke: async (_, payload) => { calls.push(JSON.parse(JSON.stringify(payload)));
        if (fail) { fail = false; throw new Error('failed'); } } } } } });
  const scope = effectScope();
  t.after(() => scope.stop());
  scope.run(() => exports.initQueueMirror());
  await settle();
  await flush();
  assert.equal(calls[0].songs.length, 2);
  assert.equal(calls[1].songs.length, 2);
  assert.equal(calls[1].songs[0].lyric, undefined);
  player.playMusic.id = 2;
  playlist.playListIndex = 1;
  await settle();
  assert.equal(calls.at(-1).index, 1);
  assert.equal(calls.at(-1).songs, undefined);
  settings.setData.enabledMusicSources = ['migu'];
  await settle();
  assert.equal(calls.at(-1).sources, undefined);
  assert.equal(calls.at(-1).level, undefined);
});
