// 在歌词窗口执行，覆盖实际组件的拖动事件及监听器清理。
// 用法：Get-Content -Raw scripts/lyric-drag-test.js | agent-browser --session <session> --cdp <port> eval --stdin
// 仅拦截拖动 IPC，不移动本机窗口；系统按键检查另用桌面输入验证。
(async () => {
  const root = document.querySelector('.lyric-window');
  if (!root || root.classList.contains('lyric_lock')) {
    throw new Error('请先打开并解锁桌面歌词');
  }
  const savedSettings = localStorage.getItem('lyricData');
  const ipc = window.electron.ipcRenderer;
  const originalSend = ipc.send;
  const calls = [];
  const results = [];
  const waitForMove = () => new Promise((resolve) => setTimeout(resolve, 20));
  const mouse = (target, type, buttons, x = 100, y = 100, button = 0) =>
    target.dispatchEvent(
      new MouseEvent(type, { bubbles: true, button, buttons, screenX: x, screenY: y })
    );
  const count = (channel) => calls.filter((call) => call.channel === channel).length;
  const check = (name, ok) => {
    results.push({ name, ok });
    if (!ok) throw new Error(name + ': ' + JSON.stringify(calls));
  };
  const start = () => mouse(root, 'mousedown', 1);
  const end = () => mouse(window, 'mouseup', 0);
  ipc.send = function (channel, ...args) {
    if (channel.startsWith('lyric-drag-')) {
      calls.push({ channel, args });
    } else {
      originalSend.call(this, channel, ...args);
    }
  };

  try {
    const paletteButton = document.querySelector('.theme-color-button');
    const panel = document.querySelector('.theme-color-panel');
    const click = (target) => {
      mouse(target, 'mousedown', 1);
      mouse(target, 'mouseup', 0);
      target.click();
    };
    if (getComputedStyle(panel).display === 'none') paletteButton.click();
    await waitForMove();
    click(panel.querySelector('.close-button'));
    await waitForMove();
    check(
      '调色盘关闭按钮生效且不启动拖动',
      getComputedStyle(panel).display === 'none' && count('lyric-drag-start') === 0
    );

    paletteButton.click();
    await waitForMove();
    const preset = panel.querySelectorAll('.color-dot')[1];
    click(preset);
    await waitForMove();
    check(
      '预设颜色生效并保存且不启动拖动',
      preset.classList.contains('active') &&
        JSON.parse(localStorage.lyricData).highlightColor === panel.querySelector('.color-input').value &&
        count('lyric-drag-start') === 0
    );
    click(panel.querySelector('.color-input'));
    check('颜色输入框不启动拖动', count('lyric-drag-start') === 0);
    click(panel.querySelector('.close-button'));
    calls.length = 0;

    start();
    await waitForMove();
    mouse(document, 'mousemove', 1, 120, 110);
    check('按住主键时发送位移', count('lyric-drag-move') === 1);
    // 不发送 mouseup，且紧接着移动，验证释放检查不受节流影响。
    mouse(document, 'mousemove', 0, 130, 120);
    check('漏掉释放事件也立即结束拖动', count('lyric-drag-end') === 1);
    await waitForMove();
    mouse(document, 'mousemove', 1, 150, 130);
    check('结束后移动不再发送位移', count('lyric-drag-move') === 1);

    calls.length = 0;
    start();
    end();
    await waitForMove();
    mouse(document, 'mousemove', 1, 160, 140);
    check('正常释放清除监听器', count('lyric-drag-end') === 1 && count('lyric-drag-move') === 0);

    calls.length = 0;
    start();
    start();
    await waitForMove();
    mouse(document, 'mousemove', 1, 170, 150);
    check(
      '再次按下先结束旧拖动且不叠加监听器',
      count('lyric-drag-start') === 2 && count('lyric-drag-end') === 1 && count('lyric-drag-move') === 1
    );
    end();

    calls.length = 0;
    start();
    window.dispatchEvent(new Event('blur'));
    await waitForMove();
    mouse(document, 'mousemove', 1, 180, 160);
    check('失焦结束拖动', count('lyric-drag-end') === 1 && count('lyric-drag-move') === 0);

    calls.length = 0;
    start();
    mouse(window, 'mouseup', 1, 100, 100, 2);
    await waitForMove();
    mouse(document, 'mousemove', 1, 190, 170);
    check(
      '释放其他鼠标键不打断仍按住主键的拖动',
      count('lyric-drag-end') === 0 && count('lyric-drag-move') === 1
    );
    end();

    calls.length = 0;
    start();
    document.querySelector('#app').__vue_app__.unmount();
    await waitForMove();
    mouse(document, 'mousemove', 1, 200, 180);
    check('卸载组件清除拖动状态与监听器', count('lyric-drag-end') === 1 && count('lyric-drag-move') === 0);
    return results;
  } finally {
    end();
    ipc.send = originalSend;
    if (savedSettings === null) localStorage.removeItem('lyricData');
    else localStorage.setItem('lyricData', savedSettings);
    // 卸载仅用于检查清理逻辑，执行完恢复歌词页面。
    setTimeout(() => location.reload(), 1000);
  }
})();
