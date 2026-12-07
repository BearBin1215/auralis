// LX 脚本运行在无文件系统、无 Tauri IPC 的 QuickJS 上下文中。
const encode = text => Uint8Array.from(unescape(encodeURIComponent(String(text))), c => c.charCodeAt(0));
const decode = bytes => {
  const input = new Uint8Array(bytes);
  let binary = '';
  for (let offset = 0; offset < input.length; offset += 4096) binary += String.fromCharCode(...input.subarray(offset, offset + 4096));
  return decodeURIComponent(escape(binary));
};
globalThis.TextEncoder = class { encode(text = '') { return encode(text); } };
globalThis.TextDecoder = class { decode(bytes = []) { return decode(bytes); } };
const cryptoCall = (name, ...args) => {
  const result = JSON.parse(__crypto(name, JSON.stringify(args.map(a =>
    a instanceof ArrayBuffer ? Array.from(new Uint8Array(a)) : ArrayBuffer.isView(a) ? Array.from(a) : a))));
  if (result.error) throw new Error(result.error);
  return result.value;
};
globalThis.atob = value => cryptoCall('atob', value);
globalThis.btoa = value => cryptoCall('btoa', value);
globalThis.crypto = { getRandomValues(array) { array.set(cryptoCall('random', array.length)); return array; } };
globalThis.console = { log() {}, warn() {}, error() {}, info() {}, debug() {} };
const timers = new Map();
let timerId = 0;
globalThis.setTimeout = (callback, delay = 0, ...args) => { const id = ++timerId; timers.set(id, { callback, args, at: Date.now() + Math.min(Math.max(0, delay), 120000) }); return id; };
globalThis.clearTimeout = id => timers.delete(id);
globalThis.setInterval = (callback, delay = 0, ...args) => { const id = ++timerId; timers.set(id, { callback, args, at: Date.now() + Math.max(1, delay), interval: Math.max(1, delay) }); return id; };
globalThis.clearInterval = globalThis.clearTimeout;
globalThis.__tick = () => { const now = Date.now(); for (const [id, timer] of [...timers]) if (timer.at <= now) { if (timer.interval) timer.at = now + timer.interval; else timers.delete(id); timer.callback(...timer.args); } };
globalThis.__sources = null;
globalThis.__handler = null;
globalThis.lx = {
  version: '2.8.0', env: 'desktop',
  appInfo: { version: '2.8.0', versionNum: 208, locale: 'zh-cn' },
  currentScriptInfo: {},
  EVENT_NAMES: { inited: 'inited', request: 'request', updateAlert: 'updateAlert' },
  on(event, handler) { if (event === 'request') __handler = handler; },
  send(event, data) { if (event === 'inited') __sources = data; },
  request(url, options, callback) {
    if (typeof options === 'function') { callback = options; options = {}; }
    let cancelled = false;
    // 回调通过微任务执行，保持脚本中先登记请求、再 await 的顺序。
    Promise.resolve().then(() => {
      if (cancelled) return;
      const result = JSON.parse(__http(String(url), JSON.stringify(options || {})));
      if (result.error) callback(new Error(result.error), null, null);
      else callback(null, result.response, result.response.body);
    });
    return () => { cancelled = true; };
  },
  utils: {
    buffer: { from: data => typeof data === 'string' ? encode(data) : new Uint8Array(data), bufToString: buffer => decode(buffer) },
    crypto: {
      md5: value => cryptoCall('md5', value),
      sha1: value => cryptoCall('sha1', value),
      sha256: value => cryptoCall('sha256', value),
      randomBytes: size => cryptoCall('random', size).map(v => v.toString(16).padStart(2, '0')).join(''),
      aesEncrypt: (...args) => new Uint8Array(cryptoCall('aesEncrypt', ...args)),
      aesDecrypt: (...args) => new Uint8Array(cryptoCall('aesDecrypt', ...args)),
      rsaEncrypt: (...args) => new Uint8Array(cryptoCall('rsaEncrypt', ...args)),
      rsaDecrypt: (...args) => new Uint8Array(cryptoCall('rsaDecrypt', ...args)),
      base64Encode: value => typeof value === 'string' ? btoa(value) : cryptoCall('base64Encode', value),
      base64Decode: value => new Uint8Array(cryptoCall('base64Decode', value))
    },
    zlib: {
      inflate: async value => new Uint8Array(cryptoCall('inflate', value)).buffer,
      deflate: async value => new Uint8Array(cryptoCall('deflate', value)).buffer
    }
  }
};
