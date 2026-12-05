// 桌面歌词「后台取词」回归测试（dev + CDP）。
//
// 覆盖两个反馈场景：
//   1. 主界面销毁到托盘后，再打开/刷新歌词窗 → 歌词应自己加载出来；
//   2. 主界面不在时，歌词窗点「下一首」→ 应真的切歌，并且新歌歌词自己加载出来。
//
// 前置：应用以 WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333 启动，
//       后台策略保持默认 `destroy`（set.backgroundMode 缺省即 destroy）。
// 用法：node scripts/lyric-background-test.mjs
const CDP_PORT = Number(process.env.CDP_PORT || 9333);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const results = [];
function check(name, ok, detail) {
  results.push({ name, ok: !!ok });
  console.log(
    `${ok ? 'PASS' : 'FAIL'}  ${name}${detail === undefined ? '' : '  ' + JSON.stringify(detail).slice(0, 260)}`
  );
}

async function listTargets() {
  try {
    return await fetch(`http://127.0.0.1:${CDP_PORT}/json`).then((response) => response.json());
  } catch {
    return [];
  }
}

async function attach(predicate, tries = 60) {
  for (let i = 0; i < tries; i += 1) {
    const target = (await listTargets()).find(
      (item) => item.type === 'page' && predicate(String(item.url))
    );
    if (target) return connect(target);
    await sleep(500);
  }
  return null;
}

async function connect(target) {
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = () => reject(new Error('ws error'));
    setTimeout(() => reject(new Error('ws timeout')), 8000);
  });

  let nextId = 0;
  const pending = new Map();
  ws.onmessage = (event) => {
    const message = JSON.parse(event.data);
    const slot = pending.get(message.id);
    if (slot) {
      pending.delete(message.id);
      slot.resolve(message.result);
    }
  };

  const send = (method, params) => {
    const id = (nextId += 1);
    ws.send(JSON.stringify({ id, method, params }));
    return new Promise((resolve) => pending.set(id, { resolve }));
  };

  const ev = async (expression) => {
    const result = await send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true
    });
    if (result.exceptionDetails) {
      throw new Error(
        (result.exceptionDetails.exception && result.exceptionDetails.exception.description) ||
          result.exceptionDetails.text ||
          'Runtime.evaluate failed'
      );
    }
    return result.result.value;
  };

  const ipc = (channel, ...args) =>
    ev(
      `window.__TAURI_INTERNALS__.invoke('ipc_send', { channel: ${JSON.stringify(channel)}, args: ${JSON.stringify(args)} })`
    );
  const invoke = (channel, ...args) =>
    ev(
      `window.__TAURI_INTERNALS__.invoke('ipc_invoke', { channel: ${JSON.stringify(channel)}, args: ${JSON.stringify(args)} })`
    );

  return { ev, ipc, invoke, send, close: () => ws.close(), url: target.url };
}

const isMain = (url) =>
  (url.includes('127.0.0.1:1420') || url.includes('tauri.localhost')) && !url.includes('#/lyric');
const isLyric = (url) => url.includes('#/lyric');

async function waitUntil(fn, timeoutMs, intervalMs = 500) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await fn()) return true;
    await sleep(intervalMs);
  }
  return false;
}

/** 读歌词窗 DOM（生产构建没有 __lyricDebug，只能用页面元素判断）。 */
const lyricUi = (conn) =>
  conn.ev(`(() => ({
    domLines: document.querySelectorAll('.lyric-line').length,
    empty: !!document.querySelector('.lyric-empty'),
    title: (document.querySelector('.font-size-controls') || {}).textContent || ''
  }))()`);

