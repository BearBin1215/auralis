// 隔离配置启动应用后运行：CDP_PORT=9333，AURALIS_TEST_ROOT 指向测试目录。
// 测试数据只在 AURALIS_TEST_ROOT 中创建，不读取真实账号或曲库。
import assert from 'node:assert/strict';
import { mkdirSync, readFileSync, writeFileSync, existsSync } from 'node:fs';
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';

const root = process.env.AURALIS_TEST_ROOT || join(tmpdir(), 'auralis-migration-regression');
const port = Number(process.env.CDP_PORT || 9333);
const startupOnly = process.argv.includes('--startup-only');
const webviewHost = startupOnly ? 'tauri.localhost' : '127.0.0.1:1420';
const playerCore = "document.querySelector('#app')?.__vue_app__?.config.globalProperties.$pinia?._s.get('playerCore')";
const rendererReady = `!!document.querySelector('.app-container:not([inert])') && !!${playerCore}`;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const checked = [];
const backgroundMode = process.env.AURALIS_BACKGROUND_MODE || 'destroy';
const check = (name, value) => { assert.ok(value, name); checked.push(name); console.log('PASS ' + name); };
const wave = Buffer.alloc(44 + 22050 * 2 * 40);
wave.write('RIFF'); wave.writeUInt32LE(wave.length - 8, 4); wave.write('WAVEfmt ', 8);
wave.writeUInt32LE(16, 16); wave.writeUInt16LE(1, 20); wave.writeUInt16LE(1, 22);
wave.writeUInt32LE(22050, 24); wave.writeUInt32LE(44100, 28); wave.writeUInt16LE(2, 32); wave.writeUInt16LE(16, 34);
wave.write('data', 36); wave.writeUInt32LE(wave.length - 44, 40);
mkdirSync(join(root, 'music'), { recursive: true });
mkdirSync(join(root, 'outside'), { recursive: true });
const songs = [0, 1, 2].map(index => {
  const path = join(root, 'music', `regression-${index}.wav`); writeFileSync(path, wave);
  return { id: `regression-${index}`, name: `Regression ${index}`, source: 'local',
    ar: [{ id: 0, name: 'Test' }], al: { id: 0, name: 'Regression' }, dt: 40000,
    playMusicUrl: `local:///${path}`, lyric: { lrcArray: [{ time: 0, text: 'Test lyric' }], lrcTimeArray: [0] } };
});
const outside = join(root, 'outside', 'secret.wav'); writeFileSync(outside, wave);

