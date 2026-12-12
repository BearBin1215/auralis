// 播放恢复回归：执行真实的 store / audioService，模拟原生 IPC 与时间。
// 用法：pnpm test
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

import lodash from 'lodash';
import { createPinia, defineStore } from 'pinia';
import ts from 'typescript';
import { computed, ref } from 'vue';

const servicePath = new URL('../../src/renderer/services/audioService.ts', import.meta.url);
const storePath = new URL('../../src/renderer/store/modules/playerCore.ts', import.meta.url);

const compile = (path: URL) =>
  ts.transpileModule(readFileSync(path, 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
  }).outputText;

const serviceCode = compile(servicePath);
const storeCode = compile(storePath);
interface TestLyric { lrcArray?: { text: string; trText: string }[]; lrcTimeArray: number[] }
interface TestTrack {
  id?: number;
  name?: string;
  playMusicUrl?: string;
  lyric?: TestLyric;
  backgroundColor?: string;
  primaryColor?: string;
}
interface KernelAudio {
  rate: number;
  volume: number;
  url?: string;
  positionSecs?: number;
  durationSecs?: number;
  playing?: boolean;
  paused?: boolean;
  recoveringOutput?: boolean;
}
type KernelEvent = Partial<KernelAudio> & { type: 'state' | 'end' };
interface AudioArgs {
  url?: string;
  track?: TestTrack;
  options?: { rate: number; paused: boolean };
  rate?: number;
}
interface TestSound {
  pause(): void;
  play(): void;
  stop(): void;
  unload(): void;
  volume(value: number): void;
  rate(value: number): void;
}
interface TestAudioService {
  on(event: string, listener: () => unknown): void;
  play(url: string, song: TestTrack, autoPlay?: boolean): Promise<TestSound>;
  stop(): void;
  resume(): void;
  setRendererActive(active: boolean): void;
  adoptSnapshot(snapshot: Partial<KernelAudio>, song: TestTrack): void;
  getCurrentSound(): TestSound | null;
  getCurrentTrack(): TestTrack;
  getCurrentPosition(): number;
  getPlaybackRate(): number;
  getVolumeValue(): number;
  isKernelPlaying(): boolean;
  isActuallyPlaying(): boolean;
}
interface TestPlayerStore {
  playbackRate: number;
  playMusic: TestTrack;
  initializePlayState(): Promise<void>;
  setPlaybackRate(rate: number): void;
}
interface SetupOptions {
  kernelRate?: number;
  savedRate?: number;
  paused?: boolean;
  loadLyrics?: () => Promise<TestLyric>;
  invokeHook?: (command: string, args: AudioArgs) => unknown;
  savedQueue?: { songs: TestTrack[]; index: number; mode: number; isFm: boolean; initialized: boolean };
  autoPlay?: boolean;
}

