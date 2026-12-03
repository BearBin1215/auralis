# 验收记录

> 状态：现行｜最后核验：2026-12-03｜取代：—
> 每完成一个里程碑追加一节：做了什么、跑了什么命令、看到什么证据、哪些没验。

## M0 骨架（2026-12-03）

**范围**：Tauri 2 + Vite/Vue 工程骨架；原样导入上游 v5.1.0 渲染层；Rust 建窗并注入 Electron 兼容层；
配置文件读写；无 DevTools 时的自检通道（`ui_probe` / `ui_error`）。

**命令与结果**

| 步骤 | 命令 | 结果 |
| --- | --- | --- |
| 依赖 | `pnpm install` | 成功（`allowBuilds` 放行 esbuild/vue-demi/@parcel/watcher） |
| 前端构建 | `pnpm build` | 成功，产物在 `dist/` |
| Rust 静态检查 | `cargo clippy -- -D warnings` | 退出码 0 |
| 前端类型 | `pnpm typecheck` | 退出码 0（按上游约定 `noImplicitAny: false`） |
| 实跑 | `pnpm tauri dev` | 窗口打开，见下列日志 |

**实跑日志（`docs/logs/m0-dev.log` 摘要）**

```
[amp] window=main config=C:\Users\15716\AppData\Roaming\com.amp.tauri\config.json
[page-load] main http://127.0.0.1:1420/
[shim] ready Some(Object {"hasTauri": Bool(true), "href": String("http://127.0.0.1:1420/"), "isDev": Bool(true), "version": String("0.1.0")})
[ui] probe Some(Object {"appChildren": Number(1), "buttons": Number(18), "nodes": Number(314), "route": String("#/"),
  "textLength": Number(103),
  "textSample": String("Alger Music 首页 歌单 专辑 排行榜 MV 本地音乐 登录 每日推荐 0 首 精选歌单 ..."),
  "title": String("AMP Tauri")})
```

**结论**：界面确实挂载（314 个节点、18 个按钮、首屏文案与上游一致），兼容层在页面脚本之前生效
（`hasTauri: true`），配置落到 `%APPDATA%\com.amp.tauri\config.json`。

**未验证**

- 标题栏拖拽、最小化、关闭按钮的真实点击效果（需要人手动点或桌面操控授权）。
- 右键菜单、缩放等交互。

**已知现象**

- 启动时控制台大量 `AxiosError: Network Error`：M0 还没有本地 NCM API 服务，属预期，M1 消失。
- 三个未实现的通道各提示一次（`get-content-zoom`、`update-play-state` 等），后续里程碑接上。

## M1 本地 NCM API 打通（2026-12-03）

**范围**：内嵌 `ncm-api-rs` 起 127.0.0.1 的 HTTP 服务；端口探活与回写；CORS；覆盖不可用的
`/song/url/v1`；补齐 `get-system-fonts` 等设置通道；修 301/401 登录失效处理与 `withCredentials`。

**端口与生命周期**

- 默认 30488，被占用时在 30488–30497 内顺延，实际端口写回 `config.json` 并注入渲染层。
- 地址读到了实际端口：`[amp] window=main ... api_port=30488`。
- 路由挂在 Tauri 自带 tokio 运行时上（`[api] listening on http://127.0.0.1:30488`）。

**接口实测（Invoke-WebRequest，直接打本地服务）**

| 接口 | 结果 |
| --- | --- |
| `GET /` | `{"code":200,"msg":"NCM API Rust Server is running"}` |
| `GET /search?keywords=晴天&type=1&limit=3` | 返回歌曲列表（晴天原唱等） |
| `GET /song/url/v1?id=2668397359&level=exhigh` | `code=200 br=320000 type=mp3 level=exhigh url=http://m801.music.126.net/...` |
| `GET /lyric/new?id=2668397359` | 返回 `lrc/klyric/tlyric` 等字段 |
| `GET /login/qr/key` | `{"code":200,"unikey":"54d3e0b2-..."}` |
| `GET /check/music?id=...` | 200，带音质档位信息 |

**渲染层证据（`docs/logs/m1-dev2.log`）**

```
[api] listening on http://127.0.0.1:30488
[amp] window=main config=... api_port=30488
[ui] probe ... "nodes": 992, "buttons": 58, "textLength": 1366,
  "textSample": "Alger Music 首页 歌单 专辑 排行榜 MV 本地音乐 登录 每日推荐 34 首 1 无名之辈 陈雪燃 2 Lost Control NENX ...
   精选歌单 ... 19.2万 通勤元气弹！请听华语快乐歌 ..."
```

本次启动之后 `ui_error` 计数为 0（M0 的字体报错已由 `get-system-fonts` 实现消除）。

**结论**：渲染层已经能通过本地 API 拿到真实数据并渲染首页；点击歌单页、搜索页的数据链路可用。
播放还没接（M2）。

**未验证**

- 扫码登录全流程（需要人拿手机扫一次）。
- VIP 歌曲与下载链接（`/song/download/url/v1` 未接，M6 处理）。
- 登录后「每日推荐/我喜欢的」等需要 cookie 的接口。

