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
│  · 托盘/快捷键/窗口状态     │   │ （ncm-api-rs，默认 30488）     │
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

## 桌面外壳（M4，`src-tauri/src/desktop/`）

| 模块 | 职责 |
| --- | --- |
| `window.rs` | 主窗口创建/显示/隐藏、迷你模式、窗口状态记忆、后台策略（销毁 / 挂起 / 常驻） |
| `tray.rs` | 托盘图标与菜单（当前歌曲、显示、上一首/播放暂停/下一首/收藏、语言、退出） |
| `shortcuts.rs` | 全局快捷键：Electron 加速器 → Win32 `RegisterHotKey`，一条带消息泵的线程 |
| `smtc.rs` | 系统媒体控制（Windows SMTC）：媒体卡片、硬件媒体键、标题/进度同步 |

**窗口与退出语义**（沿上游 Electron 版）：

- 标题栏关闭按钮由渲染层按 `set.closeAction` 决定：`minimize` → `mini-tray`（隐藏到托盘），
  `close` → `quit-app`（退出）。`close-window` 通道同样按退出处理。
- Alt+F4 / 系统关闭请求先被 `CloseRequested` 拦下，转成隐藏到托盘；只有 `quit` 会真正退出
  （`RunEvent::ExitRequested` 里用 `prevent_exit` 把「最后一个窗口关闭」挡成「继续驻留」）。
- 单实例：第二次启动通过 `tauri-plugin-single-instance` 把已有窗口叫出来，然后自己退出。

**窗口状态**：存在 `config.json` 的 `windowState`（`width/height/x/y/isMaximized`，与上游
electron-store 同名同形状），移动/缩放时节流写盘，隐藏时强制写一次；启动时按它恢复，位置不在
任何显示器工作区内就居中。

**迷你模式**：窗口压到 340×64（展开播放列表 340×400）、置顶、不可缩放、放到当前屏幕右上角；
状态在 Rust 侧（`mini_mode` + `pre_mini`），同时给渲染层发 `mini-mode` 事件让路由切到 `/mini`。

**后台策略**（`set.backgroundMode`，默认 `destroy`）：

| 值 | 做法 | 实测（release，界面 1000×700） |
| --- | --- | --- |
| `destroy` | 隐藏 180 ms 后 `window.destroy()`，只留 Rust 进程与音频线程 | 587.5 → 60.9 MB 工作集（私有 469.6 → 20.9 MB） |
| `suspend` | 隐藏后调用 WebView2 `SetIsVisible(false)+TrySuspend` | 约 550 MB（见 performance.md） |
| `keep` | 只隐藏 | 约 620 MB |

**界面重建与状态回填**：`destroy` 之后调用方（托盘、快捷键、第二实例、歌词窗的「恢复窗口」）
都会走 `show_main_window`，发现窗口没了就重建。重建时**不能**在界面线程上直接建窗：
Tauri 的 `run_on_main_thread` 在界面线程上会当场嵌套执行，嵌套里再建 WebView2 会把消息泵
锁死（实测整个应用卡住、invoke 永不返回）。所以 `show_main_window` 先从当前线程跳出去，
再向主线程投递建窗任务。重建时的初始化脚本会带上当前内核状态与队列：

```json
{ "audio": { "playing": true, "positionSecs": 85.2, "durationSecs": 271, "url": "…" },
  "nowPlaying": { "id": 2668397359, "name": "晴天" }, "playing": true,
  "queue": { "songs": [ … ], "index": 1, "playing": true, "nowPlaying": { … } } }
```

渲染层据此做三件事：`App.vue` 恢复到上次路由（`amp-last-route`）；`preloadService` 遇到同一首
歌直接复用内核地址与时长，不再发探测请求；`audioService.play()` 在重建后的第一次调用里接管
内核播放（不重新解码），位置从内核快照接上。`playerCore.initializePlayState` 也会把
`bootstrap.audio.playing` 算进「恢复为播放态」，避免界面显示暂停而实际在响。