function setup({ kernelRate, savedRate = 1, paused = false, loadLyrics, invokeHook, savedQueue, autoPlay = true }: SetupOptions = {}) {
  let now = 1000;
  let nextTimer = 0;
  const timers = new Map<number, { callback: () => void | Promise<void>; at: number }>();
  const calls: { command: string; args: AudioArgs }[] = [];
  const storage = new Map<string, string>();
  const playlist = { playList: [] as TestTrack[], playListIndex: 0, playMode: 0 };
  let kernelListener!: (event: { payload: KernelEvent }) => void;
  let resumeFailure = false;
  const song = {
    id: 1, name: 'test', playMusicUrl: 'local:///test.wav',
    lyric: loadLyrics ? undefined : { lrcTimeArray: [0] }, backgroundColor: '#000', primaryColor: '#fff'
  };
  const audio: KernelAudio = kernelRate === undefined
    ? { rate: 1, volume: 0.5 }
    : {
        rate: kernelRate, volume: 0.5, url: song.playMusicUrl,
        positionSecs: 20, durationSecs: 120, playing: !paused, paused
      };
  const deps: Record<string, unknown> = {
    lodash,
    pinia: { defineStore },
    vue: { computed, ref },
    'naive-ui': { createDiscreteApi: () => ({ message: { error() {} } }) },
    '@tauri-apps/api/core': {
      isTauri: () => true,
      invoke: async (command: string, args: AudioArgs) => {
        calls.push({ command, args });
        const intercepted = invokeHook?.(command, args);
        if (intercepted !== undefined) return intercepted;
        if (command === 'audio_play') return { durationMs: 120000 };
        if (command === 'audio_resume') {
          if (resumeFailure) throw new Error('输出尚未就绪');
          audio.playing = true;
          audio.paused = false;
          return { ...audio };
        }
        if (command === 'audio_status') return { ...audio };
      }
    },
    '@tauri-apps/api/event': { listen: async (_: string, listener: typeof kernelListener) => { kernelListener = listener; return () => {}; } },
    '@/../i18n/renderer': { default: { global: { t: (key: string) => key } } },
    '@/api/music': {},
    '@/hooks/usePlayerHooks': {
      useLyrics: () => ({ loadLrc: loadLyrics || (async () => song.lyric) }),
      useSongDetail: () => ({ getSongDetail: async (value: TestTrack) => value })
    },
    '@/services/playbackRequestManager': {
      playbackRequestManager: {
        createRequest: () => 'test', isRequestValid: () => true,
        activateRequest: () => true, completeRequest() {}, failRequest() {}
      }
    },
    '@/services/preloadService': {
      preloadService: { consume: () => ({ state: () => 'loaded', duration: () => 120 }) }
    },
    '@/services/SongSourceConfigManager': { SongSourceConfigManager: { clearTriedSources() {} } },
    '@/utils': { getImgUrl: (url: string) => url },
    '@/utils/linearColor': { getImageLinearBackground: async () => ({ backgroundColor: '#000', primaryColor: '#fff' }) },
    '@/utils/playerUtils': { isLocalPlaybackUrl: (url?: string) => url?.startsWith('local://') },
    './playHistory': { usePlayHistoryStore: () => ({ addMusic() {} }) },
    './settings': { useSettingsStore: () => ({ setData: { autoPlay } }) },
    './queueMirror': { flushQueueMirror: async () => {} },
    './playlist': { usePlaylistStore: () => playlist }
  };
  const sandbox = {
    console: { log() {}, warn() {}, error() {} },
    performance: { now: () => now },
    navigator: {},
    document: { title: '' },
    CustomEvent,
    HTMLMediaElement: class {},
    localStorage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, String(value)),
      removeItem: (key: string) => storage.delete(key)
    },
    window: {
      __AURALIS_BOOTSTRAP__: { audio, nowPlaying: kernelRate === undefined ? null : song, queue: savedQueue },
      addEventListener() {}, dispatchEvent() {},
      electron: { ipcRenderer: { send() {} } }
    },
    setTimeout: (callback: () => void | Promise<void>, delay: number) => {
      const id = ++nextTimer;
      timers.set(id, { callback, at: now + delay });
      return id;
    },
    clearTimeout: (id: number) => timers.delete(id),
    require: (specifier: string) => {
      assert.ok(Object.hasOwn(deps, specifier), `未模拟的依赖: ${specifier}`);
      return deps[specifier];
    }
  };
  const load = <T extends object>(code: string, path: URL): T => {
    const exports = {} as T;
    runInNewContext(code, { ...sandbox, exports }, { filename: path.pathname });
    return exports;
  };
  const { audioService } = load<{ audioService: TestAudioService }>(serviceCode, servicePath);
  deps['@/services/audioService'] = { audioService };
  const { usePlayerCoreStore } = load<{ usePlayerCoreStore(pinia: ReturnType<typeof createPinia>): TestPlayerStore }>(storeCode, storePath);
  const store = usePlayerCoreStore(createPinia());
  store.playbackRate = savedRate;
  if (kernelRate === undefined) store.playMusic = { ...song };

  const advance = async (ms: number) => {
    const end = now + ms;
    for (;;) {
      const next = [...timers].filter(([, timer]) => timer.at <= end)
        .sort((a, b) => a[1].at - b[1].at)[0];
      if (!next) break;
      const [id, timer] = next;
      timers.delete(id);
      now = timer.at;
      await timer.callback();
    }
    now = end;
  };
  const sendKernel = (event: KernelEvent) => {
    Object.assign(audio, event);
    kernelListener({ payload: event });
  };
  return { audioService, store, playlist, calls, advance, sendKernel, failResume: () => { resumeFailure = true; } };
}

