/*
 * AMP Tauri 预加载兼容层
 *
 * 由 Rust 在页面脚本之前注入（WebviewWindowBuilder::initialization_script）。
 * 目标：让上游 AlgerMusicPlayer 的渲染层代码在不改动调用点的前提下跑在 Tauri 里。
 *
 * 约定：
 *  - window.__AMP_BOOTSTRAP__ 由 Rust 注入，含 set/shortcuts/ports/version 等。
 *  - 所有 Electron IPC 通道名保持不变，统一转成 Tauri 命令/事件：
 *      ipcRenderer.send(channel, ...args)  -> invoke('ipc_send', { channel, args })
 *      ipcRenderer.invoke(channel, ...args) -> invoke('ipc_invoke', { channel, args })
 *      ipcRenderer.on(channel, cb)         -> listen(`ipc:${channel}`, cb)
 *  - sendSync 没有对应物，从启动配置的内存镜像同步返回。
 */
(function () {
  'use strict';

  if (window.__AMP_SHIM__) return;

  const boot = window.__AMP_BOOTSTRAP__ || {};
  const T = window.__TAURI_INTERNALS__;
  const hasTauri = !!(T && typeof T.invoke === 'function');
  const currentWindowLabel =
    (T && T.metadata && T.metadata.currentWindow && T.metadata.currentWindow.label) || 'main';

  // 下面会把 console.error 换成「同时上报 Rust」的版本；先留一份原生的，
  // 给 shim 自己的 IPC 失败日志用，避免日志→上报→失败→再打日志的死循环。
  const nativeConsoleError = console.error.bind(console);

  /* ------------------------------------------------------------------ */
  /* 错误脱敏                                                            */
  /* ------------------------------------------------------------------ */

  // 上游把 axios 错误整对象交给 console.error，里面带着 config.params.cookie
  //（即 MUSIC_U）与 URL query。任何要进控制台、日志文件或抛给页面的错误文本，
  // 都先过一遍这里，避免把登录凭据带出去。
  const SECRET_PATTERN =
    /((?:MUSIC_U|__csrf|token|cookie|access_token|api[_-]?key)\s*[=:]\s*)([^&"'\s]{4,})/gi;

  function redact(value) {
    if (value === null || value === undefined) return value;
    let text;
    if (typeof value === 'string') {
      text = value;
    } else {
      try {
        text = JSON.stringify(value);
      } catch (_) {
        text = String(value);
      }
    }
    return String(text)
      .replace(SECRET_PATTERN, '$1<redacted>')
      .replace(/([?&][^=&\s]+=)[^&\s"']{8,}/g, '$1<redacted>');
  }

  /** 把错误压成一行可读文本（已脱敏），日志与抛出的 Error 共用。 */
  function describeError(err) {
    if (err === null || err === undefined) return '未知错误';
    let raw = err;
    if (typeof err === 'object') {
      raw = err.message || err.error || err.cause || err;
      if (raw !== null && typeof raw === 'object') {
        try {
          raw = JSON.stringify(raw);
        } catch (_) {
          raw = String(raw);
        }
      }
    }
    return String(redact(raw === undefined || raw === null ? String(err) : raw)).slice(0, 500);
  }

  /* ------------------------------------------------------------------ */
  /* 基础调用                                                            */
  /* ------------------------------------------------------------------ */

  /** 原始 Tauri invoke：不吞错，由调用方决定怎么处理。 */
  function rawInvoke(cmd, args) {
    if (!hasTauri) return Promise.resolve(null);
    return T.invoke(cmd, args === undefined ? {} : args);
  }

  /**
   * 内部基础调用（事件注册 / shim 自检上报等）：失败只记日志、返回 null。
   * 这些调用没有业务方在等结果，抛出去只会变成一堆 unhandledrejection。
   */
  function invoke(cmd, args) {
    if (!hasTauri) return Promise.resolve(null);
    return rawInvoke(cmd, args).catch((err) => {
      nativeConsoleError('[amp-shim] invoke 失败:', cmd, describeError(err));
      return null;
    });
  }

  /**
   * ipcRenderer.send 的替代。Electron 里 send 没有返回值，调用方不可能兜底，
   * 所以失败只记一条脱敏日志（至少不要静默吞掉）。
   */
  function send(channel, ...args) {
    if (!hasTauri) return;
    rawInvoke('ipc_send', { channel: channel, args: args }).catch((err) => {
      nativeConsoleError('[amp-shim] send 失败:', channel, describeError(err));
    });
  }

  /**
   * ipcRenderer.invoke 的替代。失败必须 reject：上游大量
   * `try { await invoke() } catch` 的兜底逻辑只有真收到错误才会生效，
   * 以前失败返回 null 让这些 catch 全成了死代码。
   */
  function invokeChannel(channel, ...args) {
    if (!hasTauri) return Promise.resolve(null);
    return rawInvoke('ipc_invoke', { channel: channel, args: args }).catch((err) => {
      const message = describeError(err);
      // 留一条脱敏日志方便排障，再把错误抛给业务方。
      console.warn('[amp-shim] 通道调用失败:', channel, message);
      throw new Error('[amp-shim] ' + channel + ': ' + message);
    });
  }

  /* ------------------------------------------------------------------ */
  /* 事件：Electron ipcRenderer.on -> Tauri 事件 `ipc:<channel>`         */
  /* ------------------------------------------------------------------ */

  const channelListeners = new Map(); // channel -> Set<callback>
  const channelRegistrations = new Map(); // channel -> pending or active registration

  function disposeRegistration(channel, registration) {
    registration.cancelled = true;
    if (channelRegistrations.get(channel) === registration) channelRegistrations.delete(channel);
    if (registration.eventId !== undefined) {
      window.__TAURI_EVENT_PLUGIN_INTERNALS__?.unregisterListener('ipc:' + channel, registration.eventId);
      void invoke('plugin:event|unlisten', { event: 'ipc:' + channel, eventId: registration.eventId });
    }
    T.unregisterCallback?.(registration.handlerId);
  }

  function ensureEventChannel(channel) {
    if (!hasTauri || channelRegistrations.has(channel)) return;
    const registration = { cancelled: false };
    channelRegistrations.set(channel, registration);
    let handlerId = null;
    try {
      handlerId = T.transformCallback(function (evt) {
        if (registration.cancelled) return;
        const payload = evt && Object.prototype.hasOwnProperty.call(evt, 'payload') ? evt.payload : evt;
        const set = channelListeners.get(channel);
        if (!set) return;
        set.forEach((cb) => {
          try {
            // Electron 的监听器签名是 (event, ...args)，上游代码普遍写成 (_, value)，
            // 所以这里补一个空事件对象再传 payload。
            cb({}, payload);
          } catch (err) {
            console.error('[amp-shim] listener error:', channel, err);
          }
        });
      }, false);
    } catch (err) {
      channelRegistrations.delete(channel);
      console.warn('[amp-shim] transformCallback 不可用:', err);
      return;
    }

    registration.handlerId = handlerId;
    registration.ready = rawInvoke('plugin:event|listen', {
      event: 'ipc:' + channel,
      target: { kind: 'WebviewWindow', label: currentWindowLabel },
      handler: handlerId
    })
      .then((eventId) => {
        registration.eventId = eventId;
        if (registration.cancelled) disposeRegistration(channel, registration);
      })
      .catch((err) => {
        disposeRegistration(channel, registration);
        console.warn('[amp-shim] listen failed:', channel, describeError(err));
      });
  }

  function onChannel(channel, callback) {
    if (!channelListeners.has(channel)) channelListeners.set(channel, new Set());
    channelListeners.get(channel).add(callback);
    ensureEventChannel(channel);
    return () => removeChannelListener(channel, callback);
  }

  function removeChannelListener(channel, callback) {
    const set = channelListeners.get(channel);
    if (!set) return;
    set.delete(callback);
    if (set.size === 0) {
      channelListeners.delete(channel);
      const registration = channelRegistrations.get(channel);
      if (registration) disposeRegistration(channel, registration);
    }
  }

  function removeAllChannelListeners(channel) {
    if (channel) {
      channelListeners.delete(channel);
      const registration = channelRegistrations.get(channel);
      if (registration) disposeRegistration(channel, registration);
      return;
    }
    channelListeners.clear();
    channelRegistrations.forEach((registration, name) => disposeRegistration(name, registration));
  }

  /* ------------------------------------------------------------------ */
  /* 同步读取配置（Electron 的 sendSync 替代）                            */
  /* ------------------------------------------------------------------ */

  function readPath(obj, path) {
    if (!path) return obj;
    return String(path)
      .split('.')
      .reduce((cur, key) => (cur == null ? cur : cur[key]), obj);
  }

  function sendSync(channel, ...args) {
    switch (channel) {
      case 'get-store-value': {
        const value = readPath(boot, args[0]);
        return value === undefined ? '' : value;
      }
      case 'get-platform':
        return 'win32';
      case 'get-arch':
        return 'x64';
      default:
        console.debug('[amp-shim] sendSync 未处理:', channel, args);
        return '';
    }
  }

  /* ------------------------------------------------------------------ */
  /* 外链：Electron 的 window.open 在 wry 里没有新窗口，会被静默丢弃       */
  /* ------------------------------------------------------------------ */

  /**
   * 只放行 http/https 并转给 Rust 的 `open-external`（系统默认浏览器打开）。
   *
   * 为什么不用 wry 的 new-window 处理器：上游「前往上游仓库」「作者主页」这类
   * 按钮直接调 window.open(url)，wry 没有注册新窗口回调时会把请求丢掉，
   * 表现为点了没反应；而 Tauri 里也不应该为外链再开一个 Tauri 窗口。
   * 返回 null 与原生 window.open 被拦截时的行为一致（调用点都没用返回值）。
   */
  function ampOpenExternal(url) {
    const raw = typeof url === 'string' ? url : url && url.href ? String(url.href) : '';
    const href = raw.trim();

    if (/^https?:\/\//i.test(href)) {
      // 失败只记日志：window.open 的调用方不会 await，抛出去就是 unhandledrejection。
      void invokeChannel('open-external', href).catch((err) => {
        console.error('[amp-shim] 打开外链失败:', describeError(err));
      });
      return null;
    }

    // 空地址 / about:blank 是上游偶尔用来占位的写法，Tauri 里没有对应窗口，直接忽略。
    if (href === '' || href === 'about:blank') {
      return null;
    }

    // file: / javascript: / 自定义协议一律不交给系统：那等于把任意协议处理器当执行入口。
    console.warn('[amp-shim] 拒绝 window.open 非 http(s) 地址:', String(redact(href)).slice(0, 200));
    return null;
  }

  // 用 defineProperty 覆盖而不是直接赋值：严格模式下给只读访问器赋值会抛错，
  // 这里失败也只是退化成原生 window.open（外链点了没反应），不该影响其它 shim 能力。
  try {
    Object.defineProperty(window, 'open', {
      value: ampOpenExternal,
      writable: true,
      configurable: true
    });
  } catch (err) {
    console.warn('[amp-shim] 覆盖 window.open 失败:', describeError(err));
  }

  /* ------------------------------------------------------------------ */
  /* 窗口能力                                                            */
  /* ------------------------------------------------------------------ */

  const win = {
    minimize: () => send('minimize-window'),
    maximize: () => send('maximize-window'),
    unmaximize: () => invokeChannel('unmaximize-window'),
    isMaximized: () => invokeChannel('is-window-maximized').then((v) => !!v),
    toggleFullScreen: () => invokeChannel('toggle-fullscreen'),
    isFullScreen: () => invokeChannel('is-fullscreen').then((v) => !!v),
    close: () => send('close-window'),
    quitApp: () => send('quit-app'),
    restart: () => invokeChannel('restart'),
    dragStart: () => invoke('plugin:window|start_dragging', { label: currentWindowLabel }),
    miniTray: () => send('mini-tray'),
    miniWindow: () => send('mini-window'),
    restore: () => send('restore-window'),
    resizeWindow: (width, height) => invokeChannel('resize-window', width, height),
    resizeMiniWindow: (showPlaylist) => invokeChannel('resize-mini-window', showPlaylist)
  };

  /* ------------------------------------------------------------------ */
  /* window.api（上游 preload 暴露的具名接口）                            */
  /* ------------------------------------------------------------------ */

  const apiImpl = {
    ...win,
    // 上游 preload 里的通用 IPC 透传（带通道白名单），这里直接转给 Rust。
    invoke: (channel, ...args) => invokeChannel(channel, ...args),
    onWindowMaximizedState: (cb) => onChannel('window-maximized-state', (_e, v) => cb(v)),
    onWindowFullScreenState: (cb) => onChannel('window-fullscreen-state', (_e, v) => cb(v)),
    openLyric: () => send('open-lyric'),
    sendLyric: (data) => send('send-lyric', data),
    sendSong: (data) => send('update-current-song', data),
    onLyricWindowClosed: (cb) => onChannel('lyric-window-closed', (_e, v) => cb(v)),
    onLyricWindowReady: (cb) => onChannel('lyric-window-ready', (_e, v) => cb(v)),
    onLanguageChanged: (cb) => onChannel('language-changed', (_e, v) => cb(v)),
    getSearchSuggestions: (keyword) => invokeChannel('get-search-suggestions', keyword),
    getAppUpdateState: () => invokeChannel('app-update:get-state'),
    checkAppUpdate: (manual) => invokeChannel('app-update:check', manual === true),
    downloadAppUpdate: () => invokeChannel('app-update:download'),
    installAppUpdate: () => invokeChannel('app-update:quit-and-install'),
    openAppUpdatePage: () => invokeChannel('app-update:open-release-page'),
    onAppUpdateState: (cb) => onChannel('app-update:state', (_e, v) => cb(v)),
    removeAppUpdateListeners: () => removeAllChannelListeners('app-update:state'),
    unblockMusic: (id, data, sources) => invokeChannel('unblock-music', id, data, sources),
    importCustomApiPlugin: () => invokeChannel('import-custom-api-plugin'),
    importLxMusicScript: () => invokeChannel('import-lx-music-script'),
    importMusicSourcePlugin: () => invokeChannel('import-music-source-plugin'),
    fetchMusicSourcePlugin: (url) => invokeChannel('fetch-music-source-plugin', url),
    lxMusicHttpRequest: (req) => invokeChannel('lx-music-http-request', req),
    lxMusicHttpCancel: (requestId) => invokeChannel('lx-music-http-cancel', requestId),
    scanLocalMusic: (folder) => invokeChannel('scan-local-music', folder),
    scanLocalMusicWithStats: (folder) => invokeChannel('scan-local-music-with-stats', folder),
    parseLocalMusicMetadata: (paths) => invokeChannel('parse-local-music-metadata', paths)
  };

  // 尚未逐条实现的接口统一走通用通道，返回 null，便于后续按里程碑补齐。
  const api = new Proxy(apiImpl, {
    get(target, prop) {
      if (typeof prop !== 'string') return target[prop];
      if (prop in target) return target[prop];
      if (prop.startsWith('on') && prop.length > 2) return () => () => {};
      if (prop.startsWith('remove')) return () => {};
      return (...args) => invoke('ipc_invoke', { channel: 'api:' + prop, args: args });
    }
  });

  /* ------------------------------------------------------------------ */
  /* 暴露全局（与上游 contextBridge 的形状对齐）                          */
  /* ------------------------------------------------------------------ */

  const ipcRenderer = {
    // 接管前等待各通道的原生订阅完成，避免接管早于动作监听。
    ready: () => Promise.all([...channelRegistrations.values()].map((entry) => entry.ready)),
    send: (channel, ...args) => send(channel, ...args),
    sendSync: (channel, ...args) => sendSync(channel, ...args),
    invoke: (channel, ...args) => invokeChannel(channel, ...args),
    on: (channel, listener) => onChannel(channel, listener),
    once: (channel, listener) => {
      const off = onChannel(channel, (...a) => {
        off();
        listener(...a);
      });
    },
    off: (channel, listener) => removeChannelListener(channel, listener),
    removeListener: (channel, listener) => removeChannelListener(channel, listener),
    removeAllListeners: (channel) => removeAllChannelListeners(channel)
  };

  const electron = {
    ipcRenderer: ipcRenderer,
    process: { platform: 'win32', versions: {} },
    webFrame: { setZoomFactor: () => {}, setZoomLevel: () => {} }
  };

  Object.defineProperty(window, 'electron', { value: electron, writable: false, configurable: true });
  Object.defineProperty(window, 'ipcRenderer', { value: ipcRenderer, writable: false, configurable: true });
  Object.defineProperty(window, 'api', { value: api, writable: false, configurable: true });

  window.__AMP_SHIM__ = {
    version: boot.version || '0.0.0',
    isDev: !!boot.isDev,
    ports: boot.ports || {},
    configPath: boot.appDataDir || ''
  };

  console.info('[amp-shim] ready', window.__AMP_SHIM__);
  // 给 Rust 侧一个端到端信号：页面脚本已执行且 invoke 通道可用。
  void invoke('shim_ready', {
    payload: {
      version: window.__AMP_SHIM__.version,
      isDev: window.__AMP_SHIM__.isDev,
      hasTauri: hasTauri,
      href: location.href
    }
  });

  /* ------------------------------------------------------------------ */
  /* 自检：错误上报 + 首屏探针（无 DevTools 环境下的证据来源）             */
  /* ------------------------------------------------------------------ */

  let reported = 0;
  const MAX_REPORTS = 20;

  // 脱敏工具在文件开头统一定义（invoke / send 的失败日志与这里共用同一套规则）。
  function reportError(kind, message, extra) {
    if (reported >= MAX_REPORTS) return;
    reported += 1;
    void invoke('ui_error', {
      err: {
        kind: kind,
        message: String(redact(message)).slice(0, 1000),
        extra: extra ? String(redact(extra)).slice(0, 300) : null
      }
    });
  }

  window.addEventListener('error', (e) => {
    reportError('window.error', (e && e.message) || 'unknown', e && e.filename);
  });
  window.addEventListener('unhandledrejection', (e) => {
    const reason = e && e.reason;
    reportError('unhandledrejection', (reason && (reason.stack || reason.message)) || String(reason));
  });

  // 重入保护：业务代码的 console.error 会触发 reportError → invoke('ui_error')，
  // 上报本身失败时走的是 nativeConsoleError，这里再把开关兜住一层，防止互相触发。
  let reportingConsoleError = false;
  console.error = function (...args) {
    if (!reportingConsoleError) {
      reportingConsoleError = true;
      try {
        reportError(
          'console.error',
          args
            .map((a) => (a && a.stack ? a.stack : typeof a === 'object' ? JSON.stringify(a) : String(a)))
            .join(' ')
        );
      } catch (_) {
        /* 忽略 */
      } finally {
        reportingConsoleError = false;
      }
    }
    nativeConsoleError(...args);
  };

  function probe() {
    try {
      const root = document.getElementById('app');
      const text = (document.body && document.body.innerText) || '';
      void invoke('ui_probe', {
        probe: {
          title: document.title,
          route: location.hash || location.pathname,
          appChildren: root ? root.childElementCount : -1,
          nodes: document.querySelectorAll('*').length,
          buttons: document.querySelectorAll('button, .n-button').length,
          textLength: text.replace(/\s+/g, ' ').trim().length,
          textSample: text.replace(/\s+/g, ' ').trim().slice(0, 160)
        }
      });
    } catch (err) {
      reportError('probe', err && err.message);
    }
  }

  if (document.readyState === 'complete') {
    setTimeout(probe, 3000);
  } else {
    window.addEventListener('load', () => setTimeout(probe, 3000), { once: true });
  }
})();