**已知差异**

- Rust 版把「未登录」映射成 HTTP 401（响应体 `code=301`），已在 `request.ts` 里把 301/401 一并当登出处理。
- `/song/url/v1` 用 v0 接口 + 码率映射兜底，音质档位语义略有差异（`hires` 与 `sky` 都按最高码率要）。

## M2 原生播放内核（2026-12-03）

**范围**：Rust 侧播放内核（HTTP Range 流式读取 + symphonia 解码 + rodio/cpal 输出 + 10 段 EQ +
设备枚举/切换 + 进度事件）；渲染层 `audioService` 改为内核适配层，`preloadService` 改为元数据探测；
删除 howler/tunajs 与死代码 `eqService.ts`。

**命令与结果**

| 步骤 | 命令 | 结果 |
| --- | --- | --- |
| 前端类型 | `pnpm typecheck` | 退出码 0 |
| 前端构建 | `pnpm build` | 退出码 0（25.4 s） |
| Rust 检查 | `cargo clippy --all-targets -- -D warnings` | 退出码 0 |
| 内核单测 | `cargo test --bin amp-tauri` | `3 passed`（EQ：直通、低频 +12 dB 增益、旁路） |
| 格式 | `cargo fmt --check` | 通过 |
| release 构建 | `pnpm tauri build --no-bundle` | 退出码 0（7 min 22 s） |

**内核自检（`docs/logs/m2-dev.log`，`AMP_AUDIO_SELFTEST=1`）**

```
[selftest] 曲目 id=509781655 url=http://m702.music.126.net/...
[audio] 输出流已打开 sr=48000 ch=2
[selftest] play ok 时长=45000ms 采样率=48000 声道=2
[selftest] 进度推进 2.99s -> 4.94s（差 1.95s，应接近 2s）
[selftest] seek 到 30.0s，实际 30.98s
[selftest] 暂停后位置应不动 31.00s -> 31.00s
[selftest] 恢复后位置 31.98s
[selftest] EQ/音量下发后位置 32.98s（仍在推进说明链路未断）
[selftest] stop 后状态 {"durationSecs":0.0,"paused":false,"playing":false,"positionSecs":0.0,"rate":1.0,"url":null}
```

**渲染层适配层联调（`scripts/audio-adapter-test.mjs`，CDP 驱动真实页面）**

```
PASS  audioService.play 成功  {"ok":true,"duration":45,"state":"loaded"}
PASS  进度推进  2s 内推进 2.01s（dur=45.0s, playing=true）
PASS  seek 到 20s  实际 21.29s
PASS  暂停冻结位置  21.29s -> 21.29s
PASS  恢复播放  位置 21.29s -> 23.29s
PASS  EQ/音量下发后继续播放  位置 23.29s -> 25.07s
PASS  设备枚举  [{"deviceId":"0","label":"XG27UCGR (NVIDIA High Definition Audio)","isDefault":false}, ...]
PASS  停止后清空  {"sound":null,"playing":false}
联调通过
```

**播放不依赖渲染进程（崩溃测试）**

`AMP_AUDIO_STATUS_FILE` 让内核每 250 ms 落一次状态；在播放中强杀本应用的 WebView2 渲染进程
（`msedgewebview2.exe --type=renderer`，命令行含 `com.amp.tauri`）后继续读状态文件：

```
杀渲染进程前： playing=true positionSecs=13.67 durationSecs=45
杀渲染进程后： playing=true positionSecs=26.39
再等几秒：     playing=true positionSecs=41.60
```

页面随后由 WebView2 自动重建（日志里出现新的 `page-load` / `shim ready`），播放从未中断。

**release 构建占用（自检模式，播放中采样 6 s）**

| 状态 | Rust 主进程 CPU | 工作集 |
| --- | --- | --- |
| 播放中 | 0.26 % 单核 | 43.1 MB |
| 播放停止后静置 | 0.26 % 单核 | 41.5 MB |

解码线程开销可以忽略，播放期间的主进程 CPU 与空闲态基本一致；界面开销仍在 WebView2 进程中
（见 `docs/performance.md`）。

**结论**：播放链路（拉流、解码、输出、跳转、暂停/恢复、EQ、设备枚举、停止）在真实歌曲上全部通过；
播放只依赖 Rust 线程，渲染层崩溃或重载都不影响。

**未验证**

- 耳朵听感：环境里没有音频回放通道可确认「确实有声音」，只验证到输出流打开、采样时钟推进、
  状态机正确。
- 连续播放 1 小时的 CPU/内存曲线；长播与弱网下的缓冲策略（当前 6 MiB 窗口，无重试退避）。
- 切设备后的实际出声（枚举与重建链路已跑通，但没有逐个设备试听）。
- 本地音乐 `local://`、VIP 歌曲、`unblock` 音源（M6/M7）。
- 播放中解码失败的错误事件：内核目前只有 `end` 与命令返回的错误，没有中途 `<error>` 事件
  （弱网断流会被当成播完，M4 补）。

**已知差异**

