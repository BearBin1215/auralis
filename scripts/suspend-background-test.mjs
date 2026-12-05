// suspend 策略下的后台能力回归（dev 或 release 的 CDP 页面都可跑）。
//
// 覆盖：
//   1. 挂起后「按时间」的定时关闭仍会到点暂停（渲染层 JS 已冻结）；
//   2. 挂起时歌词窗的「下一首」仍由 Rust 接管（control-back 不再发给冻结界面）；
//   3. 挂起时主窗口仍在（不是销毁），恢复后界面能继续接上。
//
// 前置：config.json 的 `set.backgroundMode` 必须是 `suspend`；应用以
//       WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333 启动。
// 用法：node scripts/suspend-background-test.mjs
const CDP_PORT = Number(process.env.CDP_PORT || 9333);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const results = [];
function check(name, ok, detail) {
  results.push({ name, ok: !!ok });
  console.log(
    `${ok ? 'PASS' : 'FAIL'}  ${name}${detail === undefined ? '' : '  ' + JSON.stringify(detail).slice(0, 280)}`
  );
}

const isMain = (url) =>
  (url.includes('127.0.0.1:1420') || url.includes('tauri.localhost')) && !url.includes('#/lyric');
const isLyric = (url) => url.includes('#/lyric');

async function listTargets() {
  try {
    return await fetch(`http://127.0.0.1:${CDP_PORT}/json`).then((response) => response.json());
  } catch {
    return [];
  }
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
  const invokeChannel = (channel, ...args) =>
    ev(
      `window.__TAURI_INTERNALS__.invoke('ipc_invoke', { channel: ${JSON.stringify(channel)}, args: ${JSON.stringify(args)} })`
    );
  const invoke = (command, args) =>
    ev(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args || {})})`);
  return { ev, ipc, invokeChannel, invoke, close: () => ws.close() };
}

async function attach(predicate, tries = 80) {
  for (let i = 0; i < tries; i += 1) {
    const targets = (await listTargets()).filter(
      (item) => item.type === 'page' && predicate(String(item.url))
    );
    for (const target of targets) {
      try {
        return await connect(target);
      } catch {
        // 已失效的残留 target：跳过。
      }
    }
    await sleep(500);
  }
  return null;
}

async function waitUntil(fn, timeoutMs, intervalMs = 400) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await fn()) return true;
    await sleep(intervalMs);
  }
  return false;
}

async function waitRendererAvailable(lyric, expected) {
  return waitUntil(async () => {
    try {
      const state = await lyric.invokeChannel('lyric:state');
      return !!state && state.rendererAvailable === expected;
    } catch {
      return false;
    }
  }, 20000);
}

async function main() {
  const main = await attach(isMain);
  if (!main) throw new Error('主窗口页面没找到');

  const apiPort = await main.ev(
    `(() => { const set = window.electron.ipcRenderer.sendSync('get-store-value', 'set'); return set && set.musicApiPort; })()`
  );

  await main.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    pinia._s.get('sleepTimer').clearSleepTimer();
    return true;
  })()`);

  const songs = await main.ev(`(async () => {
    const api = 'http://127.0.0.1:${apiPort}';
    const search = await fetch(api + '/search?keywords=' + encodeURIComponent('周杰伦') + '&type=1&limit=20').then(r => r.json());
    const list = (search.result && search.result.songs) || [];
    const picked = [];
    for (const song of list) {
      if (picked.length >= 2) break;
      const urlRes = await fetch(api + '/song/url/v1?id=' + song.id + '&level=standard').then(r => r.json()).catch(() => null);
      if (!(urlRes && urlRes.data && urlRes.data[0] && urlRes.data[0].url)) continue;
      picked.push(song);
    }
    return picked;
  })()`);
  if (!songs || songs.length < 2) throw new Error('没找到可用测试歌曲');
  const [songA, songB] = songs;

  const started = await main.ev(`(async () => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const player = pinia._s.get('playerCore');
    const playlist = pinia._s.get('playlist');
    playlist.setPlayList(${JSON.stringify(songs)}, true);
    const ok = await player.handlePlayMusic({ ...${JSON.stringify(songA)}, isFirstPlay: true });
    await new Promise(r => setTimeout(r, 2500));
    return {
      ok, playing: player.play,
      url: player.playMusic && player.playMusic.playMusicUrl
    };
  })()`);
  check('主界面正常播放', started && started.playing === true && !!started.url, started);
  if (!started || !started.url) throw new Error('播放失败');

  await main.ipc('open-lyric');
  const lyric = await attach(isLyric);
  if (!lyric) throw new Error('歌词窗没起来');
  await sleep(1200);

  /* ---------- 1. 挂起 + 按时间定时关闭 ---------- */
  const timerSet = await main.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const timer = pinia._s.get('sleepTimer');
    timer.setSleepTimerByTime(0.06); // 3.6 秒
    return { ...timer.sleepTimer };
  })()`);
  check('定时关闭已设置（约 3.6 秒）', timerSet && timerSet.type === 'time', timerSet);

  await main.ipc('mini-tray');
  const suspended = await waitRendererAvailable(lyric, false);
  const mainStillThere = (await listTargets()).some(
    (item) => item.type === 'page' && isMain(String(item.url))
  );
  check('主窗口被挂起（渲染层不可用）', suspended);
  check('suspend 下主窗口仍保留（不是销毁）', mainStillThere);

  const pausedByTimer = await waitUntil(async () => {
    const status = await lyric.invoke('audio_status');
    return status && status.paused === true;
  }, 12000);
  check('挂起时定时关闭仍到点暂停', pausedByTimer);

  await lyric.ipc('restore-window');
  check('恢复后渲染层重新可用', await waitRendererAvailable(lyric, true));
  const main2 = await attach(isMain);
  if (!main2) throw new Error('挂起恢复后主窗口没找回来');
  await sleep(1500);
  await main2.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    pinia._s.get('sleepTimer').clearSleepTimer();
    return true;
  })()`);

  /* ---------- 2. 挂起时「下一首」由 Rust 接管 ---------- */
  const prepared = await main2.ev(`(async () => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const player = pinia._s.get('playerCore');
    const playlist = pinia._s.get('playlist');
    const songA = ${JSON.stringify(songA)};
    const custom = {
      id: 'suspend-next-1',
      name: '挂起切歌测试曲',
      picUrl: '',
      ar: [{ name: '测试歌手' }],
      al: { name: '' },
      source: 'kuwo',
      dt: 240000,
      playMusicUrl: ${JSON.stringify(started.url)},
      expiredAt: Date.now() + 10 * 60 * 1000
    };
    playlist.playMode = 3;
    playlist.setPlayList([songA, custom], true);
    const ok = await player.handlePlayMusic({ ...songA, isFirstPlay: true });
    await new Promise(r => setTimeout(r, 2000));
    return { ok, playing: player.play };
  })()`);
  check('挂起切歌场景已就绪', prepared && prepared.playing === true, prepared);

  await main2.ipc('mini-tray');
  check('再次挂起', await waitRendererAvailable(lyric, false));

  await lyric.ipc('control-back', 'next');
  const switched = await waitUntil(async () => {
    const state = await lyric.invokeChannel('lyric:state');
    const status = await lyric.invoke('audio_status');
    return (
      !!state &&
      state.song &&
      String(state.song.id) === 'suspend-next-1' &&
      status &&
      status.playing === true
    );
  }, 15000);
  const afterSwitch = await lyric.invokeChannel('lyric:state');
  check('挂起时歌词窗「下一首」真的切了歌', switched, afterSwitch && afterSwitch.song);
  void songB;

  await lyric.ipc('restore-window');
  check('第二次恢复渲染层可用', await waitRendererAvailable(lyric, true));

  lyric.close();
  main2.close();
  const failed = results.filter((item) => !item.ok);
  console.log(`\n通过 ${results.length - failed.length}/${results.length}`);
  console.log(failed.length ? '未通过：' + failed.map((item) => item.name).join(' / ') : '全部通过');
  process.exit(failed.length ? 1 : 0);
}

main().catch((error) => {
  console.error('ERR', error && error.message ? error.message : error);
  process.exit(1);
});