async function targets() { return fetch(`http://127.0.0.1:${port}/json`).then(r => r.json()); }
async function waitFor(fn, label, timeout = 12000) {
  const deadline = Date.now() + timeout;
  do { try { const value = await fn(); if (value) return value; } catch {} await sleep(100); } while (Date.now() < deadline);
  throw new Error('等待超时: ' + label);
}
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const restoreWindow = () => {
  const child = spawn(resolve(process.env.AURALIS_TEST_EXE || 'src-tauri/target/debug/auralis.exe'), [],
    { detached: true, stdio: 'ignore', windowsHide: true });
  child.unref();
};
async function attach() {
  await sleep(800);
  const target = await waitFor(async () => (await targets()).find(t => {
    if (t.type !== 'page') return false;
    const url = new URL(t.url);
    return url.host === webviewHost;
  }), 'WebView');
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
  let id = 0; const pending = new Map();
  ws.onmessage = event => { const m = JSON.parse(event.data); const slot = pending.get(m.id); if (slot) { pending.delete(m.id); clearTimeout(slot.timeout); m.error ? slot.reject(Error(JSON.stringify(m.error))) : slot.resolve(m.result); } };
  const send = (method, params) => new Promise((resolve, reject) => { const requestId = ++id;
    const timeout = setTimeout(() => { pending.delete(requestId); reject(Error('CDP timeout')); }, 20000);
    pending.set(requestId, { resolve, reject, timeout }); ws.send(JSON.stringify({ id: requestId, method, params }));
  });
  const ev = async expression => { const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text); return r.result.value; };
  try {
    await waitFor(() => ev(rendererReady), 'renderer reconciliation');
  } catch (error) {
    ws.close();
    throw error;
  }
  const invoke = (command, args = {}) => ev(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)})`);
  const channel = (name, ...args) => invoke('ipc_invoke', { channel: name, args });
  const fire = (name, ...args) => invoke('ipc_send', { channel: name, args });
  return { ev, invoke, channel, fire, reload: () => send('Page.reload'), close: () => ws.close() };
}

if (startupOnly) {
  const app = await attach();
  try {
    assert.ok((await app.ev('window.__AURALIS_BOOTSTRAP__.appDataDir')).endsWith('com.auralis.app.regression'), '必须使用隔离的应用标识');
    assert.equal((await app.invoke('audio_status')).url, null, '请用空白 WebView profile 启动发布版');
    await app.invoke('settings_update', { patch: { autoPlay: false } });
    await app.ev(`
      localStorage.setItem('player-core-store', JSON.stringify({ playMusic: ${JSON.stringify(songs[0])} }));
      localStorage.setItem('playlist-store', JSON.stringify({ playList: ${JSON.stringify(songs)}, playListIndex: 0, playMode: 0 }));
    `);
    await app.reload();
    await waitFor(
      async () => await app.ev(`${rendererReady} && ${playerCore}.playMusic.id === ${JSON.stringify(songs[0].id)}`) &&
        (await app.channel('queue:state')).songs.length === songs.length,
      '发布版恢复保存的播放列表'
    );
    check('发布版冷启动后界面可操作，原生队列保留完整列表', (await app.invoke('audio_status')).paused);
    const volume = (await app.invoke('audio_status')).volume;
    await app.ev(`document.body.dispatchEvent(new KeyboardEvent('keydown', {
      key: 'ArrowDown', code: 'ArrowDown', ctrlKey: true, altKey: true, bubbles: true
    }))`);
    await waitFor(async () => (await app.invoke('audio_status')).volume < volume, '应用内音量快捷键');
    await waitFor(async () => (await app.invoke('audio_status')).url, '内核已装载待播曲目');
    await app.invoke('audio_resume');
    await waitFor(async () => (await app.invoke('audio_status')).playing && await app.ev(`${playerCore}.isPlay`), '播放状态同步');
    for (const [step, song] of [[1, songs[1]], [-1, songs[0]]]) {
      await app.channel('queue:step', step);
      await waitFor(async () => (await app.channel('queue:state')).nowPlaying?.id === song.id &&
        await app.ev(`${playerCore}?.playMusic.id === ${JSON.stringify(song.id)} && ${playerCore}.isPlay`), String(step));
    }
    await app.invoke('audio_pause');
    await waitFor(async () => (await app.invoke('audio_status')).paused && await app.ev(`!${playerCore}.isPlay`), '暂停状态同步');
    console.log('PASS 发布版播放状态和切歌同步');
  } finally {
    app.close();
  }
  process.exit(0);
}

let main;
let scriptRequests = 0;
const server = createServer((req, res) => {
  if (req.url.startsWith('/api/')) scriptRequests++;
  if (req.url.startsWith('/api/fail')) { res.setHeader('content-type','application/json'); res.end('{}'); }
  else if (req.url.startsWith('/api/')) { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify({ url: `http://127.0.0.1:${server.address().port}/fixture.wav` })); }
  else { res.setHeader('content-type', 'audio/wav'); res.setHeader('content-length', wave.length); res.end(wave); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
try {
  main = await attach();
  const appData = await main.ev(`window.__AURALIS_BOOTSTRAP__.appDataDir`);
  assert.ok(appData.endsWith('com.auralis.app.regression'), '必须使用隔离的应用标识');
  await main.invoke('settings_update', {patch:{backgroundMode}});
  await main.invoke('audio_stop');
  await main.channel('sleep-timer:sync', { type: 'none', value: 0 });
  check('公开 SDK 桥与实际界面正常加载', await main.ev(`!!window.electron && document.querySelector('#app').children.length > 0`));
  const list = await main.channel('scan-local-music', join(root, 'music'));
  check('已授权目录扫描和本地 WAV 元数据', list.files?.length >= 3 && (await main.invoke('audio_probe', { url: songs[0].playMusicUrl })).durationMs === 40000);
  await assert.rejects(main.invoke('audio_probe', { url: `local:///${outside}` }));
  await assert.rejects(main.invoke('settings_update', { patch: { downloadPath: join(root, 'outside') } }));
  await assert.rejects(main.invoke('settings_update', { patch: { localMusicDirs: [root] } }));
  check('配置不能扩大目录授权，越权本地读取被拒绝', existsSync(outside));
  check('拒绝删除未登记的下载文件', await main.channel('delete-downloaded-music', join(root, 'music', 'regression-0.wav')) === false && existsSync(join(root, 'music', 'regression-0.wav')));
  await main.invoke('settings_update', { patch: { musicQuality: 'standard' } });
  await waitFor(() => main.ev(`window.electron.ipcRenderer.sendSync('get-store-value', 'set').musicQuality === 'standard'`), 'settings mirror');
  await main.invoke('settings_update', { patch: { musicQuality: 'higher' } });
  check('运行中的同步配置镜像随原生保存更新', true);
  const savedLyrics = await main.channel('save-lyric-file',{filename:'regression-export',lrcContent:'[00:00.00]Regression'});
  check('歌词导出仍写入已授权下载目录',savedLyrics.success && readFileSync(savedLyrics.path,'utf8').includes('Regression'));
  await main.invoke('settings_update',{patch:{enableDiskCache:true}});
  const cachedLyric = {lrc:{lyric:'[00:00.00]Regression cache'}};
  check('磁盘歌词缓存写入和读取正常',await main.channel('cache-lyric',999999999,cachedLyric) && (await main.channel('get-cached-lyric',999999999)).lrc.lyric === cachedLyric.lrc.lyric);
  await main.invoke('settings_update',{patch:{enableDiskCache:false}});


  const credential = 'MUSIC_U=auralis-test-only';
  await main.invoke('session_set', { cookie: credential });
  await main.invoke('session_set', { cookie: credential + '-replacement' });
  check('凭据通过 DPAPI 加密保存且支持替换', !readFileSync(join(appData, 'session.dat')).includes(Buffer.from(credential)) && await main.invoke('session_status'));
  await main.invoke('session_set', { cookie: null });
  check('清除凭据同步删除持久化文件', !existsSync(join(appData, 'session.dat')) && !await main.invoke('session_status'));
  const api = await main.invoke('ncm_request', { request: { path: '/search', params: { keywords: 'test', limit: 1 } } });
  check('网易云请求通过进程内服务返回标准响应', api.status === 200 && api.data.code === 200);
  await assert.rejects(main.invoke('ncm_request', {request:{path:'https://example.com'}}));
  await assert.rejects(main.channel('missing-channel-regression'));
  check('未知接口与应用外 API 地址明确失败', true);
  const endpoint = `http://127.0.0.1:${server.address().port}/api/music`;
  const lxScript = `/* @name Regression */ const lx = globalThis.lx; let count = 0; lx.on('request', async () => { const value = await new Promise((resolve, reject) => lx.request('${endpoint}', {}, (error, _response, body) => error ? reject(error) : resolve(body))); count++; return value.url; }); lx.send('inited', { sources: { wy: { actions:['musicUrl'],qualitys:['320k'] } } });`;
  const payload = { source: 'wy', action: 'musicUrl', info: { type: '320k', musicInfo: { songmid: 42 } } };
  await main.invoke('lx_execute', { script: lxScript, payload: null });
  check('原生 LX 执行器通过本地 HTTP 完成异步回调', (await main.invoke('lx_execute', { script: lxScript, payload })).endsWith('/fixture.wav'));
  await main.invoke('settings_update', {patch:{enableMusicUnblock:true,enabledMusicSources:['lxMusic'],activeLxMusicApiId:'test',lxMusicScripts:[{id:'test',script:lxScript}]}});
  const resolved = await main.invoke('resolve_track',{song:{id:'source-fixture',name:'Fixture',source:'external'},level:'higher'});
  check('共享原生解析链支持 LX 脚本音源', resolved.url.endsWith('/fixture.wav'));
  await main.invoke('settings_update', {patch:{enableMusicUnblock:false,enabledMusicSources:['custom'],customApiPlugin:JSON.stringify({name:'Regression',apiUrl:endpoint,method:'post',params:{id:'{songId}',quality:'{quality}'},responseUrlPath:'url'})}});
  const custom = await main.invoke('resolve_track',{song:{id:'custom-fixture',name:'Fixture',source:'external'},level:'higher'});
  check('自定义 JSON 音源保留独立开关与 POST 兼容', custom.url.endsWith('/fixture.wav'));
  const beforeFailure = scriptRequests;
  await main.invoke('settings_update', {patch:{customApiPlugin:JSON.stringify({name:'Failure',apiUrl:endpoint.replace('/api/music','/api/fail'),params:{id:'{songId}'},responseUrlPath:'url'})}});
  await assert.rejects(main.invoke('resolve_track',{song:{id:'failed-source',source:'external'},level:'higher'}));
  check('失败的自定义音源只请求一次，不重复跑备用链', scriptRequests === beforeFailure + 1);
  await assert.rejects(main.invoke('resolve_track',{song:{id:'reparse',source:'external',playMusicUrl:endpoint,expiredAt:Date.now()+60000},sources:['custom']}));
  check('手动指定音源失败时明确报错，不返回旧地址', true);

  await main.invoke('settings_update', {patch:{enabledMusicSources:[],activeLxMusicApiId:null,lxMusicScripts:[],customApiPlugin:''}});
  await main.ev(`(async () => { const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia; const playlist = pinia._s.get('playlist'); playlist.setPlayList(${JSON.stringify(songs)}, true); playlist.playMode = 1; pinia._s.get('playerCore').playMusic = ${JSON.stringify(songs[0])}; const audio = (await import('/services/audioService.ts')).audioService; const flush = (await import('/services/queueMirror.ts')).flushQueueMirror; await flush(); audio.setVolume(0); audio.setPlaybackRate(1.5); await audio.play(${JSON.stringify(songs[0].playMusicUrl)}, ${JSON.stringify(songs[0])}, true, 0, null); return true; })()`);
  await waitFor(async () => (await main.invoke('audio_status')).playing, 'play');
  await main.invoke('audio_set_rate', { rate: 1.5 });
  await main.invoke('audio_set_volume', { volume: 0 });
  await main.channel('queue:step', 1);
  await waitFor(async () => (await main.channel('queue:state')).nowPlaying?.id === songs[1].id, 'next');
  await waitFor(() => main.ev(`document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('playerCore').playMusic.id === 'regression-1'`), 'page adopted native next');
  check('前台下一首由 Rust 推进，界面自动接收新曲目', true);
  await Promise.all([main.channel('queue:step', 1), main.channel('queue:step', 1)]);
  await waitFor(async () => (await main.channel('queue:state')).nowPlaying?.id === songs[0].id, 'rapid next');
  check('连续切歌按顺序推进，没有被旧界面索引覆盖', true);
  await main.invoke('audio_pause'); const paused = await main.invoke('audio_status'); await sleep(300); const afterPause = await main.invoke('audio_status');
  check('暂停冻结进度，恢复保留倍速', Math.abs(afterPause.positionSecs - paused.positionSecs) < .1 && afterPause.rate === 1.5);
  await main.invoke('audio_resume');
  await main.invoke('audio_set_eq', { enabled: true, gains: [1,0,0,0,0,0,0,0,0,0] });
  await main.ev(`window.electron.ipcRenderer.once('lyric-window-closed', () => { localStorage.setItem('native-lyric-closed', 'yes'); })`);
  await main.fire('open-lyric');
  await waitFor(() => main.channel('lyric:is-open'), 'native lyric window open');
  check('原生歌词窗口设置已迁移', !!(await main.channel('get-store-value', 'lyricSettings')).displayMode);
  const pages = (await targets()).filter(target => target.type === 'page');
  check('原生歌词窗口不创建额外 WebView 页面', pages.length === 1);
  await main.fire('close-lyric');
  await waitFor(async () => !(await main.channel('lyric:is-open')) && await main.ev(`localStorage.getItem('native-lyric-closed') === 'yes'`), 'native lyric close event');
  check('桌面歌词由 Win32 窗口打开并在关闭后同步主窗口状态', true);
  await main.ev(`(async()=>{document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('playlist').playMode=0;await(await import('/services/queueMirror.ts')).flushQueueMirror();})()`);
  await main.invoke('audio_seek', {secs:38.5});
  await main.fire('mini-tray'); main.close();
  main = null;
  if (backgroundMode === 'destroy') await waitFor(async () => !(await targets()).some(t => t.type === 'page' && t.url.includes('1420')), 'main destroyed');
  else { await sleep(1000); check('挂起策略保留主 WebView', (await targets()).some(t => t.type === 'page' && t.url.includes('1420'))); }
  await wait(2000);
  restoreWindow(); main = await attach();
  await waitFor(async () => (await main.channel('queue:state')).nowPlaying?.id === songs[1].id, 'background next');
  const background = await main.invoke('audio_status');
  check('后台策略执行后仍可切歌并保持倍速', background.playing && background.rate === 1.5);
  await waitFor(() => main.ev(`document.querySelector('#app').__vue_app__?.config.globalProperties.$pinia?._s.get('playerCore')?.playMusic.id === 'regression-1'`), 'restore adoption');
  const restored = await main.invoke('audio_status');
  check('窗口重建沿用内核歌曲、倍速及进度', restored.url === background.url && restored.rate === 1.5 && restored.positionSecs >= background.positionSecs);
  await main.ev(`(async () => { document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('playlist').playMode = 0; await (await import('/services/queueMirror.ts')).flushQueueMirror(); return true; })()`);
  await waitFor(async () => (await main.channel('queue:state')).mode === 0, 'restored queue mode sync');
  await main.invoke('audio_seek', { secs: 39.7 });
  await waitFor(async () => (await main.channel('queue:state')).nowPlaying?.id === songs[2].id, 'native natural end');
  await sleep(400);
  check('自然播完只推进一次', (await main.channel('queue:state')).nowPlaying.id === songs[2].id);
  await main.invoke('audio_seek', {secs:39.7});
  await waitFor(async () => !(await main.invoke('audio_status')).playing,'playlist end');
  await waitFor(() => main.ev(`!document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('playerCore').play`),'page stopped');
  check('顺序列表播完末首后原生和界面都停止',true);
  const history = await main.ev(`document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('playHistory').musicHistory.map(song=>String(song.id))`);
  check('后台切换的歌曲已合并到听歌历史',history.includes(String(songs[1].id)));
  await main.fire('mini-window');
  await waitFor(()=>main.ev(`document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('settings').isMiniMode`),'enter mini');
  await main.fire('mini-tray'); main.close(); main=null;
  if(backgroundMode==='destroy') await waitFor(async()=>!(await targets()).some(t=>t.type==='page' && t.url.includes('1420')),'mini destroyed');
  else await sleep(1000);
  restoreWindow(); main=await attach();
  if(backgroundMode==='destroy') {
    await waitFor(()=>main.ev(`!document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('settings').isMiniMode`),'reset mini state');
    await main.fire('mini-window');
    await waitFor(()=>main.ev(`document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('settings').isMiniMode`),'reenter mini');
  }
  await main.fire('restore-window');
  await waitFor(()=>main.ev(`!document.querySelector('#app').__vue_app__.config.globalProperties.$pinia._s.get('settings').isMiniMode`),'exit mini');
  check('迷你窗口后台恢复后仍能进入和退出',true);
  await main.invoke('audio_play',{url:songs[2].playMusicUrl,track:songs[2]});

  await main.channel('sleep-timer:sync', { type: 'time', value: 1, endTime: Date.now() + 700 });
  await main.fire('mini-tray'); main.close();
  main = null;
  await wait(1500);
  restoreWindow(); main = await attach();
  await waitFor(async () => (await main.invoke('audio_status')).paused, 'background sleep timer', 5000);
  check('主窗口关闭后定时暂停仍正常执行', true);
  await waitFor(() => main.ev(`!!document.querySelector('#app').__vue_app__?.config.globalProperties.$pinia?._s.get('playerCore')`), 'final restore');
  await main.invoke('settings_update', {patch:{enableMusicUnblock:true,enabledMusicSources:['lxMusic'],activeLxMusicApiId:'test',lxMusicScripts:[{id:'test',script:lxScript}]}});
  const scriptSongs=[songs[0],{id:'background-lx',name:'Background LX',source:'external',ar:[{name:'Test'}],dt:40000}];
  await main.ev(`(async()=>{const pinia=document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;const playlist=pinia._s.get('playlist');playlist.setPlayList(${JSON.stringify(scriptSongs)},true);playlist.playMode=0;pinia._s.get('playerCore').playMusic=${JSON.stringify(songs[0])};await(await import('/services/queueMirror.ts')).flushQueueMirror();return true;})()`);
  await waitFor(async()=>(await main.channel('queue:state')).songs?.[1]?.id==='background-lx','script queue sync');
  await main.invoke('audio_play',{url:songs[0].playMusicUrl,track:songs[0]});
  const beforeBackgroundScript = scriptRequests;
  await main.invoke('audio_seek', {secs:38.5});
  await main.fire('mini-tray'); main.close();
  main = null;
  if (backgroundMode === 'destroy') await waitFor(async () => !(await targets()).some(t => t.type === 'page' && t.url.includes('1420')), 'main destroyed for script');
  else await sleep(1000);
  await wait(4000);
  restoreWindow(); main = await attach();
  await waitFor(async () => (await main.channel('queue:state')).nowPlaying?.id === 'background-lx','background LX queue');
  check('主窗口销毁或挂起后 LX 音源仍能解析并实际播放',(await main.invoke('audio_status')).playing && scriptRequests > beforeBackgroundScript);
  await waitFor(() => main.ev('!!document.querySelector("#app").__vue_app__?.config.globalProperties.$pinia?._s.get("playerCore")'),'script restore');
  await main.invoke('audio_stop');
  await main.invoke('settings_update', {patch:{backgroundMode:'destroy',enableMusicUnblock:false,enabledMusicSources:[],activeLxMusicApiId:null,lxMusicScripts:[],customApiPlugin:''}});
  console.log(JSON.stringify({ passed: checked.length, failed: 0 }));
} finally { main?.close(); await new Promise(resolve => server.close(resolve)); }