- 播放速率用 rodio 的 `Speed`（改声明采样率、由输出端重采样），变速时音高随之变化，
  与 HTMLAudioElement 的 `playbackRate` 行为一致；EQ 在变速前处理，频段中心不随速率漂移。
- 每次跳转会重新建立 HTTP 连接（约 0.2–0.5 s），不是原地 seek。

## M4 桌面外壳与后台策略（2026-12-03）

**范围**：托盘（菜单/提示/点击）、关闭语义（隐藏到托盘 vs 退出）、单实例、窗口状态记忆、迷你模式、
全局快捷键（原生 `RegisterHotKey`）、`mini-tray`/`mini-window`/`resize-*`/`update-play-state`/
`update-current-song` 等通道接通、后台策略（默认隐藏即销毁 WebView）、界面重建与内核播放接管。
同时修掉一个真实 bug：外层覆盖路由 `/song/url/v1` 没有 CORS 头，渲染层取播放地址时一直
Network Error（之前只在命令行验证过接口）。

**命令与结果**

| 步骤 | 命令 | 结果 |
| --- | --- | --- |
| Rust 检查 | `cargo clippy --all-targets -- -D warnings` | 退出码 0 |
| 单测 | `cargo test --bin amp-tauri` | `5 passed`（EQ 3 + 快捷键解析 2） |
| 前端类型 | `pnpm typecheck` | 退出码 0 |
| 前端构建 | `pnpm build` | 退出码 0 |

**启动日志（`docs/logs/m4-dev.log`）**

```
[api] listening on http://127.0.0.1:30488
[tray] 托盘已创建
[shortcuts] 全局快捷键 期望 4 条，失败 0 条 []
[window] 主窗口已创建 1200x780
[amp] config=C:\Users\15716\AppData\Roaming\com.amp.tauri\config.json api_port=30488
```

**行为实测（CDP 驱动真实页面）**

| 场景 | 结果 |
| --- | --- |
| 迷你模式 | `mini-window` 后 `innerWidth×innerHeight = 340×64`，路由 `#/mini`，store `isMiniMode=true` |
| 展开播放列表 | `resize-mini-window(true)` → 340×400 |
| 退出迷你 | `restore-window` → 回到 1200×780、路由 `#/`、`isMiniMode=false` |
| 隐藏到托盘 | `mini-tray` → 窗口隐藏，随后 WebView2 进程数 0（销毁策略生效） |
| 从托盘恢复 | 第二次启动单实例唤起：窗口重建、页面重新加载、内核播放未中断 |
| 单实例 | 再启动一个进程 0.7 s 内退出，已有实例日志 `[single-instance] 已有实例在运行，唤起主窗口` |
| 关闭即退出 | `close-window` 后 `amp-tauri` 进程数 0 |
| 窗口状态记忆 | `resize-window 1000×700` → `config.json#windowState` 落盘；重启后日志 `[window] 主窗口已创建 1000x700` |
| 快捷键配置往返 | `shortcuts:get-config` 返回 7 个动作；`shortcuts:validate` 对默认配置 `hasBlockingIssue=false`，把 togglePlay 改成 `Alt+F4` 后返回 `reason=reserved` |
| 事件形状 | `global-shortcut` / `mini-mode` 监听器收到 `(event, payload)`，payload 正确 |

**后台内存（窗口 1000×700，进程树工作集/私有）**

| 状态 | 进程数 | 工作集 | 私有内存 |
| --- | --- | --- | --- |
| 可见 | 8（1 主进程 + 7 WebView2） | 587.5 MB | 469.6 MB |
| 隐藏 + 销毁界面 | 1（只有 Rust 主进程） | 60.9 MB | 20.9 MB |

**界面重建与播放接管（`docs/logs/audio-status-m4.json`）**

```
隐藏前内核 pos=12.87s playing=True
隐藏后（WebView2 进程数 0）内核 pos=23.34s playing=True
唤起后内核 pos=36.24s playing=True
重建后页面：bootAudio.playing=true, bootSong="晴天 (原唱 周杰伦)",
            adopted=true, soundPlaying=true, pos=36s, storePlay=true, hash=#/
```

**结论**：托盘、单实例、迷你模式、窗口状态、快捷键、关闭语义都按上游行为接通；
「隐藏即销毁」把后台占用从 587 MB 压到 61 MB，且重建后界面直接接管正在播放的内核，不重放。

**未验证**

- 托盘菜单与图标的真实鼠标操作（需要桌面操控授权）、托盘右键菜单在不同 DPI/多屏下的表现。
- 全局快捷键的实际按键触发：只验证到 `RegisterHotKey` 注册成功（4 条、0 失败），没有模拟按键。
- 语言子菜单切换后渲染层文案是否实时刷新（事件已发，未逐语言点验）。
- `set.backgroundMode` 的 `suspend` / `keep` 两个分支本轮没再复测（`suspend` 在 M2 前测过）。
- ~~系统媒体控制（SMTC）与媒体键~~：已在 M4 收尾里补上，见下一节。

**已知差异**