**托盘菜单动作**：播放/上一首/下一首/收藏都发 `global-shortcut` 事件给渲染层（队列与收藏逻辑在
Vue 侧）；界面被销毁时没有接收者，于是播放/暂停直接操作内核、上一首/下一首走队列镜像
（见下一节），其余动作丢弃并打日志。「显示」「退出」「语言」「桌面歌词」由 Rust 直接处理。
`update-current-song` / `update-play-state` 通道把当前歌曲与播放状态同步到托盘，用于菜单文案与提示文字。

**系统媒体控制（SMTC）**：音频在 Rust 侧输出，Chromium 的 `navigator.mediaSession` 注册不到系统，
所以这里直接接 Windows SMTC：

- SMTC 实例要绑一个 HWND（`ISystemMediaTransportControlsInterop::GetForWindow`，`windows` crate
  没生成这个互操作接口，按 MIDL 手写）。主窗口在后台策略下会销毁，所以额外建一个 1×1 的**隐藏宿主窗口**
  随进程常驻——界面没了媒体键照样可用，也不多占一个 WebView 进程。
- 一条 `amp-smtc` 线程做所有 WinRT 调用（MTA）：每 400 ms 从内核快照同步播放状态、标题/歌手/专辑、
  时间线（`UpdateTimelineProperties`）；`ButtonPressed` 回调把播放/暂停/上一首/下一首转给
  `dispatch_action`，界面不在时播放/暂停直接操作内核。
- 排障：`AMP_SMTC_DEBUG=1` 每 5 秒打印系统里当前媒体会话（appId/标题/播放状态），用来确认真的上屏了。

**全局快捷键**：动作表与默认键沿用 `src/shared/shortcuts.ts`（7 个动作，4 个默认 global）。
`shortcuts:get-config` / `shortcuts:validate` / `shortcuts:save` 三个通道按上游形状返回，
设置页保存后重新注册并把 `update-app-shortcuts` 事件推回渲染层。`toggleWindow` 由 Rust 直接
显示/隐藏窗口，其余动作转发给渲染层。

## 桌面歌词窗与队列镜像（M5）

**歌词窗**（`desktop/lyric.rs`）：独立窗口，label `lyric`，URL `index.html#/lyric`，透明、无边框、置顶、
不占任务栏、可缩放（初始 800×200，最小 600×200）。懒创建：第一次 `open-lyric` 才建；位置尺寸存
`config.json#lyricWindowBounds`（`x/y/width/height/displayId`，与上游 electron-store 同名），
移动/缩放 700 ms 节流落盘，恢复时按显示器工作区校验、失效回原屏居中。

通道与事件：

| 方向 | 名字 | 说明 |
| --- | --- | --- |
| 渲染层 → Rust | `open-lyric` / `close-lyric` | 开/关歌词窗；关闭时通知主窗口 `lyric-window-closed` 与 `lyric-control-back: close`，并刷新托盘勾选 |
| 渲染层 → Rust | `lyric-ready` / `send-lyric` | 歌词窗就绪后请求数据；主窗口把歌词 JSON 字符串推过来 |
| 渲染层 → Rust | `top-lyric` / `set-ignore-mouse` / `mouseenter-lyric` / `mouseleave-lyric` | 置顶开关、鼠标穿透（`set_ignore_cursor_events`） |
| 渲染层 → Rust | `lyric-drag-start/move/end` | 优先原生拖动 `start_dragging()`；失败退回按增量移动 |
| 渲染层 → Rust | `control-back` | 歌词窗上的播放/暂停/上一首/下一首：主窗口在就转发 `lyric-control-back`，不在就转成桌面动作 |
| Rust → 歌词窗 | `receive-lyric` / `lyric-window-close` | 歌词数据、关闭通知 |

**歌词进度以内核为准**：上游靠主窗口每秒推 `nowTime`，主窗口销毁后歌词窗就冻住。这里改成歌词窗
自己每 150 ms 调 `audio_status`（内核 `positionSecs`），用 `lrcTimeArray` 重算当前行、行内进度用
rAF 插值；拿不到内核状态时退回推送时间。界面销毁后歌词窗仍能跟唱。