for (const autoPlay of [false, true]) {
  test(`冷启动优先恢复原生保存的 B 和完整队列，自动播放=${autoPlay}`, async () => {
    const savedQueue = {
      songs: [
        { id: 1, name: 'A', playMusicUrl: 'local:///a.wav' },
        { id: 2, name: 'B', playMusicUrl: 'local:///b.wav' }
      ], index: 1, mode: 2, isFm: false, initialized: true
    };
    const { store, playlist, calls } = setup({ savedQueue, autoPlay });
    assert.equal(store.playMusic.id, 1, '模拟仍然保存 A 的前端存储');
    await store.initializePlayState();
    assert.equal(store.playMusic.id, 2);
    assert.equal(playlist.playListIndex, 1);
    assert.equal(playlist.playMode, 2);
    assert.deepEqual(playlist.playList.map((song) => song.id), [1, 2]);
    const plays = calls.filter(({ command }) => command === 'audio_play');
    assert.equal(plays.length, 1);
    assert.equal(plays[0].args.track!.id, 2);
    assert.equal(plays[0].args.options!.paused, !autoPlay);
  });
}

test('原生保存的空队列不恢复前端旧歌和旧列表', async () => {
  const { store, playlist, calls } = setup({
    savedQueue: { songs: [], index: 0, mode: 0, isFm: false, initialized: true }
  });
  playlist.playList = [store.playMusic];
  await store.initializePlayState();
  assert.equal(store.playMusic.id, undefined);
  assert.equal(playlist.playList.length, 0);
  assert.equal(calls.filter(({ command }) => command === 'audio_play').length, 0);
});

test('恢复歌词请求完成前已切歌，不覆盖新歌歌词', async () => {
  let finishLoading!: (lyric: TestLyric) => void;
  const { store } = setup({
    kernelRate: 1,
    loadLyrics: () => new Promise<TestLyric>((resolve) => { finishLoading = resolve; })
  });
  await store.initializePlayState();
  const newLyrics = { lrcArray: [{ text: 'new', trText: '' }], lrcTimeArray: [0] };
  store.playMusic = { id: 2, name: 'new song', lyric: newLyrics };
  finishLoading({ lrcArray: [{ text: 'old', trText: '' }], lrcTimeArray: [0] });
  for (let i = 0; i < 5; i++) await Promise.resolve();
  assert.equal(store.playMusic.id, 2);
  assert.deepEqual(store.playMusic.lyric, newLyrics);
});

test('输出失效时冻结真实进度，恢复事件后继续，不触发重新取址', async () => {
  const { audioService, store, advance, sendKernel, calls } = setup({ kernelRate: 1.5 });
  await store.initializePlayState();
  let expired = 0;
  audioService.on('url_expired', () => expired++);
  await advance(1000);
  sendKernel({ type: 'state', playing: false, recoveringOutput: true, positionSecs: 20.25, durationSecs: 120 });
  await advance(5000);
  assert.equal(audioService.getCurrentPosition(), 20.25);
  assert.equal(audioService.isKernelPlaying(), false);
  sendKernel({ type: 'state', playing: true, recoveringOutput: false, positionSecs: 20.25, durationSecs: 120 });
  await advance(1000);
  assert.equal(audioService.getCurrentPosition(), 21.75);
  assert.equal(expired, 0);
  assert.deepEqual(calls, []);
});