- 托盘菜单只有中/英两套文案（上游五语言），其余语言回退英文。
- 快捷键服务端校验覆盖「格式非法 / 同 scope 冲突 / 系统保留键」，没有实现上游的按键录制态差异逻辑。
- 界面被销毁驻留时：托盘/快捷键的播放/暂停已改成直接操作内核；上一首/下一首/收藏仍依赖渲染层队列，
  没有接收者，这条链路 M5 一起补。
- 暂停状态下隐藏再重建也验证过：能接管暂停中的内核（位置 126 s 保留，不重放）。

## M4 收尾：系统媒体控制（SMTC）

**范围**：接 Windows SMTC（媒体卡片 + 硬件媒体键）。`windows` crate 没有生成
`ISystemMediaTransportControlsInterop`，按 MIDL 手写互操作接口；SMTC 绑在自建的 1×1 隐藏宿主窗口上，
所以主窗口被后台策略销毁后媒体键仍可用；状态/元数据/时间线由 `amp-smtc` 线程每 400 ms 从内核同步。

**证据（`docs/logs/m5-smtc2.log`，`AMP_SMTC_DEBUG=1`）**

播放中，从系统侧读当前媒体会话：

```
[smtc-debug] {"appId":"amp-tauri.exe","title":"晴天 (原唱 周杰伦)","artist":"RyaVocal","playbackStatus":4,"isPlaying":true}
```

隐藏到托盘、WebView2 进程数 0 之后：

```
[smtc-debug] 界面已销毁
[smtc-debug] {"appId":"amp-tauri.exe","playbackStatus":4,"isPlaying":true,...}
```

（`playbackStatus 4` = Playing；会话按 appId 命中本进程，标题/歌手来自渲染层推给托盘的当前歌曲。）

**后台占用**：界面销毁 + SMTC 线程 + 隐藏宿主窗口，主进程工作集 65.2 MB（加 SMTC 前后差约 2 MB）。

**未验证**

- 硬件媒体键的真实按键：SMTC 已注册、`ButtonPressed` 回调已挂，但没有模拟按键；需要真按一次
  （播放/暂停/上一首/下一首）确认。
- 系统媒体卡片的封面缩略图与拖动定位：缩略图没接（先不传），定位请求没回灌。

**已知取舍**

- SMTC 用隐藏宿主窗口而非主窗口，换来后台可用；代价是多一个不可见的 Win32 窗口（无 WebView，内存可忽略）。

## M5 桌面歌词窗与后台队列（2026-12-03）

**范围**：独立歌词窗（透明/无边框/置顶/不占任务栏/鼠标穿透/位置记忆）、托盘「桌面歌词」开关、
歌词进度改由内核驱动；界面被后台策略销毁后，托盘与媒体键的上一首/下一首改由 Rust 按队列镜像
自行解析播放；界面重建后以 Rust 的队列索引为准接管，不再回放 localStorage 里的旧歌。

**新增与改动的文件**

| 位置 | 内容 |
| --- | --- |
| `src-tauri/src/desktop/lyric.rs`（新） | 窗口创建/位置记忆/穿透/拖动/通道转发，托盘勾选联动 |
| `src-tauri/src/desktop/queue.rs`（新） | 队列镜像（songs/index/level/cookie）、后台切歌、`snapshot` 快照 |
| `src-tauri/src/desktop/{tray,mod,window}.rs` | 托盘菜单项；`dispatch_action` 接上/下一首；`restore-window` 在窗口已销毁时重建 |
| `src-tauri/src/main.rs` | `ipc_send` 兜底通道改走专用队列线程；`ipc_invoke` 改 async + `spawn_blocking`；bootstrap 注入 `queue`；`AMP_DEBUG_IPC` 排障通道 |
| `src/renderer/services/queueMirror.ts`（新）等 | 队列同步、歌词窗内核进度、重建恢复（补丁 18–22） |

**顺带修掉的三个真 bug**（都是本轮实测才暴露的）

1. 在界面线程上同步创建 WebView2 窗口会把消息泵锁死：`open-lyric` 一发整个应用卡住、invoke 永不返回。
   `run_on_main_thread` 在界面线程上会当场嵌套执行，所以建窗类通道改走专用队列线程。
2. 窗口已被销毁时 `restore-window` 什么都不做（`exit_mini_mode` 拿不到窗口就直接 return），
   从歌词窗/迷你条点「恢复」没反应。
3. `show_main_window` 在界面线程上调用 `run_on_main_thread` 会嵌套建窗卡死；改成先起一次性线程再投递。
   第 4 条并发风险也一并处理：`ipc_invoke` 原先是同步命令，外挂音源最坏 3×8 秒、整目录扫描都会卡界面。

**实测（`docs/logs/m5-verify.mjs`，CDP 驱动真实窗口）9/9**

```
PASS  open-lyric 打开了歌词窗  "http://127.0.0.1:1420/index.html#/lyric"
PASS  歌词窗页面已挂载  {"hash":"#/lyric","nodes":312,"w":800,"h":200}
PASS  歌词窗路由正确
PASS  歌词窗就绪后主窗口收到 lyric-window-ready  {"ready":2}
PASS  歌词窗渲染出了歌词行  {"rows":64,"sample":["晴天 (原唱 周杰伦)","词：周杰伦","曲：周杰伦"]}
PASS  穿透与置顶切换后窗口仍在
PASS  歌词窗 control-back 传到主窗口  ["playpause"]
PASS  close-lyric 关掉了歌词窗
PASS  主窗口收到 lyric-window-closed  {"closed":2}
```

