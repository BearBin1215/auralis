# 架构

> 状态：现行｜最后核验：2026-12-03｜取代：—

## 分层

```
┌─────────────────────────────────────────────────────────────┐
│ WebView2：上游 Vue 3 渲染层（src/renderer）                  │
│  · 页面、Pinia 状态、队列与播放规则                           │
│  · 通过注入的兼容层看到 window.electron / ipcRenderer / api   │
└───────────────┬─────────────────────────┬───────────────────┘
                │ invoke / event          │ HTTP
                ▼                         ▼
┌──────────────────────────┐   ┌──────────────────────────────┐
│ Rust 外壳（src-tauri）    │   │ 回环 NCM API 服务              │
│  · 窗口/托盘/快捷键        │   │ （ncm-api-rs，默认 30488）     │
│  · 配置读写               │   └──────────────────────────────┘
│  · 原生播放内核（M2）      │
│  · 下载/扫描/WebDAV/更新   │
└──────────────────────────┘
```

播放内核放在 Rust 的理由：Tauri 的 `window.close()` 会销毁 WebView，播放若在渲染层就会随窗口一起停。
播放状态由 Rust 通过事件推送，渲染层只负责 UI 与队列规则。

## 播放内核（M2，`src-tauri/src/audio/`）

```
渲染层 audioService（适配层）
   │  invoke: audio_play / audio_pause / audio_seek / audio_set_eq ...
   │  listen: audio:event  ← progress / state / end / error
   ▼
AudioEngine（命令入口，Arc 单例，放在 Tauri managed state）
   │  mpsc 命令 → 结果用一次性通道回传
   ▼
amp-audio 线程（rodio / cpal 对象只活在这里）
   ├─ OutputStream（cpal，懒打开，切设备时重建）
   ├─ Sink（每次播放/跳转重建）
   └─ 解码链：HttpReader → Decoder(symphonia) → EqSource(10 段 biquad) → Speed(rate)
```

**为什么单线程 + 消息传递**：`rodio::OutputStream` 与 `cpal::Stream` 不保证 `Send`，
塞进共享状态会牵出一堆锁与生命周期问题。改成「音频线程独占全部 rodio 对象 + mpsc 收命令」后，
命令线程只碰 `Arc<Mutex<Snapshot>>` 与参数槽，窗口隐藏、WebView 挂起都不影响这条线程。

**流式读取（`http_stream.rs`）**：`HttpReader` 实现 `Read + Seek`，后台线程按 Range 请求
（32 KiB 一片）把数据灌进 6 MiB 内存窗口，读过的部分按 2 MiB 回收；`seek` 只是移动游标并让
后台重新定位。服务器返回 200（不支持 Range）时会先丢弃游标前的字节，保证仍能顺序播放。

**跳转**：不用 `Sink::try_seek`，而是「丢掉旧 Sink → 在目标位置重建解码链」。
后者在暂停态也能立即生效，不会卡在等音频线程反馈；代价是每次跳转要重连一次 HTTP（约 0.2–0.5 s）。
进度换算成 `base_secs + sink.get_pos() * rate`，`base_secs` 是本次解码链的起点。

**EQ（`eq.rs`）**：RBJ peaking biquad 级联，Q=1，频段 31…16000 Hz，参数放在 `EqHandle`
（`Mutex<EqParams>` + 版本号）里。播放中改增益不重建链路：采样计数器每 256 个采样查一次版本，
变了才重算系数。`enabled=false` 或全 0 增益时直接直通。

**命令与事件契约**（渲染层只认这一层）：

| 命令 | 参数 | 返回 |
| --- | --- | --- |
| `audio_probe` | `url` | `{ durationMs, sampleRate, channels }` |
| `audio_play` | `url, startSecs?` | 同上 |
| `audio_pause` / `audio_resume` / `audio_stop` | — | `null` |
| `audio_seek` | `secs` | `{ positionSecs }` |
| `audio_set_volume` | `volume` (0–1) | `null` |
| `audio_set_rate` | `rate` (0.25–4) | `null` |
| `audio_set_eq` | `enabled, gains[10]` | `null` |
| `audio_devices` | — | `{ devices: [{id, label, isDefault}], currentId }` |
| `audio_set_device` | `deviceId` | `null` |
| `audio_status` | — | `{ playing, paused, positionSecs, durationSecs, rate, url }` |

