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

- 播放内核的 HTTP Range 拉流与 seek：M2 先做原型验证（symphonia + cpal）。
- NCM API 用 `ncm-api-rs` 的 axum 路由，若接口不齐则 vendor 补；退路是 Node sidecar。
- 桌面歌词窗的透明与点击穿透：M5 单独验证。

## 本地 API 的覆盖点（M1）

`ncm-api-rs` 的 `/song/url/v1` 实测返回 400（该接口在增强版里走 xeapi 加密，Rust 版只实现
weapi/eapi/linuxapi）。处理办法是在外层 axum Router 上覆盖该路由：把 `level` 换算成 `br`，
走可用的 v0 接口 `/api/song/enhance/player/url`，再把响应补成 v1 形状（补 `level`/`encodeType`）。
渲染层调用点不需要改。

其它接口先按原样使用；某个接口实测不可用时，优先用同样的「外层覆盖」办法处理，避免 fork 整个
API crate。