**实测（`docs/logs/m5-queue.mjs`）14/14**，关键证据：

```
PASS  内核开始播放第一首  {"durationMs":270738}
PASS  主窗口已被销毁（后台只剩歌词窗）
PASS  后台切歌后仍在播放  {"pos":3.73,"playing":true}
PASS  播放地址换成了第二首
PASS  当前歌曲信息已更新为第二首  509781655
PASS  后台「上一首」回到第一首  2668397359
PASS  主窗口已重建
PASS  重建后队列索引以 Rust 为准  {"queueIndex":0,"bootAudio":true,"nowPlayingId":2668397359,"storeSongId":2668397359,"storePlaying":true}
```

对应日志：`[debug] dispatch nexttrack` → `[queue] 后台切歌成功 index=1 id=509781655` →
`[debug] dispatch previoustrack` → `[queue] 后台切歌成功 index=0 id=2668397359` → `[window] 界面已重建`。

**未验证**

- 托盘菜单与歌词窗图标按钮的真实鼠标点击（需要桌面操控授权）；媒体键真按仍未做。
- 多显示器 / 不同 DPI 下的歌词窗拖动与位置记忆、跨重启恢复。
- 歌词窗锁图标（`set-ignore-mouse`）的真实穿透手感：只验证了调用不报错、窗口仍在。

**已知取舍**

- 后台切歌只支持网易云曲目；本地文件与其它音源需要渲染层解析链路，界面不在时跳过并打日志。
- 后台切歌不写 localStorage：界面重建靠 `bootstrap.queue` 回填；但后台切歌后直接退出应用再冷启动会回到旧歌。
- 队列 payload 未带播放模式，后台「下一首」按循环推进。
- 界面销毁、歌词窗仍开着时切歌：歌词文本要等主窗口重建补推后才更新（内核只有音频没有歌词）。
- 界面不在时的「收藏」动作没有接收者，只打一行日志。

## M6 下载与本地曲库（2026-12-03）

**范围**：下载队列（进度/完成/失败事件、直链重取、`.part` 临时文件、标签与封面写入、歌词另存、
已下载记录与删除）、本地曲库扫描与元数据解析、磁盘缓存统计/清理/切目录、文件夹选择与打开目录；
播放内核补上本地文件直读（`local:///`）。

**实测（`docs/logs/m6-verify.mjs`）12/12**

```
PASS  get-downloads-path 返回目录  "C:\\Users\\15716\\Downloads"
PASS  scan-local-music-with-stats 扫到文件  {"count":1,...}
PASS  parse-local-music-metadata 读出时长/采样率  {"duration":1000}
PASS  下载完成事件到达  {"filename":"AMP下载测试-晴天.mp3","size":6499053,"path":"C:\\Users\\15716\\Downloads\\晴天 (原唱 周杰伦) - RyaVocal.mp3"}
PASS  进度事件有推送  {"progress":100,"loaded":6499053,"total":6499053}
PASS  get-downloaded-music 里出现刚下载的歌  {"count":1,"keys":["al","ar","downloadTime","filename","id","lyric","name","path","picUrl","size","type"]}
PASS  下载文件真的落盘了
PASS  resolve-cached-music-url 能处理已下载文件
PASS  删除后列表不再包含该歌
PASS  get-disk-cache-stats 返回统计字段  ["cleanupPolicy","directory","enabled","lyricFiles","lyricSizeBytes","maxSizeMB","musicFiles","musicSizeBytes","totalFiles","totalSizeBytes","usage"]
PASS  歌词缓存写入后能读回
```

本地元数据字段与 `types/localMusic.ts#LocalMusicMeta` 逐一核对（9 个字段全一致）：

```
{"album":"未知专辑","artist":"未知艺术家","cover":null,"duration":1000,
 "filePath":"…\\测试音源 01.wav","fileSize":16044,"lyrics":null,"modifiedTime":…,"title":"测试音源 01"}
```

**本地文件播放实测**（`m7-verify.mjs` 后半段，同一个内核）：

```
PASS  audio_probe 能读本地文件时长  {"channels":1,"durationMs":20000,"sampleRate":44100}
PASS  audio_play 接受 local:/// 地址
PASS  本地文件播放进度在走  {"pos":2.18,"playing":true}
PASS  本地文件可以 seek  {"seek":{"positionSecs":8},"pos":9.19}
PASS  本地文件可以暂停  {"playing":false,"pos":9.22}
```

**未验证**

- 原生文件夹选择对话框（`select-directory`）与「在资源管理器打开」的真实交互：前者会弹系统窗口、后者会开窗口，属于桌面可见动作，未自动测。
- flac/m4a/ogg 的标签与封面写入、超大曲库（上千文件）首次解析耗时可接受性。
- 磁盘缓存的「命中」逻辑本轮未实现（`musicEntries` 恒为空、`cached` 恒为 false），只做了统计/清理/切目录。

