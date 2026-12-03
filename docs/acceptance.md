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