事件 `audio:event`：`progress`（播放中约 4 Hz）、`state`（play/pause/seek 时）、`end`、`error`。

**排障开关**（都不影响正常使用）：

| 环境变量 | 作用 |
| --- | --- |
| `AMP_AUDIO_SELFTEST=1` | 启动后自动取一首真实歌曲，跑「探测→播放→进度→跳转→暂停/恢复→EQ→停止」并打日志 |
| `AMP_AUDIO_STATUS_FILE=<路径>` | 内核每 250 ms 把播放状态写进该文件，用于验证「窗口/渲染进程没了播放还在」 |

`scripts/audio-adapter-test.mjs` 是渲染层适配层的联调脚本（CDP 驱动真实页面）。

## 兼容层（src-tauri/assets/preload_shim.js）

Rust 建窗时用 `WebviewWindowBuilder::initialization_script` 注入，执行早于页面脚本，因此
`isElectron` 这类在模块加载期求值的判断能拿到 `true`。

| Electron | 兼容层实现 |
| --- | --- |
| `ipcRenderer.send(ch, ...args)` | `invoke('ipc_send', { channel, args })` |
| `ipcRenderer.invoke(ch, ...args)` | `invoke('ipc_invoke', { channel, args })` |
| `ipcRenderer.on(ch, cb)` | Tauri 事件 `ipc:<ch>` |
| `ipcRenderer.sendSync('get-store-value', key)` | 从注入的 `__AMP_BOOTSTRAP__` 同步读 |
| `window.api.*` | 具名映射到同一套通道；未实现的走通用通道返回 null |

启动配置注入形状：

```json
{
  "set": { ...上游 set.json 字段... },
  "shortcuts": {},
  "ports": { "api": 30488, "assets": 30490 },
  "version": "0.1.0",
  "platform": "windows",
  "isDev": true,
  "appDataDir": "C:\\Users\\<user>\\AppData\\Roaming\\com.amp.tauri"
}
```

## 配置

- 位置：`%APPDATA%\com.amp.tauri\config.json`，形状与上游 `electron-store` 一致（`{ set, shortcuts }`）。
- 默认值只有一份：`src/shared/set.json`，前端 import 与 Rust `include_str!` 共用。
- 写入：先写 `.tmp` 再 `rename`，规避 Windows 文件占用导致半截文件。
- 读取失败：记录日志并回退默认值，不阻塞启动。

## 无 DevTools 时的自检

兼容层内置两条证据通道，便于没有截图时确认界面状态：

- `ui_probe`：加载 3 秒后上报标题、路由、`#app` 子节点数、DOM 节点数、首屏文本长度与样本。
- `ui_error`：捕获 `window.error`、`unhandledrejection`、`console.error`，最多 20 条。

## 待定

- NCM API 用 `ncm-api-rs` 的 axum 路由，若接口不齐则 vendor 补；退路是 Node sidecar。
- 桌面歌词窗的透明与点击穿透：M5 单独验证。
- 播放内核的跨平台音频后端：目前 rodio/cpal 在 Windows 上验证，其它平台待测。

## 本地 API 的覆盖点（M1）

`ncm-api-rs` 的 `/song/url/v1` 实测返回 400（该接口在增强版里走 xeapi 加密，Rust 版只实现
weapi/eapi/linuxapi）。处理办法是在外层 axum Router 上覆盖该路由：把 `level` 换算成 `br`，
走可用的 v0 接口 `/api/song/enhance/player/url`，再把响应补成 v1 形状（补 `level`/`encodeType`）。
渲染层调用点不需要改。

其它接口先按原样使用；某个接口实测不可用时，优先用同样的「外层覆盖」办法处理，避免 fork 整个
API crate。