**已知差异**

- 下载记录放 `media/downloads.json`（上游塞在 `config.json` 顶层）：记录里带歌词对象，混进主配置会让每次读写配置都变重。
- 删除已下载歌曲时会连带删除同名 `.lrc`（上游只删音频）；封面 >4 MiB 不嵌入（没有图像压缩依赖）。
- `clear-audio-cache` 实际只清理历史版本可能残留的缓存文件：内核直接 HTTP 流播放，没有上游那层音频缓存目录。
- `get-downloads-path` 优先返回配置里的目录，未配置才是系统下载目录。

### M6 补：音频磁盘缓存命中（2026-12-03）

**范围**：内核取流层边读边落盘、缓存索引登记、命中时直接读本地文件；统计与清理纳入真实文件。
缓存 key 用「归一化后的稳定路径」做 SHA-1（网易云直链剥掉主机、时间戳、随机段与签名 query），
取不到稳定路径时退回渲染层登记的 `song:<id>`；命中要求文件存在且大小与索引一致。

**实测（`docs/logs/m6m7-extra.mjs`）**

```
PASS  首次取址时 cached 为 false
PASS  第一次播放后缓存里出现音频文件  {"before":{"files":0,"bytes":0},"after":{"files":1,"bytes":2792011}}
PASS  缓存字节数真实增长
PASS  两次取址的直链不同（签名每次变）
PASS  第二次取址 cached 为 true（key 稳定）
PASS  第二次播放能开始（命中本地文件）  {"startMs":21,"durationMs":69730}
```

第一次播放 69.7 秒的曲子，播完后缓存文件 2.79 MB；第二次渲染层拿到的是**另一个签名地址**，
仍然命中同一缓存，起播 21 ms（不再建 HTTP 连接）。

打包版复测（同一个缓存目录、另一份二进制）：`resolve-cached-music-url` 一开始就返回 `cached:true`
（开发期写入的缓存被 release 包直接沿用，说明缓存跨进程/跨构建有效），起播 14 ms；远程控制
7 项全通过。

**未验证 / 已知取舍**

- 半成品不续传：首播中途切歌或拖动进度会丢弃 `.part`，下次从头缓存（代码里刻意如此，避免脏数据）。
- 首播期间 seek 会放弃本首缓存（第二次起是本地文件，seek 正常）。
- `song:<id>` 兜底不区分音质；路径稳定优先，换音质正常分 key。

## M7 扩展能力与外挂音源（2026-12-03）

**范围**：lx-music 脚本 HTTP 代理（异步事件回填 + 取消）、自定义音源插件/lx 脚本导入与落盘、
网易云登录窗（cookie 转发）、自动更新检查与下载、远程控制配置、语言切换、通知降级、GPU 加速开关、
重启；外挂音源（unblock）用 Rust 直连酷我/咪咕/酷狗，替代上游 `@unblockneteasemusic/server`。

**实测（`docs/logs/m7-verify.mjs`）14/14**

```
PASS  lx-music-http-request 立即回执  {"accepted":true,"requestId":"m7-test-…"}
PASS  lx 代理返回响应事件  {"code":200,"error":null}
PASS  lx 代理拿到了本地 API 的响应体
PASS  更新检查通过事件回报状态  {"status":"error","msg":"未配置更新源：请在设置里填写更新仓库（owner/repo）"}
PASS  get-remote-control-config 返回配置对象  ["allowedIps","enabled","port"]
PASS  update-remote-control-config 写入后能读回  {"enabled":true,"port":34567}
PASS  change-language 触发 language-changed 事件  ["en-US"]
PASS  update-gpu-acceleration 触发事件  [false]
PASS  show-notification 不抛错
PASS  本地文件播放（探测/播放/seek/暂停，见 M6）
```

**外挂音源实测**（开发过程中的命令行与隔离冒烟，12/12 组合解析成功）

```
kuwo: 起风了 OK 536ms size=3939864 | migu: 起风了 OK 509ms size=5215087 | kugou: 起风了 OK 372ms size=5182475
kuwo: 海阔天空 OK … | migu: 海阔天空 OK … | kugou: 海阔天空 OK …
不存在的歌 -> None 1886ms（三平台各自失败，无 panic）
```

三条平台直链在**不带 UA、不带 Referer** 的情况下都能 `HTTP 206` 分片下载（前 64 KiB 魔数为
`ID3` 或 MPEG 帧头），所以播放内核的取流层不需要加请求头支持。

**未验证**

- 插件导入（`import-custom-api-plugin` 等）会弹原生文件对话框，未自动测；落盘与返回值结构只做了代码级核对。
- 登录窗能否真的从 WebView cookie 里拿到 `MUSIC_U`（需要真人扫码，且登录窗口交互属桌面可见动作）。
- 完整的「VIP 歌 → 外挂音源换源 → 界面点播出声」链路：只分别验证了换源解析与本地文件播放。
- 自动更新下载安装包（网络到 GitHub 不通时会走错误分支，未测成功路径）。

**已知缺口**

