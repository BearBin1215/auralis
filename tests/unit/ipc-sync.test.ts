// 原生边界模拟；执行实际 shim、Pinia store 和镜像模块，控制回复顺序。
// pnpm test
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import lodash from 'lodash';
import { createPinia, defineStore } from 'pinia';
import ts from 'typescript';
import { computed, effectScope, nextTick, reactive, ref, watch } from 'vue';

const read = (path: string) => readFileSync(new URL('../../' + path, import.meta.url), 'utf8');
const compile = (source: string) => ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
}).outputText;
const quiet = { log() {}, warn() {}, error() {}, info() {}, debug() {} };
const settle = async () => { await nextTick(); await new Promise(setImmediate); };
interface BridgeIpc {
  on(channel: string, callback: () => void): () => void;
  ready(): Promise<void>;
  removeAllListeners(): void;
}
interface TimerState { type: string; value: number; revision?: number; endTime?: number }
interface TestSettings {
  language: string;
  proxyConfig: { enabled: boolean };
  localMusicDirs: string[];
}
type SettingsCall = [command: string, args: { patch: Partial<TestSettings> }];
interface QueuePayload {
  songs?: { id: number; lyric?: string }[];
  index?: number;
  sources?: string[];
  level?: string;
}

function shim() {
  let nextId = 0;
  const callbacks = new Map<number, (event: { payload: unknown }) => void>();
  const listens: {
    args: { event: string; target: { kind: string; label: string }; handler: number };
    resolve(eventId: number): void;
    reject(error: Error): void;
  }[] = [];
  const unlistens: { eventId: number }[] = [];
  const window = { __AURALIS_BOOTSTRAP__: { set: {} }, addEventListener() {} } as {
    __AURALIS_BOOTSTRAP__: { set: object };
    addEventListener(): void;
    electron: { ipcRenderer: BridgeIpc };
  };
  const deps: Record<string, unknown> = {
    '@tauri-apps/api/core': { isTauri: () => true, invoke: async () => null },
    '@tauri-apps/api/window': { getCurrentWindow: () => ({ label: 'main' }) },
    '@tauri-apps/api/event': { listen: (event: string, callback: (event: { payload: unknown }) => void, options: { target: { kind: string; label: string } }) => {
      const id = ++nextId; callbacks.set(id, callback);
      return new Promise<() => void>((resolve, reject) => listens.push({ args: { event, target: options.target, handler: id },
        resolve: (eventId) => resolve(() => { callbacks.delete(id); if (eventId !== 0) unlistens.push({ eventId }); }),
        reject: (error) => { callbacks.delete(id); reject(error); } }));
    } }
  };
  runInNewContext(compile(read('src/renderer/platform/bridge.ts')), { exports: {},
    require: (name: string) => deps[name], window, console: quiet,
    location: { href: 'http://tauri.localhost/' }, navigator: {},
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
  assert.equal(listens[0].args.target.label, 'main');
  listens[0].resolve(10);
  await ipc.ready();
  callbacks.get(listens[0].args.handler)!({ payload: 'done' });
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
  const calls: { channel: string; payload: TimerState }[] = [];
  const handlers = new Map<string, (event: object, payload: TimerState) => void>();
  const deps: Record<string, unknown> = { pinia: { defineStore }, vue: { computed, ref }, '@tauri-apps/api/core': { isTauri: () => true },
    '@/../i18n/renderer': { default: {} },
    '@/utils/playerUtils': { getLocalStorageItem: <T>(_: string, fallback: T) => fallback } };
  const exports = {} as { useSleepTimerStore(pinia: ReturnType<typeof createPinia>): {
    setSleepTimerByTime(minutes: number): void;
    hasSleepTimerActive: boolean;
    applyKernelSleepTimer(state: TimerState): void;
  } };
  runInNewContext(compile(read('src/renderer/store/modules/sleepTimer.ts')), { exports,
    require: (name: string) => deps[name], console: quiet, localStorage: {},
    window: { __TAURI_INTERNALS__: {},
      setInterval() { assert.fail('原生定时器不应启动 JS interval'); }, clearInterval() {},
      electron: { ipcRenderer: { on: (name: string, callback: (event: object, payload: TimerState) => void) => handlers.set(name, callback),
        invoke: async (channel: string, payload: TimerState) => { calls.push({ channel, payload }); return payload; } } } }
  });
  const store = exports.useSleepTimerStore(createPinia());
  store.setSleepTimerByTime(10);
  await settle();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].payload.type, 'time');
  assert.equal(store.hasSleepTimerActive, true);
  handlers.get('sleep-timer:state')!({}, { type: 'none', value: 0, revision: 2 });
  store.applyKernelSleepTimer({ type: 'time', value: 10, endTime: Date.now() + 60000, revision: 1 });
  assert.equal(store.hasSleepTimerActive, false);
  assert.equal(calls.length, 1, '接收原生状态不应回传');
});