async function main() {
  const main = await attach(isMain);
  if (!main) throw new Error('主窗口页面没找到（127.0.0.1:1420）');

  // 1. 选两首「能取到播放地址 + 有歌词」的真实歌曲，交给渲染层正常播放。
  const apiPort = await main.ev(
    `(() => { const set = window.electron.ipcRenderer.sendSync('get-store-value', 'set'); return set && set.musicApiPort; })()`
  );
  console.log('本地 API 端口:', apiPort);

  const songs = await main.ev(`(async () => {
    const api = 'http://127.0.0.1:${apiPort}';
    const search = await fetch(api + '/search?keywords=' + encodeURIComponent('周杰伦') + '&type=1&limit=20').then(r => r.json());
    const list = (search.result && search.result.songs) || [];
    const picked = [];
    for (const song of list) {
      if (picked.length >= 2) break;
      const urlRes = await fetch(api + '/song/url/v1?id=' + song.id + '&level=standard').then(r => r.json()).catch(() => null);
      const url = urlRes && urlRes.data && urlRes.data[0] && urlRes.data[0].url;
      if (!url) continue;
      const lyric = await fetch(api + '/lyric/new?id=' + song.id).then(r => r.json()).catch(() => null);
      const hasLyric = !!(lyric && ((lyric.lrc && lyric.lrc.lyric) || (lyric.yrc && lyric.yrc.lyric)));
      if (!hasLyric) continue;
      picked.push(song);
    }
    return picked;
  })()`);

  if (!songs || songs.length < 2) throw new Error('没找到两首「有播放地址 + 有歌词」的测试歌曲');
  const [songA, songB] = songs;
  console.log('测试歌曲:', songA.id, songA.name, '/', songB.id, songB.name);

  const started = await main.ev(`(async () => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const player = pinia._s.get('playerCore');
    const playlist = pinia._s.get('playlist');
    const songs = ${JSON.stringify(songs)};
    playlist.setPlayList(songs, true);
    const ok = await player.handlePlayMusic({ ...songs[0], isFirstPlay: true });
    await new Promise(r => setTimeout(r, 3500));
    return {
      ok, name: player.playMusic && player.playMusic.name,
      id: player.playMusic && player.playMusic.id,
      lines: (player.lrcArray || []).length,
      playing: player.play
    };
  })()`);
  check('主界面正常播放第一首并取到歌词', started && started.playing === true, started);
  if (!started || started.playing !== true) throw new Error('主界面播放失败，后续场景无法验证');

  // 2. 主界面在的时候打开歌词窗：走原来的推送链路，确认没有回归。
  await main.ipc('open-lyric');
  let lyric = await attach(isLyric);
  if (!lyric) throw new Error('歌词窗没起来');
  await waitUntil(async () => {
    const ui = await lyricUi(lyric);
    return ui.domLines > 0;
  }, 10000);
  const opened = await lyricUi(lyric);
  check('主界面在时不回归：歌词窗收到推送并显示歌词', opened.domLines > 0, opened);

  // 3. 隐藏到托盘（默认 destroy 策略：主界面 WebView 被销毁）。
  await main.ipc('mini-tray');
  const mainGone = await waitUntil(
    async () => !(await listTargets()).some((item) => isMain(String(item.url))),
    15000
  );
  check('主界面已被销毁，只剩歌词窗', mainGone);
  main.close();

  // 4. 模拟「后台时从托盘打开歌词窗」：刷新歌词窗页面，重新走一遍挂载流程。
  //    主界面不在，没人再推歌词，只能由歌词窗自己按内核当前曲目取。
  lyric.close();
  lyric = await attach(isLyric);
  if (!lyric) throw new Error('刷新后歌词窗没找回来');
  await lyric.send('Page.reload');
  await sleep(2500);
  lyric.close();
  lyric = await attach(isLyric);
  if (!lyric) throw new Error('刷新后歌词窗没找回来');

  await waitUntil(async () => {
    const ui = await lyricUi(lyric);
    const state = await lyric.invoke('lyric:state');
    return ui.domLines > 0 && state && String(state.song && state.song.id) === String(songA.id);
  }, 15000);
  const afterReload = await lyricUi(lyric);
  const reloadState = await lyric.invoke('lyric:state');
  check(
    '后台重新打开歌词窗：自己取到当前歌歌词',
    afterReload.domLines > 0 &&
      !afterReload.empty &&
      reloadState &&
      String(reloadState.song && reloadState.song.id) === String(songA.id) &&
      reloadState.rendererAvailable === false,
    { ...afterReload, state: reloadState && reloadState.song, available: reloadState && reloadState.rendererAvailable }
  );
  check('歌词窗显示的是当前歌曲名', String(afterReload.title).includes(songA.name), afterReload.title);

  // 5. 后台点歌词窗的「下一首」：按钮走 control-back → Rust 队列推进 → 新歌歌词自己加载。
  await lyric.ipc('control-back', 'next');
  const switched = await waitUntil(async () => {
    const state = await lyric.invoke('lyric:state');
    const ui = await lyricUi(lyric);
    return (
      state &&
      String(state.song && state.song.id) === String(songB.id) &&
      ui.domLines > 0 &&
      String(ui.title).includes(songB.name)
    );
  }, 25000);
  const afterNext = await lyric.ev(`(async () => {
    const status = await window.__TAURI_INTERNALS__.invoke('audio_status');
    const state = await window.__TAURI_INTERNALS__.invoke('ipc_invoke', { channel: 'lyric:state', args: [] });
    return {
      playing: status && status.playing,
      positionSecs: status && status.positionSecs,
      kernelSong: state && state.song && state.song.id,
      rendererAvailable: state && state.rendererAvailable,
      domLines: document.querySelectorAll('.lyric-line').length,
      empty: !!document.querySelector('.lyric-empty'),
      title: (document.querySelector('.font-size-controls') || {}).textContent || ''
    };
  })()`);
  check('后台切歌真的换了歌（内核与状态都指向第二首）', switched, {
    kernelSong: afterNext.kernelSong,
    id: songB.id,
    positionSecs: afterNext.positionSecs
  });
  check('后台切歌后仍在播放', afterNext.playing === true, afterNext);
  check(
    '后台切歌后歌词窗自己加载了新歌歌词',
    afterNext.domLines > 0 &&
      !afterNext.empty &&
      String(afterNext.kernelSong) === String(songB.id),
    afterNext
  );
  check('后台切歌后标题跟着换成新歌', String(afterNext.title).includes(songB.name), afterNext.title);

  // 收尾：把主窗口叫回来，方便连续跑别的验证。
  await lyric.ipc('restore-window');
  await sleep(1500);
  lyric.close();
  const failed = results.filter((item) => !item.ok);
  console.log(`\n通过 ${results.length - failed.length}/${results.length}`);
  console.log(failed.length ? '未通过：' + failed.map((item) => item.name).join(' / ') : '全部通过');
  process.exit(failed.length ? 1 : 0);
}

main().catch((error) => {
  console.error('ERR', error && error.message ? error.message : error);
  process.exit(1);
});