- 自动更新的「安装」一步未接（只到下载完成），且默认没有发布仓库：检查更新会明确回报「未配置更新源」。
- 系统通知降级为托盘提示；远程控制只做了配置持久化，没有服务端与手机端页面。
- 外挂音源 `pyncmd` 平台不可用（没有公开接口）；`br` 固定 128000；VIP 曲目可能只返回试听片段。
- lx 音源代理统一按 `Accept-Encoding: identity` 发请求（没有开 gzip 解压特性）。
- 退出时 `restart` 通道未做端到端实测（会重启应用，属可见动作）。

### M7 补：远程控制服务端（2026-12-03）

**范围**：`ext/remote.rs` 用 axum 在独立端口（默认 31888，`config.remoteControl.port`）起局域网服务，
绑 `0.0.0.0`：`GET /` 返回内嵌的手机控制页（`assets/remote-control.html`，深色移动端，封面/歌名/
可拖动进度条/播放控制/音量，500 ms 轮询状态）、`GET /api/state` 返回状态快照、
`POST /api/control` 接受 `playpause|next|prev|seek|volume`。播放/切歌走 `dispatch_action`（与托盘、
媒体键、歌词窗同一条路径），进度/音量直接操作内核。`allowedIps` 空数组放行同局域网，非空按精确 IP
匹配；开关或端口变化后自动重启/停止服务，端口占用只记日志不崩。

**实测（`docs/logs/m6m7-extra.mjs`）**

```
PASS  远程控制服务已经监听并返回状态  ["album","artist","cover","durationSecs","ok","paused","playing","positionSecs","queueLength","title","volume"]
PASS  远程控制页面能打开（HTML）  {"bytes":14946}
PASS  状态里带当前歌曲与时长
PASS  远程 seek 接口返回新状态  {"pos":20}
PASS  远程 seek 真的改了内核进度  {"pos":20}
PASS  远程播放/暂停真的切了内核状态  {"playing":true}
PASS  关掉开关后端口不再响应
```

**未验证 / 已知缺口**

- 手机真机：需要同一 WiFi（本机防火墙可能弹入站授权），未实测；也未测「主窗口已销毁（托盘驻留）」时远程控制是否照常。
- 没有 SSE，页面靠 500 ms 轮询状态（`axum::Sse` 需要 `futures` 依赖，未引入）。
- 音量回显：内核 `status()` 目前不带音量，远程页初始显示 100%，桌面端拖音量不会同步到手机页。
- 无 token 鉴权，只靠 IP 白名单 + 局域网隔离。

## M8 安装包与发布准备（2026-12-03）

**范围**：应用图标换成上游真图标（`pnpm tauri icon`）、NSIS 打包元数据、CSP 收紧、许可证与归属文件、
打包文档；release 包端到端冒烟。

**配置**

- `tauri.conf.json`：`publisher/copyright/category/shortDescription/longDescription`，
  把 `LICENSE.upstream` 与 `NOTICE.md` 作为安装包资源；NSIS `currentUser` + 简中/英文、自定义安装图标。
- CSP（原来 `null` 全放行）：

```
default-src 'self'; script-src 'self' blob:; style-src 'self' 'unsafe-inline';
img-src 'self' data: blob: http: https:; media-src 'self' data: blob: http: https:;
font-src 'self' data:; connect-src 'self' ipc: http://ipc.localhost http: https:;
worker-src 'self' blob:; frame-src 'none'; object-src 'none'; base-uri 'self'; form-action 'self'
```

**release 包实测（`docs/logs/m8-release-check.mjs`）14/14**

```
PASS  打包版界面已挂载  {"href":"http://tauri.localhost/#/","nodes":1012,"buttons":60,"hasShim":true}
PASS  兼容层在生产协议下生效
PASS  生产包能取到播放地址（CSP 允许本地 API）
PASS  生产包内核开始播放  {"durationMs":270738}
PASS  生产包播放进度在走  {"pos":2.5}
PASS  生产包能开桌面歌词窗 / 渲染出歌词 / 能关掉歌词窗
PASS  生产包 get-downloads-path / get-downloaded-music / 磁盘缓存统计正常
PASS  生产包 lx 音源代理可用  {"code":200}
PASS  生产包更新检查有明确结论  {"status":"error","msg":"未配置更新源…"}
PASS  生产包没有 CSP 违规报错  []
```

**未验证**

- 安装包文件的安装/卸载实测：不在这台机器上真装（会写注册表、建快捷方式，属系统级可见动作）。
- 代码签名（无证书），装包时 SmartScreen 会提示未知发布者。

**产物**

| 项 | 值 |
| --- | --- |
| NSIS 安装包 | `src-tauri\target\release\bundle\nsis\AMP Tauri_0.1.0_x64-setup.exe`，5,667,883 字节 |
| 主程序 | `src-tauri\target\release\amp-tauri.exe`，13,402,112 字节 |
| 构建耗时 | Vite 10.8 s + release 编译 3 min 23 s + NSIS ~10 s（增量；首次全量约 8 min） |
| Rust 警告 | 0 |

**已知缺口**

- 打包走本地 NSIS（`NSIS_PATH`）+ 离线工具链：`tauri build` 默认会去 GitHub 下载 NSIS，本机直连超时。
- 自动更新安装端未接（见 M7）。

