// 后台能力回归测试（dev + CDP）。
//
// 覆盖：
//   1. 定时关闭（按时间）：设 3 秒后关到托盘（界面销毁），到点内核应暂停；
//   2. 迷你模式：迷你状态下关到托盘，重开后迷你按钮应仍可用（标志没有被卡死）；
//   3. 后台收藏：界面不在时切「收藏」，重开后本地收藏列表应合并这次变更；
//   4. 后台切歌：外挂/自定义曲目靠镜像地址、网易云曲目靠重新取址；连点两次下一首后
//      「按歌曲数」定时应暂停；后台切到的歌应在重开后补进听歌历史。
//
// 前置：应用以 WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333 启动，
//       后台策略保持默认 destroy。
// 用法：node scripts/background-fixes-test.mjs
const CDP_PORT = Number(process.env.CDP_PORT || 9333);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const results = [];
function check(name, ok, detail) {
  results.push({ name, ok: !!ok });
  console.log(
    `${ok ? 'PASS' : 'FAIL'}  ${name}${detail === undefined ? '' : '  ' + JSON.stringify(detail).slice(0, 300)}`
  );
}

async function listTargets() {
  try {
    return await fetch(`http://127.0.0.1:${CDP_PORT}/json`).then((response) => response.json());
  } catch {
    return [];
  }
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
        // 已销毁窗口的残留 target：跳过，等真正的页面。
      }
    }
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
  const invokeChannel = (channel, ...args) =>
    ev(
      `window.__TAURI_INTERNALS__.invoke('ipc_invoke', { channel: ${JSON.stringify(channel)}, args: ${JSON.stringify(args)} })`
    );
  const invoke = (command, args) =>
    ev(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args || {})})`);
  return { ev, ipc, invokeChannel, invoke, send, close: () => ws.close(), url: target.url };
}

const isMain = (url) =>
  (url.includes('127.0.0.1:1420') || url.includes('tauri.localhost')) && !url.includes('#/lyric');
const isLyric = (url) => url.includes('#/lyric');

async function waitUntil(fn, timeoutMs, intervalMs = 400) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await fn()) return true;
    await sleep(intervalMs);
  }
  return false;
}

async function waitMainGone() {
  return waitUntil(
    async () => !(await listTargets()).some((item) => isMain(String(item.url))),
    15000
  );
}

async function main() {
  const main = await attach(isMain);
  if (!main) throw new Error('主窗口页面没找到（127.0.0.1:1420）');

  const apiPort = await main.ev(
    `(() => { const set = window.electron.ipcRenderer.sendSync('get-store-value', 'set'); return set && set.musicApiPort; })()`
  );

  // 上一轮测试可能留下持久化的定时关闭，先清掉，避免影响本轮。
  await main.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    pinia._s.get('sleepTimer').clearSleepTimer();
    return true;
  })()`);

  // 选两首能播、有歌词的网易云歌曲（和歌词回归测试同一套筛选）。
  const songs = await main.ev(`(async () => {
    const api = 'http://127.0.0.1:${apiPort}';
    const search = await fetch(api + '/search?keywords=' + encodeURIComponent('周杰伦') + '&type=1&limit=20').then(r => r.json());
    const list = (search.result && search.result.songs) || [];
    const picked = [];
    for (const song of list) {
      if (picked.length >= 2) break;
      const urlRes = await fetch(api + '/song/url/v1?id=' + song.id + '&level=standard').then(r => r.json()).catch(() => null);
      if (!(urlRes && urlRes.data && urlRes.data[0] && urlRes.data[0].url)) continue;
      const lyric = await fetch(api + '/lyric/new?id=' + song.id).then(r => r.json()).catch(() => null);
      if (!(lyric && ((lyric.lrc && lyric.lrc.lyric) || (lyric.yrc && lyric.yrc.lyric)))) continue;
      picked.push(song);
    }
    return picked;
  })()`);
  if (!songs || songs.length < 2) throw new Error('没找到可用的测试歌曲');
  const [songA, songC] = songs;
  console.log('测试歌曲:', songA.id, songA.name, '/', songC.id, songC.name);

  // 先正常播第一首，并打开歌词窗（主界面销毁后用它继续发 IPC）。
  const started = await main.ev(`(async () => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const player = pinia._s.get('playerCore');
    const playlist = pinia._s.get('playlist');
    playlist.setPlayList(${JSON.stringify(songs)}, true);
    const ok = await player.handlePlayMusic({ ...${JSON.stringify(songA)}, isFirstPlay: true });
    await new Promise(r => setTimeout(r, 3000));
    return {
      ok, playing: player.play, name: player.playMusic && player.playMusic.name,
      id: player.playMusic && player.playMusic.id,
      url: player.playMusic && player.playMusic.playMusicUrl,
      expiredAt: player.playMusic && player.playMusic.expiredAt
    };
  })()`);
  check('主界面正常播放第一首', started && started.playing === true, started);
  if (!started || !started.url) throw new Error('第一首没有播放地址，后续无法验证');

  await main.ipc('open-lyric');
  let lyric = await attach(isLyric);
  if (!lyric) throw new Error('歌词窗没起来');
  await sleep(1500);

  /* ---------------- 1. 定时关闭（按时间） ---------------- */
  const timerSet = await main.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const timer = pinia._s.get('sleepTimer');
    timer.setSleepTimerByTime(0.05); // 3 秒
    return { ...timer.sleepTimer };
  })()`);
  check('定时关闭已设置（3 秒）', !!timerSet && timerSet.type === 'time', timerSet);

  await main.ipc('mini-tray');
  check('主界面已销毁（定时关闭场景）', await waitMainGone());
  main.close();

  const pausedByTimer = await waitUntil(async () => {
    const status = await lyric.invoke('audio_status');
    return status && status.paused === true;
  }, 12000);
  const timerStatus = await lyric.invoke('audio_status');
  check('后台到点后内核已暂停', pausedByTimer, {
    playing: timerStatus.playing,
    paused: timerStatus.paused,
    pos: timerStatus.positionSecs
  });

  // 恢复界面，清掉这个已经触发的定时器（避免影响后面的场景）。
  await lyric.ipc('restore-window');
  let main2 = await attach(isMain);
  if (!main2) throw new Error('定时关闭场景后主窗口没恢复');
  await sleep(4000);
  await main2.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    pinia._s.get('sleepTimer').clearSleepTimer();
    return true;
  })()`);

  /* ---------------- 2. 迷你模式 ---------------- */
  await main2.ev(
    `window.__TAURI_INTERNALS__.invoke('ipc_send', { channel: 'mini-window', args: [] })`
  );
  const miniEntered = await waitUntil(
    async () =>
      (await main2.ev('location.hash')) === '#/mini' ||
      (await main2.ev(`(() => {
        const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
        return pinia._s.get('settings').isMiniMode === true;
      })()`)),
    8000
  );
  check('可以进入迷你模式', miniEntered);

  await main2.ipc('mini-tray');
  check('迷你模式下已销毁界面', await waitMainGone());
  main2.close();

  // 从歌词窗把主窗口叫回来（会走 create_main_window，清掉陈旧的 mini_mode）。
  await lyric.ipc('restore-window');
  const main3 = await attach(isMain);
  if (!main3) throw new Error('迷你模式场景后主窗口没恢复');
  await waitUntil(async () => {
    const mini = await main3.ev(`(() => {
      const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
      return pinia._s.get('settings').isMiniMode;
    })()`);
    return mini === false;
  }, 8000);
  await sleep(1000);
  const restoredMiniFlag = await main3.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    return { mini: pinia._s.get('settings').isMiniMode, hash: location.hash };
  })()`);
  check(
    '重建后不是卡在迷你状态',
    restoredMiniFlag && restoredMiniFlag.mini === false,
    restoredMiniFlag
  );

  await main3.ev(
    `window.__TAURI_INTERNALS__.invoke('ipc_send', { channel: 'mini-window', args: [] })`
  );
  const miniAgain = await waitUntil(
    async () =>
      (await main3.ev('location.hash')) === '#/mini' ||
      (await main3.ev(`(() => {
        const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
        return pinia._s.get('settings').isMiniMode === true;
      })()`)),
    8000
  );
  check('重建后迷你按钮仍然可用', miniAgain);
  await main3.ev(
    `window.__TAURI_INTERNALS__.invoke('ipc_send', { channel: 'restore-window', args: [] })`
  );
  await sleep(1500);

  /* ---------------- 3+4. 后台收藏 / 切歌 / 历史 ---------------- */
  // 重新播第一首（上一轮定时关闭把它暂停了）。
  const replay = await main3.ev(`(async () => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const player = pinia._s.get('playerCore');
    const playlist = pinia._s.get('playlist');
    const songA = ${JSON.stringify(songA)};
    const songC = ${JSON.stringify(songC)};
    const custom = {
      id: 'custom-test-1',
      name: '后台镜像地址测试曲',
      picUrl: '',
      ar: [{ name: '测试歌手' }],
      al: { name: '' },
      source: 'kuwo',
      dt: 240000,
      // 镜像地址：模拟「自定义 API / 外挂直链已经解析过」的曲目。
      playMusicUrl: ${JSON.stringify(started.url)},
      expiredAt: Date.now() + 10 * 60 * 1000
    };
    playlist.setPlayList([songA, custom, songC], true);
    // 用「心动/随机推进」模式（3）避免顺序模式播到最后一首自动停，才能验证是定时器停的。
    playlist.playMode = 3;
    const ok = await player.handlePlayMusic({ ...songA, isFirstPlay: true });
    await new Promise(r => setTimeout(r, 2500));
    const timer = pinia._s.get('sleepTimer');
    await timer.setSleepTimerBySongs(2);
    const fav = pinia._s.get('favorite');
    return {
      ok,
      playing: player.play,
      song: player.playMusic && player.playMusic.id,
      favorites: fav.favoriteList.map(String),
      timer: { ...timer.sleepTimer }
    };
  })()`);
  check(
    '恢复播放并设置「两首后关闭」',
    replay && replay.playing === true && replay.timer && replay.timer.type === 'songs',
    replay
  );
  if (!replay || replay.playing !== true) throw new Error('恢复播放失败，后台场景无法验证');

  const favoriteWas = replay.favorites.includes(String(songA.id));

  await main3.ipc('mini-tray');
  check('主界面已销毁（后台收藏/切歌场景）', await waitMainGone());
  main3.close();

  // 后台收藏：托盘菜单/快捷键走的就是 debug-dispatch 同一条路径。
  await lyric.ipc('debug-dispatch', 'toggleFavorite');
  await sleep(1200);

  // 下一首：外挂曲目（镜像地址）。
  await lyric.ipc('control-back', 'next');
  const reachedCustom = await waitUntil(async () => {
    const state = await lyric.invokeChannel('lyric:state');
    return state && state.song && String(state.song.id) === 'custom-test-1';
  }, 15000);
  const customState = await lyric.invokeChannel('lyric:state');
  check('后台切到外挂曲目（镜像地址可用）', reachedCustom, customState && customState.song);

  // 再下一首：网易云曲目，随后「两首后关闭」应暂停。
  await lyric.ipc('control-back', 'next');
  const reachedNetease = await waitUntil(async () => {
    const state = await lyric.invokeChannel('lyric:state');
    return state && state.song && String(state.song.id) === String(songC.id);
  }, 20000);
  const pausedAfterSongs = await waitUntil(async () => {
    const status = await lyric.invoke('audio_status');
    return status && status.paused === true;
  }, 10000);
  const finalStatus = await lyric.invoke('audio_status');
  check('后台切到网易云曲目', reachedNetease);
  check('「两首后关闭」在后台生效（内核暂停）', pausedAfterSongs, {
    playing: finalStatus.playing,
    paused: finalStatus.paused,
    pos: finalStatus.positionSecs
  });

  // 恢复界面：收藏变更、听歌历史应被合并回来。
  await lyric.ipc('restore-window');
  const main4 = await attach(isMain);
  if (!main4) throw new Error('后台场景后主窗口没恢复');
  await sleep(5000);

  const merged = await main4.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const fav = pinia._s.get('favorite');
    const history = pinia._s.get('playHistory');
    return {
      favorites: fav.favoriteList.map(String),
      history: history.musicHistory.map((item) => String(item.id))
    };
  })()`);
  check(
    '后台收藏变更已合并回界面',
    merged.favorites.includes(String(songA.id)) !== favoriteWas,
    { before: favoriteWas, after: merged.favorites }
  );
  check(
    '后台切到的歌已补进听歌历史',
    merged.history.includes('custom-test-1') && merged.history.includes(String(songC.id)),
    merged.history.slice(0, 6)
  );

  // 清掉本轮留下的定时状态，别影响下一次手动验证。
  await main4.ev(`(() => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    pinia._s.get('sleepTimer').clearSleepTimer();
    return true;
  })()`);

  main4.close();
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