test('输出恢复期间续播失败保留歌曲，不重试或重新取址', async () => {
  const { audioService, store, advance, sendKernel, failResume, calls } = setup({ kernelRate: 1, paused: true });
  await store.initializePlayState();
  const errors: string[] = [];
  for (const event of ['url_expired', 'playerror', 'audio_error']) {
    audioService.on(event, () => errors.push(event));
  }
  sendKernel({ type: 'state', playing: false, recoveringOutput: true, positionSecs: 20, durationSecs: 120 });
  failResume();
  audioService.resume();
  audioService.resume();
  for (let i = 0; i < 10; i++) await Promise.resolve();
  await advance(5000);
  assert.deepEqual(errors, []);
  assert.equal(audioService.isKernelPlaying(), false);
  assert.equal(audioService.getCurrentTrack().id, 1);
  assert.equal(audioService.getCurrentPosition(), 20);
  assert.deepEqual(calls.map(({ command }) => command), ['audio_resume', 'audio_status']);
  sendKernel({ type: 'state', playing: true, recoveringOutput: false, positionSecs: 20, durationSecs: 120 });
  assert.equal(audioService.isKernelPlaying(), true);
});

test('续播命令失败但内核随后恢复时，以查询到的实际状态为准', async () => {
  const { audioService, store, sendKernel, failResume, calls } = setup({ kernelRate: 1, paused: true });
  await store.initializePlayState();
  failResume();
  audioService.resume();
  sendKernel({ type: 'state', playing: true, recoveringOutput: false, positionSecs: 20.5, durationSecs: 120 });
  for (let i = 0; i < 10; i++) await Promise.resolve();
  assert.equal(audioService.isKernelPlaying(), true);
  assert.deepEqual(calls.map(({ command }) => command), ['audio_resume', 'audio_status']);
});

test('暂停后继续播放读取内核实际状态并保持当前位置', async () => {
  const { audioService, store, advance, calls } = setup({ kernelRate: 1.5, paused: true });
  await store.initializePlayState();
  audioService.resume();
  for (let i = 0; i < 10; i++) await Promise.resolve();
  assert.equal(audioService.isKernelPlaying(), true);
  assert.equal(audioService.getCurrentPosition(), 20);
  await advance(1000);
  assert.equal(audioService.getCurrentPosition(), 21.5);
  assert.equal(calls.filter(({ command }) => command === 'audio_resume').length, 1);
});

for (const paused of [false, true]) {
  test(`窗口重建保留非默认倍速（${paused ? '暂停' : '播放'}），超过两秒不重启音频`, async () => {
    const { audioService, store, calls, advance } = setup({
      kernelRate: 1.5, savedRate: 0.75, paused
    });
    await store.initializePlayState();
    await advance(3000);

    assert.equal(store.playbackRate, 1.5);
    assert.equal(audioService.getPlaybackRate(), 1.5);
    assert.equal(audioService.isKernelPlaying(), !paused);
    assert.equal(audioService.getCurrentPosition(), paused ? 20 : 24.5);
    assert.deepEqual(calls, [], '接管内核不应重新播放、设置倍速或暂停');
  });
}

test('重复设置相同倍速不下发命令，实际更改仍下发且位置连续', async () => {
  const { audioService, store, calls, advance } = setup({ kernelRate: 1.5 });
  await store.initializePlayState();
  await advance(1000);
  store.setPlaybackRate(1.5);
  assert.deepEqual<unknown>(calls, []);
  const position = audioService.getCurrentPosition();
  store.setPlaybackRate(0.75);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].command, 'audio_set_rate');
  assert.equal(calls[0].args.rate, 0.75);
  assert.equal(audioService.getCurrentPosition(), position);
  await advance(1000);
  assert.equal(audioService.getCurrentPosition(), position + 0.75);
});