**队列镜像**（`desktop/queue.rs`）：界面销毁期间上一首/下一首原本没人接。渲染层
（`services/queueMirror.ts`，watch 播放列表/索引/音质，400 ms 合并）把
`{songs, index, level, cookie}` 通过 `queue:sync` 推给 Rust，存在进程级静态变量里；`dispatch_action`
在界面不在时按索引推进，用本机 API `/song/url/v1` 解出播放地址交给内核，成功后更新
`AppState.now_playing`、刷新托盘（SMTC 线程 400 ms 轮询自动跟上）。最多试 5 首，跳过非网易云的
条目。界面重建时 `bootstrap.queue` 把 Rust 侧索引/列表回填给渲染层，索引以 Rust 为准，
`nowPlaying` 与内核同曲时直接接管、不重放。

## 媒体层（M6，`src-tauri/src/media/`）

| 模块 | 职责 |
| --- | --- |
| `paths.rs` | 下载/缓存目录解析（配置优先，缺省与上游一致）、文件名清洗（非法字符/保留名/长度）、`explorer` 打开目录、`rfd` 原生选目录 |
| `download.rs` | 下载队列（mpsc + 3 线程）、下载前用本机 API 重新取直链、`.part` 临时文件、按文件头判真实容器、写标签（lofty）与封面、歌词 LRC 合并另存、已下载记录 `media/downloads.json`、删除/清空 |
| `local.rs` | `walkdir` 扫描 + `lofty` 并行解析，输出字段与 `types/localMusic.ts#LocalMusicMeta` 完全一致（封面 base64、超 1 MiB 不返回） |
| `cache.rs` | 歌词缓存读写、磁盘缓存统计（字段同上游 `DiskCacheStats`）、按 LRU/FIFO 淘汰、清缓存、切目录（migrate/destroy/keep） |

事件：`music-download-queued` / `-progress`（约 4 Hz，百分比封顶 99）/ `-complete`（成功与失败都发）/
`-error`（入队前拒绝）。下载记录放在 `media/downloads.json` 而不是主配置里：记录带歌词对象，
混进 `config.json` 会让每次读写配置都变重。

**本地文件播放**：内核取流层（`audio/source.rs`）抽象成 `SourceReader = Http(HttpReader) | File(BufReader<File>)`，
`classify_source` 识别 `local:///C:/x.mp3`、`local://C:/x.mp3`、`file:///C:/x.mp3`、`file://C:/x.mp3`、
裸路径五种形态并处理百分号编码。本地文件用 `Decoder::builder().with_byte_len(len).with_seekable(true)`
建解码器——默认的 `Decoder::new` 不带字节数，symphonia 会以 `RandomAccessNotSupported` 拒绝 seek。
EQ/音量/速率/设备链路不变，HTTP 分支的 6 MiB 窗口与 Range 逻辑也不变。

## 扩展层（M7，`src-tauri/src/ext/` 与 `src-tauri/src/source/`）

| 模块 | 职责 |
| --- | --- |
| `ext/http_proxy.rs` | lx-music 脚本的 HTTP 出口：立即回执 `{accepted:true}`，真实请求在独立线程跑，结果用 `lx-music-http-response` 事件按 `requestId` 回填（`statusCode/headers/body/isBase64`）。支持自定义 header、cookie、超时、取消、二进制 base64、并发 64、64 MB 上限 |
| `ext/plugins.rs` | 自定义 API 插件 / lx-music 脚本 / 音源插件的选择、校验、落盘（`appDataDir/musicSource`、`lxMusicScript`），返回结构对齐 `MusicSourceSettings.vue` |
| `ext/login_window.rs` | 网易云登录窗（label `login`），轮询 WebView cookie 取 `MUSIC_U`，发 `send-cookies` 给主窗口，5 分钟超时，cookie 不落日志 |
| `ext/update.rs` | 检查 GitHub Release（`set.appUpdateRepo`，默认空 → 明确回报「未配置更新源」）、下载安装包并推进 `app-update:state`；安装端未接（见缺口） |
| `ext/system.rs` | 远程控制配置持久化、语言切换、通知（托盘提示降级）、GPU 加速开关（写配置 + 重启生效）、重启 |
| `ext/remote.rs` | 远程控制服务端：独立端口（默认 31888）的 axum 服务，`GET /` 内嵌手机控制页、`/api/state` 状态、`/api/control` 控制；`allowedIps` 白名单；开关/端口变化自动重启 |
| `source/` | 外挂音源解析（`unblock-music`）：酷我 / 咪咕 / 酷狗三平台「搜索 + 取直链」，按渲染层传入的 `sources` 顺序兜底，单平台 8 秒预算，返回结构与上游 `@unblockneteasemusic/server` 一致 |

