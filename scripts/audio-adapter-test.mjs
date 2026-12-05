// 渲染层音频适配层联调脚本（排障用）。
//
// 用途：应用以 --remote-debugging-port=9333 启动后，通过 CDP 在真实页面里
// 直接加载 audioService 模块，跑一遍「播放 → 进度 → seek → 暂停 → 恢复 → EQ → 停止」，
// 验证渲染层与 Rust 内核的契约（命令名、事件、位置插值）没有对不上。
//
// 用法：
//   $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS='--remote-debugging-port=9333'
//   pnpm tauri dev
//   node scripts/audio-adapter-test.mjs
//
// 参数环境变量：CDP_PORT（默认 9333）、AMP_API_PORT（默认 30488）。

const CDP_PORT = Number(process.env.CDP_PORT || 9333);
const API_PORT = Number(process.env.AMP_API_PORT || 30488);

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function findPage() {
  for (let i = 0; i < 90; i += 1) {
    try {
      const res = await fetch(`http://127.0.0.1:${CDP_PORT}/json`);
      const list = await res.json();
      const page = list.find(
        (t) => t.type === 'page' && String(t.url).includes('127.0.0.1:1420')
      );
      if (page) return page;
    } catch {
      // 端口还没起来
    }
    await sleep(1000);
  }
  throw new Error(`没找到可调试页面（CDP ${CDP_PORT}）`);
}

function connect(wsUrl) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(wsUrl);
    let nextId = 0;
    const pending = new Map();
    ws.onopen = () =>
      resolve({
        send(method, params) {
          const id = (nextId += 1);
          ws.send(JSON.stringify({ id, method, params }));
          return new Promise((res, rej) => pending.set(id, { res, rej }));
        },
        close() {
          ws.close();
        }
      });
    ws.onmessage = (event) => {
      const message = JSON.parse(event.data);
      if (message.id && pending.has(message.id)) {
        const slot = pending.get(message.id);
        pending.delete(message.id);
        if (message.error) slot.rej(new Error(JSON.stringify(message.error)));
        else slot.res(message.result);
      }
    };
    ws.onerror = () => reject(new Error('CDP WebSocket 连接失败'));
  });
}

async function evaluate(cdp, expression) {
  const result = await cdp.send('Runtime.evaluate', {
    expression,
    awaitPromise: true,
    returnByValue: true
  });
  if (result.exceptionDetails) {
    const detail =
      result.exceptionDetails.exception?.description || result.exceptionDetails.text;
    throw new Error(`页面执行报错: ${detail}`);
  }
  return result.result.value;
}

async function pickSongUrl() {
  const search = await fetch(
    `http://127.0.0.1:${API_PORT}/search?keywords=${encodeURIComponent('周杰伦')}&limit=1`
  ).then((r) => r.json());
  const id = search?.result?.songs?.[0]?.id ?? search?.songs?.[0]?.id;
  if (!id) throw new Error('搜索没取到歌曲');
  const urlRes = await fetch(
    `http://127.0.0.1:${API_PORT}/song/url/v1?id=${id}&level=exhigh`
  ).then((r) => r.json());
  const url = urlRes?.data?.[0]?.url;
  if (!url) throw new Error('没取到播放地址');
  return { id, url };
}