function settingsFixture(invokeOverride?: (command: string, args: SettingsCall[1]) => unknown) {
  const calls: SettingsCall[] = [];
  const handlers = new Map<string, (event: object, settings: Partial<TestSettings>) => void>();
  const exports = {} as { useSettingsStore(pinia: ReturnType<typeof createPinia>): {
    setData: TestSettings;
    setSetData(patch: Partial<TestSettings>): void;
  } };
  const deps: Record<string, unknown> = { lodash, pinia: { defineStore }, vue: { ref, watch },
    '@tauri-apps/api/core': { invoke: async (command: string, args: SettingsCall[1]) => { calls.push(JSON.parse(JSON.stringify([command, args]))); return invokeOverride?.(command, args); } },
    '@shared/set.json': { default: { language: 'en', proxyConfig: { enabled: false } } },
    '@/router/home': { default: [] }, '@/store/modules/menu': { useMenuStore: () => ({ setMenus() {} }) }, '@/utils': { isElectron: true },
    '@/utils/theme': { getCurrentTheme: () => 'dark' },
    '../../../shared/appUpdate': { createDefaultAppUpdateState: () => ({}) } };
  runInNewContext(compile(read('src/renderer/store/modules/settings.ts')), { exports,
    require: (name: string) => deps[name], console: quiet, localStorage: {}, navigator: { userAgent: '' },
    document: { documentElement: { classList: { add() {}, remove() {} } } },
    window: { innerWidth: 1200, addEventListener() {}, electron: { ipcRenderer: {
      sendSync: () => ({ language: 'en', proxyConfig: { enabled: false } }),
      on: (name: string, handler: (event: object, settings: Partial<TestSettings>) => void) => handlers.set(name, handler), send: (...args: SettingsCall) => calls.push(JSON.parse(JSON.stringify(args)))
    } } } });
  const store = exports.useSettingsStore(createPinia());
  return { store, calls, emit: (settings: Partial<TestSettings>) => handlers.get('settings:changed')!({}, settings) };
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
  const pending: { patch: Partial<TestSettings>; resolve(settings: Partial<TestSettings>): void; reject(error: Error): void }[] = [];
  const { store, calls, emit } = settingsFixture((_command, args) => new Promise<Partial<TestSettings>>((resolve, reject) => pending.push({ ...args, resolve, reject })));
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

test('队列索引只发送轻量更新，音源设置不重复镜像，首次失败后重发列表', async (t) => {
  const calls: QueuePayload[] = [];
  let fail = true;
  let flush!: () => Promise<void>;
  const playlist = reactive({ playList: [{ id: 1, lyric: 'large' }, { id: 2 }], playListIndex: 0, playMode: 0 });
  const player = reactive({ playMusic: { id: 1 }, isFmPlaying: false });
  const settings = reactive({ setData: { enabledMusicSources: ['kuwo'] } });
  const deps: Record<string, unknown> = { lodash: { throttle: (callback: (() => Promise<void>) & { cancel?: () => void }) => { flush = callback; callback.cancel = () => {}; return callback; } },
    vue: { watch }, '@/utils': { isElectron: true },
    './SongSourceConfigManager': { SongSourceConfigManager: { getConfig: () => null } },
    '@/utils/playerUtils': { isLocalPlaybackUrl: () => false },
    '@/store/modules/playlist': { usePlaylistStore: () => playlist },
    '@/store/modules/playerCore': { usePlayerCoreStore: () => player },
    '@/store/modules/settings': { useSettingsStore: () => settings },
    '@/store/modules/user': { useUserStore: () => reactive({ user: null }) } };
  const exports = {} as { initQueueMirror(): void };
  runInNewContext(compile(read('src/renderer/services/queueMirror.ts')), { exports, console: quiet,
    require: (name: string) => deps[name], localStorage: { getItem: () => null },
    document: { addEventListener() {} }, window: { addEventListener() {}, electron: { ipcRenderer: {
      invoke: async (_: string, payload: QueuePayload) => { calls.push(JSON.parse(JSON.stringify(payload)));
        if (fail) { fail = false; throw new Error('failed'); } } } } } });
  const scope = effectScope();
  t.after(() => scope.stop());
  scope.run(() => exports.initQueueMirror());
  await settle();
  await flush();
  assert.equal(calls[0].songs!.length, 2);
  assert.equal(calls[1].songs!.length, 2);
  assert.equal(calls[1].songs![0].lyric, undefined);
  player.playMusic.id = 2;
  playlist.playListIndex = 1;
  await settle();
  assert.equal(calls.at(-1)!.index, 1);
  assert.equal(calls.at(-1)!.songs, undefined);
  settings.setData.enabledMusicSources = ['migu'];
  await settle();
  assert.equal(calls.at(-1)!.sources, undefined);
  assert.equal(calls.at(-1)!.level, undefined);
});
