// 本地曲库回归：执行实际页面和歌曲 hook，模拟原生授权回复。
// pnpm test
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import ts from 'typescript';
import { parse, compileScript } from 'vue/compiler-sfc';

const read = (path: string) => readFileSync(new URL('../../' + path, import.meta.url), 'utf8');
const compile = (source: string) => ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
}).outputText;
const pageFile = 'src/renderer/views/local-music/index.vue';
const { descriptor } = parse(read(pageFile), { filename: pageFile });
const pageCode = compile(compileScript(descriptor, { id: 'local-music' }).content);
const hookCode = compile(read('src/renderer/hooks/useSongItem.ts'));
const quiet = { log() {}, warn() {}, error() {} };
const song = { id: 'local-1', name: 'Local', title: 'Local', playMusicUrl: 'local:///song.wav' };
const other = { ...song, id: 'local-2', name: 'Second', title: 'Second' };
type LocalSong = typeof song;
interface AccessResponse { granted: boolean; error?: string }
type PlaybackCall =
  | { type: 'access'; channel: string; url: string }
  | { type: 'queue'; ids: string[] }
  | { type: 'play'; id: string };
interface LocalPage {
  searchKeyword: { value: string };
  handlePlaySong(song: LocalSong): Promise<boolean>;
  handlePlayAll(): Promise<void>;
}
interface SongItemModule {
  useSongItem(props: { item: LocalSong }): { playMusicEvent(song: LocalSong): Promise<boolean> };
}

function setup({ response = { granted: true }, invoke }: {
  response?: AccessResponse; invoke?: () => Promise<AccessResponse>;
} = {}) {
  const calls: PlaybackCall[] = [];
  const messages: string[] = [];
  const provided = new Map<unknown, unknown>();
  const player = {
    isPlay: true,
    playMusic: { id: 'old' },
    setPlayList: (list: LocalSong[]) => calls.push({ type: 'queue', ids: Array.from(list, ({ id }) => id) }),
    setPlay: async (value: LocalSong) => { calls.push({ type: 'play', id: value.id }); return true; }
  };
  const dependencies: Record<string, unknown> = {
    vue: {
      computed: <T>(fn: () => T) => ({ get value() { return fn(); } }),
      ref: <T>(value: T) => ({ value }),
      defineComponent: <T>(options: T) => options,
      onMounted() {},
      provide: (key: unknown, value: unknown) => provided.set(key, value),
      inject: (key: unknown, fallback: unknown) => provided.get(key) ?? fallback
    },
    'vue-i18n': { useI18n: () => ({ t: (key: string) => key }) },
    'naive-ui': {
      createDiscreteApi: () => ({ message: { error: (value: string) => messages.push(value) } }),
      useMessage: () => ({ error: (value: string) => messages.push(value) })
    },
    '@/store': { usePlayerStore: () => player, useRecommendStore: () => ({}) },
    '@/store/modules/player': { usePlayerStore: () => player },
    '@/store/modules/localMusic': { useLocalMusicStore: () => ({ musicList: [song, other] }) },
    '@/components/common/SongItem.vue': {},
    '@/utils/localMusicUtils': {
      filterByKeyword: (list: LocalSong[], keyword: string) => list.filter((item) => item.title.includes(keyword)),
      toSongResult: (value: LocalSong) => value
    },
    '@/utils': { getImgUrl: () => '' },
    '@/utils/linearColor': { getImageBackground: async () => ({}) },
    '../api/music': {},
    './useArtist': { useArtist: () => ({ navigateToArtist() {} }) },
    './useDownload': { useDownload: () => ({ downloadMusic() {}, downloadLyric() {} }) }
  };
  const load = <T extends object>(code: string): T => {
    const exports = {} as T;
    runInNewContext(code, {
      exports, Error, console: quiet,
      require: (name: string) => {
        assert.ok(Object.hasOwn(dependencies, name), '未模拟的依赖: ' + name);
        return dependencies[name];
      },
      window: { electron: { ipcRenderer: { invoke: async (channel: string, url: string) => {
        calls.push({ type: 'access', channel, url });
        return invoke ? invoke() : response;
      } } } }
    });
    return exports;
  };
  const hook = load<SongItemModule>(hookCode);
  dependencies['@/hooks/useSongItem'] = hook;
  const page = load<{ default: { setup(props: object, context: { expose(): void }): LocalPage } }>(pageCode).default.setup({}, { expose() {} });
  return { page, hook, calls, messages, player, provided };
}

test('本地歌曲授权成功后先同步列表，再播放选中的歌曲', async () => {
  const { hook, calls } = setup();
  const item = hook.useSongItem({ item: other });
  assert.equal(await item.playMusicEvent(other), true);
  assert.deepEqual(calls, [
    { type: 'access', channel: 'request-local-playback-access', url: other.playMusicUrl },
    { type: 'queue', ids: [song.id, other.id] },
    { type: 'play', id: other.id }
  ]);
});

test('取消授权时保留当前歌曲和队列，不显示播放失败', async () => {
  const { hook, calls, messages, player } = setup({ response: { granted: false } });
  assert.equal(await hook.useSongItem({ item: song }).playMusicEvent(song), false);
  assert.deepEqual(calls.map(({ type }) => type), ['access']);
  assert.equal(player.playMusic.id, 'old');
  assert.equal(player.isPlay, true);
  assert.deepEqual(messages, []);
});

test('原生授权错误直接显示，且不提交队列或播放', async () => {
  const { page, calls, messages } = setup({ response: { granted: false, error: '所选目录不包含歌曲' } });
  assert.equal(await page.handlePlaySong(song), false);
  assert.deepEqual(calls.map(({ type }) => type), ['access']);
  assert.deepEqual(messages, ['所选目录不包含歌曲']);
});

test('播放全部使用同一授权流程，并遵守当前筛选结果', async () => {
  const { page, calls } = setup();
  page.searchKeyword.value = 'Second';
  await page.handlePlayAll();
  assert.deepEqual(calls.slice(1), [
    { type: 'queue', ids: [other.id] },
    { type: 'play', id: other.id }
  ]);
});

test('授权选择未完成时忽略重复点击，取消后可再次播放', async () => {
  let resolve!: (response: AccessResponse) => void;
  const { page, calls } = setup({ invoke: () => new Promise<AccessResponse>((done) => { resolve = done; }) });
  const pending = page.handlePlaySong(song);
  assert.equal(await page.handlePlaySong(other), false);
  assert.equal(calls.length, 1);
  resolve({ granted: false });
  assert.equal(await pending, false);

  const retry = page.handlePlaySong(other);
  assert.equal(calls.length, 2);
  resolve({ granted: true });
  assert.equal(await retry, true);
});

test('等待授权时筛选结果变化，仍使用点击歌曲时的队列', async () => {
  let resolve!: (response: AccessResponse) => void;
  const { page, calls } = setup({ invoke: () => new Promise<AccessResponse>((done) => { resolve = done; }) });
  const pending = page.handlePlaySong(song);
  page.searchKeyword.value = 'Second';
  resolve({ granted: true });
  assert.equal(await pending, true);
  assert.deepEqual(calls.slice(1), [
    { type: 'queue', ids: [song.id, other.id] },
    { type: 'play', id: song.id }
  ]);
});

test('页面未提供播放处理函数时，通用歌曲组件保持原有行为', async () => {
  const { hook, calls, provided } = setup();
  provided.clear();
  const online = { ...song, playMusicUrl: 'https://example.test/song' };
  assert.equal(await hook.useSongItem({ item: online }).playMusicEvent(online), true);
  assert.deepEqual(calls, [{ type: 'play', id: song.id }]);
});
