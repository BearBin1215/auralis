import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import type { LyricLine, Track } from './types.ts';

export const duration = 40;
export const lyricLines: LyricLine[] = [0, 3000, 6000, 9000].map((startTime, index) => ({
  text: `测试歌词 ${index + 1}`,
  trText: `Translation ${index + 1}`,
  startTime,
  duration: 3000,
  words: [
    { text: '测试歌词', startTime, duration: 1500, space: true },
    { text: String(index + 1), startTime: startTime + 1500, duration: 1500 }
  ]
}));

export const cachedLyrics = {
  yrc: {
    lyric: lyricLines.map((line, index) =>
      `[${line.startTime},3000](${line.startTime},1500,0)缓存歌词（现场）(live) (${line.startTime + 1500},1500,0)${index + 1}`
    ).join('\n')
  },
  tlyric: {
    lyric: lyricLines.map((_, index) => `[00:0${index * 3}.00]Cached translation ${index + 1}`).join('\n')
  }
};

function silentWave() {
  const wave = Buffer.alloc(44 + 22050 * 2 * duration);
  wave.write('RIFF');
  wave.writeUInt32LE(wave.length - 8, 4);
  wave.write('WAVEfmt ', 8);
  wave.writeUInt32LE(16, 16);
  wave.writeUInt16LE(1, 20);
  wave.writeUInt16LE(1, 22);
  wave.writeUInt32LE(22050, 24);
  wave.writeUInt32LE(44100, 28);
  wave.writeUInt16LE(2, 32);
  wave.writeUInt16LE(16, 34);
  wave.write('data', 36);
  wave.writeUInt32LE(wave.length - 44, 40);
  return wave;
}

export function songsAt(root: string): (Track & { playMusicUrl: string })[] {
  return ['e2e-0', 999999998, 'e2e-2'].map((id, index) => ({
    id,
    name: `E2E 曲目 ${index}`,
    source: 'local',
    ar: [{ id: 0, name: 'E2E' }],
    al: { id: 0, name: 'E2E' },
    dt: duration * 1000,
    playMusicUrl: `local:///${join(root, 'music', `fixture-${index}.wav`)}`,
    ...(index === 0 ? { lyric: { lrcArray: lyricLines, lrcTimeArray: [0, 3, 6, 9] } } : {})
  }));
}

export function prepareFixtures(root: string, appDataDir: string) {
  for (const directory of ['music', 'outside', 'cache', 'webview']) {
    mkdirSync(join(root, directory), { recursive: true });
  }
  const wave = silentWave();
  for (let index = 0; index < 3; index++) {
    writeFileSync(join(root, 'music', `fixture-${index}.wav`), wave);
  }
  writeFileSync(join(root, 'outside', 'denied.wav'), wave);
  mkdirSync(appDataDir, { recursive: true });
  const defaults = JSON.parse(readFileSync(new URL('../../src/shared/set.json', import.meta.url), 'utf8'));
  writeFileSync(join(appDataDir, 'config.json'), JSON.stringify({
    lyricWindowOpen: true,
    set: {
      ...defaults,
      autoPlay: false,
      noAnimate: true,
      enableMusicUnblock: false,
      enabledMusicSources: [],
      backgroundMode: 'destroy',
      downloadPath: join(root, 'music'),
      localMusicDirs: [join(root, 'music')],
      diskCacheDir: join(root, 'cache')
    },
    shortcuts: Object.fromEntries([
      'togglePlay', 'prevPlay', 'nextPlay', 'toggleWindow', 'toggleDesktopLyric'
    ].map(action => [action, { enabled: false }]))
  }));
  // 预置原生授权，测试仍通过正常的权限校验读取夹具。
  writeFileSync(join(appDataDir, 'directory-grants.json'), JSON.stringify([join(root, 'music'), join(root, 'cache')]));
}

export async function startFixtureServer() {
  const wave = silentWave();
  let requests = 0;
  let origin: string;
  const server = createServer((request, response) => {
    const url = request.url ?? '/';
    if (url.startsWith('/api/')) {
      requests++;
      response.setHeader('content-type', 'application/json');
      response.end(JSON.stringify(url.startsWith('/api/fail')
        ? {}
        : { url: `${origin}/fixture.wav` }));
      return;
    }
    response.setHeader('content-type', 'audio/wav');
    response.setHeader('content-length', wave.length);
    response.end(wave);
  });
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('HTTP 夹具未监听 TCP 端口。');
  origin = `http://127.0.0.1:${address.port}`;
  const endpoint = `${origin}/api/music`;
  return {
    endpoint,
    get requests() { return requests; },
    lxScript: `/* @name E2E */ const lx = globalThis.lx; lx.on('request', async () => {
      const result = await new Promise((resolve, reject) => lx.request('${endpoint}', {},
        (error, _response, body) => error ? reject(error) : resolve(body))); return result.url;
    }); lx.send('inited', { sources: { wy: { actions: ['musicUrl'], qualitys: ['320k'] } } });`,
    close: () => new Promise<void>((resolve, reject) => {
      server.close(error => error ? reject(error) : resolve());
      server.closeAllConnections();
    })
  };
}
