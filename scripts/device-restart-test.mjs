// 验证「后台重建输出流」不会打断播放（release/dev 都可跑）。
//
// 走排障通道 `debug-restart-output`（需要 AURALIS_DEBUG_IPC=1），
// 与内核设备恢复共用输出流重建逻辑。
//
// 前置：应用以 WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333 启动，
//       后台策略保持 destroy。
// 用法：node scripts/device-restart-test.mjs
const CDP_PORT = Number(process.env.CDP_PORT || 9333);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const results = [];
function check(name, ok, detail) {
  results.push({ name, ok: !!ok });
  console.log(
    `${ok ? 'PASS' : 'FAIL'}  ${name}${detail === undefined ? '' : '  ' + JSON.stringify(detail).slice(0, 260)}`
  );
}

const isMain = (url) =>
  (url.includes('127.0.0.1:1420') || url.includes('tauri.localhost')) && !url.includes('#/lyric');
const isLyric = (url) => url.includes('#/lyric');

const listTargets = () =>
  fetch(`http://127.0.0.1:${CDP_PORT}/json`)
    .then((response) => response.json())
    .catch(() => []);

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
  const ev = async (expression) => {
    const id = (nextId += 1);
    const result = await new Promise((resolve) => {
      pending.set(id, { resolve });
      ws.send(
        JSON.stringify({
          id,
          method: 'Runtime.evaluate',
          params: { expression, awaitPromise: true, returnByValue: true }
        })
      );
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
      `window.__TAURI_INTERNALS__.invoke('${String(target.url).includes('#/lyric') ? 'lyric_send' : 'ipc_send'}', { channel: ${JSON.stringify(channel)}, args: ${JSON.stringify(args)} })`
    );
  const invokeChannel = (channel, ...args) =>
    ev(
      `window.__TAURI_INTERNALS__.invoke('${String(target.url).includes('#/lyric') ? 'lyric_invoke' : 'ipc_invoke'}', { channel: ${JSON.stringify(channel)}, args: ${JSON.stringify(args)} })`
    );
  const invoke = (command, args) =>
    ev(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args || {})})`);
  return { ev, ipc, invokeChannel, invoke, close: () => ws.close() };
}

async function attach(predicate, tries = 60) {
  for (let i = 0; i < tries; i += 1) {
    const targets = (await listTargets()).filter(
      (item) => item.type === 'page' && predicate(String(item.url))
    );
    for (const target of targets) {
      try {
        return await connect(target);
      } catch {
        // 失效 target：跳过。
      }
    }
    await sleep(500);
  }
  return null;
}

async function main() {
  const main = await attach(isMain);
  if (!main) throw new Error('主窗口页面没找到');

  const prepared = await main.ev(`(async () => {
    const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const player = pinia._s.get('playerCore');
    pinia._s.get('sleepTimer').clearSleepTimer();
    if (!player.playMusic || !player.playMusic.id || !player.play) {
      const song = {
        id: 509781655, name: '想你就写信 (Live)', picUrl: '',
        ar: [{ name: '周杰伦' }], al: { name: '' }, source: 'netease', dt: 240000
      };
      await player.handlePlayMusic({ ...song, isFirstPlay: true });
    }
    if (!player.play) {
      await player.setPlay({ ...player.playMusic });
    }
    await new Promise(r => setTimeout(r, 2500));
    return { playing: player.play, song: String(player.playMusic && player.playMusic.id) };
  })()`);
  check('播放已就绪', prepared && prepared.playing === true, prepared);
  if (!prepared || prepared.playing !== true) throw new Error('无法开始播放');

  let lyric = await attach(isLyric);
  if (!lyric) {
    await main.ipc('open-lyric');
    lyric = await attach(isLyric);
  }
  if (!lyric) throw new Error('歌词窗没起来');
  await sleep(1000);

  await main.ipc('mini-tray');
  const gone = await (async () => {
    const deadline = Date.now() + 15000;
    while (Date.now() < deadline) {
      if (!(await listTargets()).some((item) => isMain(String(item.url)))) return true;
      await sleep(500);
    }
    return false;
  })();
  check('主界面已销毁（后台）', gone);
  main.close();

  const before = await lyric.invoke('audio_status');
  const restart = await lyric.invokeChannel('debug-restart-output');
  await sleep(4000);
  const after = await lyric.invoke('audio_status');
  const state = await lyric.invokeChannel('lyric:state');

  check('debug 通道返回重建成功', restart && restart.ok === true, restart);
  check('重建后仍在播放同一首', after && after.playing === true && String(state && state.song && state.song.id) === String(prepared.song), {
    song: state && state.song && state.song.id,
    playing: after && after.playing
  });
  check('重建后从原位置续播（不是从头）', after && after.positionSecs >= before.positionSecs + 1, {
    before: before && before.positionSecs,
    after: after && after.positionSecs
  });

  await lyric.ipc('restore-window');
  await sleep(1200);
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