## 界面清理与登录/动效修复（2026-12-04）

**范围**：去掉上游的推广与捐赠入口（捐赠弹层、公众号/收款码、欢迎下载页、设置里的「捐赠支持」、
搜索栏咖啡按钮、标题栏「下载桌面版」、上游 GitHub/官网更新跳转、页面 SEO 与作者元数据）；
补齐应用内扫码登录（本地 API 三个接口形状与二维码图片）；按用户反馈修「歌词一直滚动」、
搜索框展开卡顿与类型下拉误触、登录页切 tab 卡顿；关于页写清与上游的关系。

**界面清理**（逐项实测）

| 位置 | 结果 |
| --- | --- |
| 启动后同意免责声明 | 不再弹捐赠/公众号二维码（`img` 里没有任何 alipay/wechat/gzh 资源） |
| 主界面 / 标题栏 | 文案里没有「捐赠/打赏/赞赏/喝咖啡/公众号/收款码/下载桌面版/立即下载」 |
| 设置页导航 | 只剩 基础/播放/应用/网络/系统/关于，没有「捐赠支持」 |
| 关于页 | 显示「与上游的关系」「许可证」「上游项目」，写明「非上游官方版本」，去掉「点个 star」「官网更新」 |

**扫码登录**（原来应用内二维码是空的）

```
GET /login/qr/key    → {"code":200,"data":{"unikey":"395776f2-…"}}      # 补了 data 包装
GET /login/qr/create → {"data":{"qrimg":"data:image/svg+xml;base64,PD94bW…","qrurl":"https://music.163.com/login?codekey=…"}}
登录页渲染           → 页面上二维码图片 1 张（data:image 形式），文字「扫码登录 / 使用APP扫码登录 / 刷新二维码」
```

外部登录窗（`open-login` 打开 music.163.com 登录页）实测同样能显示官方二维码，两条登录路径都可用。

**动效与误触**（CDP 驱动真实窗口采样）

| 项 | 修前 | 修后 |
| --- | --- | --- |
| 搜索框展开宽度 | 240→364 px 平滑，然后一帧跳到 824 px（tabs 离场占位让出空间） | 240→827 px 单调推进，单帧最大跨度 42 px |
| 搜索类型下拉 | `trigger="hover"`：鼠标划过搜索框右侧就弹（误触） | 悬停弹出 0 个菜单；点击 chip 弹出 5 个选项 |
| 登录方式切换 | 置空 150 ms + 切换 + 50 ms + animate.css 0.3 s×2 ≈ 0.8 s，中间有空白帧 | 直接切换 + 0.16 s CSS 过渡，实测 21 ms 内内容就位 |
| 歌词当前行 | 主窗口推送与内核轮询抢时间源，索引 1↔0↔2 来回跳（表现为一直滚动） | 索引单调推进（采样 1,1,1,1,1,1,2,2,2,2,2,2,2,3），只随内核进度前进 |
| 播放控制台报错 | 每次播放都报 `更新媒体会话元数据时出错: reading 'album'` | 新日志里该报错为 0 |

**未验证**

- 真机扫码登录（需要手机扫一次，桌面操控与账号操作未自动化）。
- 动效「手感」只能在真窗口里主观确认；上面给的是宽度/耗时/索引的客观采样。
- 其它语言下的关于页文案：只补了 zh-CN 与 en-US，其余语言回退到 zh-CN。

## 品牌与图标（2026-12-04）

**范围**：按用户提供的新 logo（几何四色图形 SVG）重做整套应用图标与界面里的图标位；
项目改名为 **Auralis**（`tauri.conf.json#productName`、窗口标题、托盘提示、页面标题、
`document.title`、关于页文案、README/NOTICE/LICENSE、`package.json`）。

**实测**

| 项 | 结果 |
| --- | --- |
| 图标生成 | `pnpm tauri icon branding/logo.svg` → 32/64/128/128@2x/512 PNG、`icon.ico`（多尺寸）、`icon.icns`、Store/Android/iOS 全套覆盖 |
| 侧栏图标 | `.app-menu-logo img` 的 `src` 为内联化的 `logo.svg`，`naturalWidth=1024`（确实加载成功） |
| 窗口标题 | `document.title = "Auralis - 不可解"`，标题栏文案 `Auralis` |
| 安装包 | `Auralis_0.1.0_x64-setup.exe`，5,474,222 字节（5.22 MiB）；FileVersion/ProductVersion `0.1.0`、ProductName `Auralis`、LegalCopyright 已带 `Auralis contributors` |
| 升级影响 | `identifier` 保持 `com.amp.tauri`，配置目录与下载/缓存路径不变（旧设置不丢）；安装目录/快捷方式/卸载项从 `AMP Tauri` 变为 `Auralis`，旧版本需先卸载 |

**未验证**

- 真装一遍安装包看图标/快捷方式（属系统级可见动作，未自动执行）。
- 托盘图标：托盘走 `default_window_icon()`（即 exe 内嵌 ico），换 ico 后理论上一致，未截图确认。