function report(name, ok, detail) {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}  ${detail ?? ''}`);
  if (!ok) process.exitCode = 1;
}

async function main() {
  const page = await findPage();
  const cdp = await connect(page.webSocketDebuggerUrl);
  await cdp.send('Runtime.enable', {});

  const { id, url } = await pickSongUrl();
  console.log(`曲目 id=${id}`);

  // 1. 在页面里拿到真实模块实例（与 app 用的是同一个单例）
  await evaluate(
    cdp,
    `(async () => {
      const mod = await import('/services/audioService.ts');
      window.__ampAudio = mod.audioService;
      return true;
    })()`
  );

  // 2. 播放
  const playResult = await evaluate(
    cdp,
    `(async () => {
      const svc = window.__ampAudio;
      const track = {
        id: ${id},
        name: '内核联调曲目',
        picUrl: '',
        ar: [{ name: '测试' }],
        al: { name: '测试' },
        source: 'netease'
      };
      try {
        const sound = await svc.play(${JSON.stringify(url)}, track, true, 0, null);
        return { ok: true, duration: sound.duration(), state: sound.state() };
      } catch (err) {
        return { ok: false, error: String(err) };
      }
    })()`
  );
  report('audioService.play 成功', playResult.ok, JSON.stringify(playResult));
  if (!playResult.ok) {
    cdp.close();
    return;
  }

  // 3. 进度应推进
  await sleep(3000);
  const p1 = await evaluate(
    cdp,
    `(() => { const s = window.__ampAudio; const snd = s.getCurrentSound();
      return { pos: snd ? snd.seek() : -1, dur: snd ? snd.duration() : -1, playing: s.isActuallyPlaying() }; })()`
  );
  await sleep(2000);
  const p2 = await evaluate(
    cdp,
    `(() => { const s = window.__ampAudio; const snd = s.getCurrentSound();
      return { pos: snd ? snd.seek() : -1, dur: snd ? snd.duration() : -1, playing: s.isActuallyPlaying() }; })()`
  );
  const advanced = p2.pos - p1.pos;
  report(
    '进度推进',
    p1.playing && advanced > 1.4 && advanced < 3.2,
    `2s 内推进 ${advanced.toFixed(2)}s（dur=${p2.dur.toFixed(1)}s, playing=${p2.playing}）`
  );

  // 4. seek
  await evaluate(cdp, `window.__ampAudio.seek(20)`);
  await sleep(1500);
  const seeked = await evaluate(
    cdp,
    `(() => { const snd = window.__ampAudio.getCurrentSound(); return snd ? snd.seek() : -1; })()`
  );
  report('seek 到 20s', seeked > 19.5 && seeked < 23.5, `实际 ${seeked.toFixed(2)}s`);

  // 5. 暂停后位置冻结
  await evaluate(cdp, `window.__ampAudio.pause()`);
  await sleep(1200);
  const paused1 = await evaluate(
    cdp,
    `(() => { const snd = window.__ampAudio.getCurrentSound(); return snd ? snd.seek() : -1; })()`
  );
  await sleep(1200);
  const paused2 = await evaluate(
    cdp,
    `(() => { const snd = window.__ampAudio.getCurrentSound(); return snd ? snd.seek() : -1; })()`
  );
  report(
    '暂停冻结位置',
    Math.abs(paused2 - paused1) < 0.25 && !(await evaluate(cdp, 'window.__ampAudio.isActuallyPlaying()')),
    `${paused1.toFixed(2)}s -> ${paused2.toFixed(2)}s`
  );

  // 6. 恢复
  await evaluate(cdp, `window.__ampAudio.getCurrentSound().play()`);
  await sleep(2000);
  const resumed = await evaluate(
    cdp,
    `(() => { const s = window.__ampAudio; const snd = s.getCurrentSound();
      return { pos: snd ? snd.seek() : -1, playing: s.isActuallyPlaying() }; })()`
  );
  report(
    '恢复播放',
    resumed.playing && resumed.pos > paused2 + 1.2,
    `位置 ${paused2.toFixed(2)}s -> ${resumed.pos.toFixed(2)}s`
  );

  // 7. EQ / 音量 / 速率下发后仍在播
  await evaluate(
    cdp,
    `(() => {
      const s = window.__ampAudio;
      s.setEQEnabled(true);
      s.setEQFrequencyGain('31', 6);
      s.setEQFrequencyGain('16000', -4);
      s.setVolume(0.35);
      s.setPlaybackRate(1);
      return true;
    })()`
  );
  await sleep(2000);
  const afterEq = await evaluate(
    cdp,
    `(() => { const s = window.__ampAudio; const snd = s.getCurrentSound();
      return { pos: snd ? snd.seek() : -1, playing: s.isActuallyPlaying() }; })()`
  );
  report(
    'EQ/音量下发后继续播放',
    afterEq.playing && afterEq.pos > resumed.pos + 1.2,
    `位置 ${resumed.pos.toFixed(2)}s -> ${afterEq.pos.toFixed(2)}s`
  );

  // 8. 设备列表（内核枚举）
  const devices = await evaluate(
    cdp,
    `window.__ampAudio.getAudioOutputDevices().then((result) => result?.devices.slice(0, 5))`
  );
  report(
    '设备枚举',
    Array.isArray(devices) && devices.length > 0,
    JSON.stringify(devices).slice(0, 200)
  );

  // 9. 停止
  await evaluate(cdp, `window.__ampAudio.stop()`);
  await sleep(800);
  const stopped = await evaluate(
    cdp,
    `({ sound: window.__ampAudio.getCurrentSound(), playing: window.__ampAudio.isActuallyPlaying() })`
  );
  report('停止后清空', stopped.sound === null && stopped.playing === false, JSON.stringify(stopped));

  cdp.close();
  console.log(process.exitCode ? '联调失败' : '联调通过');
}

main().catch((err) => {
  console.error('联调脚本异常:', err);
  process.exit(1);
});