test('冷启动恢复保存的非默认倍速，无延迟重设', async () => {
  const { audioService, store, calls, advance } = setup({ savedRate: 1.5 });
  await store.initializePlayState();
  assert.equal(audioService.getPlaybackRate(), 1.5);
  assert.equal(audioService.isActuallyPlaying(), true);
  assert.ok(calls.some(({ command }) => command === 'audio_play'));
  assert.equal(calls.find(({ command }) => command === 'audio_play')!.args.options!.rate, 1.5);
  assert.equal(calls.filter(({ command }) => command === 'audio_set_rate').length, 0);
  const count = calls.length;
  await advance(3000);
  assert.equal(calls.length, count, '加载完成后不应再次设置音频参数');
});

test('旧加载晚返回不会暂停或覆盖已开始的新歌，播放参数只提交一次', async () => {
  let release!: (info: { durationMs: number }) => void;
  const { audioService, calls } = setup({ invokeHook: (command, args) => {
    if (command === 'audio_play' && args.url === 'A') return new Promise<{ durationMs: number }>((resolve) => { release = resolve; });
  } });
  const old = audioService.play('A', { id: 1 }, false).catch(() => null);
  for (let i = 0; i < 30 && !release; i++) await Promise.resolve();
  const sound = await audioService.play('B', { id: 2 }, true);
  release({ durationMs: 1000 });
  await old;
  assert.equal(audioService.getCurrentSound(), sound);
  assert.equal(audioService.getCurrentTrack().id, 2);
  assert.equal(audioService.isKernelPlaying(), true);
  assert.equal(calls.filter(({ command }) => command === 'audio_pause').length, 0);
  assert.equal(calls.find(({ command, args }) => command === 'audio_play' && args.url === 'A')!.args.options!.paused, true);
});

test('已卸载的旧 sound 不能暂停、停止、调音量或改变新歌倍速', async () => {
  const { audioService, calls } = setup();
  const old = await audioService.play('A', { id: 1 });
  const current = await audioService.play('B', { id: 2 });
  calls.length = 0;
  old.pause(); old.play(); old.stop(); old.unload(); old.volume(0.1); old.rate(2);
  assert.equal(calls.length, 0);
  assert.equal(audioService.getCurrentSound(), current);
  assert.equal(audioService.isKernelPlaying(), true);
});

test('停止会使尚未返回的播放请求失效', async () => {
  let release!: (info: { durationMs: number }) => void;
  const { audioService } = setup({ invokeHook: (command) => {
    if (command === 'audio_play') return new Promise<{ durationMs: number }>((resolve) => { release = resolve; });
  } });
  const pending = audioService.play('A', { id: 1 }).catch(() => null);
  for (let i = 0; i < 30 && !release; i++) await Promise.resolve();
  audioService.stop();
  release({ durationMs: 1000 });
  await pending;
  assert.equal(audioService.getCurrentSound(), null);
  assert.equal(audioService.isKernelPlaying(), false);
});

test('挂起后接管后台新歌曲，同时恢复进度、音量与倍速，不发送播放命令', async () => {
  const { audioService, store, calls } = setup({ kernelRate: 1 });
  await store.initializePlayState();
  audioService.setRendererActive(false);
  calls.length = 0;
  audioService.adoptSnapshot({ url: 'B', positionSecs: 43, durationSecs: 100, rate: 1.5, volume: 0.2, playing: true }, { id: 2 });
  audioService.setRendererActive(true);
  assert.equal(audioService.getCurrentTrack().id, 2);
  assert.equal(audioService.getCurrentPosition(), 43);
  assert.equal(audioService.getPlaybackRate(), 1.5);
  assert.equal(audioService.getVolumeValue(), 0.2);
  assert.equal(calls.length, 0);
});

test('自然结束由原生队列推进，接管前后均不再触发前端续播', async () => {
  const { audioService, store, sendKernel } = setup({ kernelRate: 1 });
  await store.initializePlayState();
  let ended = 0;
  audioService.on('end', () => ended++);
  audioService.setRendererActive(false);
  sendKernel({ type: 'end' });
  audioService.setRendererActive(true);
  sendKernel({ type: 'end' });
  assert.equal(ended, 0);
});