**远程控制**：上游用 Electron 主进程里的 HTTP 服务 + 手机端页面；这里用 axum 重写成同一套语义：
控制动作和托盘/媒体键走同一条 `dispatch_action`，所以远程按「下一首」与按媒体键等价；手机的
状态刷新用 500 ms 轮询（没有引入 `futures`，因此没上 SSE）。

**音频磁盘缓存**：内核取流层边读边写 `<缓存目录>/music/<key>.part`，读完整后改名并登记索引；
key 是「归一化后的稳定路径」的 SHA-1（网易云直链剥掉主机/时间戳/随机段/签名），取不到稳定路径时
退回渲染层通过 `resolve-cached-music-url` 登记的 `song:<id>`。命中要求文件存在且大小与索引一致，
命中后直接走本地文件分支播放（不建 HTTP 连接）；半成品在切歌/拖动时丢弃，不续传。

上游是 `@unblockneteasemusic/server`（Node 包）；Tauri 主进程没有 Node，所以用 Rust 直连各平台公开
接口重写。三条直链实测都不需要 Referer/UA 就能 206 分片下载，因此内核取流层不需要加请求头支持。

## IPC 分发（M5 之后）

`ipc_send` / `ipc_invoke` 两个命令把 Electron 的通道转给 Rust。显式通道（窗口、配置、快捷键等）在
`main.rs` 里直接处理；其余通道按 `lyric → media → ext → source` 顺序交给各功能域的
`handle_send` / `handle_invoke`，返回 `true` / `Some` 表示认领。

三条线程纪律（都是实测踩出来的）：

1. **`ipc_send` 的兜底通道走一条专用队列线程**（`amp-ipc-send`）：这些通道里有建窗口（歌词窗、登录窗）、
   原生文件夹对话框、删文件。在界面线程上同步建 WebView2 窗口会锁死消息泵（`run_on_main_thread`
   在界面线程上会嵌套执行），所以统一排队到工作线程，同时保住「开窗先于推歌词」的先后顺序。
2. **`ipc_invoke` 是 async 命令，兜底通道丢进 `spawn_blocking`**：外挂音源最坏 3×8 秒、整目录扫描、
   缓存清理都可能秒级，不能占界面线程。显式通道仍然很快，留在原地执行。
3. **建窗一律从非界面线程投递**：`show_main_window` 先起一个一次性线程再 `run_on_main_thread`，
   否则从托盘/歌词窗恢复窗口时会把应用卡死（M4 没踩到，因为那时只测了第二实例唤起）。

排障开关：`AMP_DEBUG_IPC=1` 开放 `debug-dispatch`（模拟托盘/媒体键动作）与 `debug-now-playing`
（读 Rust 侧当前歌曲），用于没有桌面操控授权时验证「界面销毁后的媒体键行为」。

## 待定

- NCM API 用 `ncm-api-rs` 的 axum 路由，若接口不齐则 vendor 补；退路是 Node sidecar。
- 播放内核的跨平台音频后端：目前 rodio/cpal 在 Windows 上验证，其它平台待测。
- 界面销毁期间「收藏」仍需要渲染层参与（要么 Rust 保存登录态调 `/like`，要么丢弃），当前按丢弃处理。

## 本地 API 的覆盖点（M1）

`ncm-api-rs` 的 `/song/url/v1` 实测返回 400（该接口在增强版里走 xeapi 加密，Rust 版只实现
weapi/eapi/linuxapi）。处理办法是在外层 axum Router 上覆盖该路由：把 `level` 换算成 `br`，
走可用的 v0 接口 `/api/song/enhance/player/url`，再把响应补成 v1 形状（补 `level`/`encodeType`）。
渲染层调用点不需要改。

其它接口先按原样使用；某个接口实测不可用时，优先用同样的「外层覆盖」办法处理，避免 fork 整个
API crate。