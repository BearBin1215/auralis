# 架构

> 状态：现行｜最后核验：2026-12-07｜取代：—

## 分层

| 层 | 位置 | 职责 |
| --- | --- | --- |
| 渲染层 | `src/renderer`、`src/i18n`、`src/shared` | 上游 Vue 3 界面与业务逻辑，通过 Electron 兼容层调用 Tauri 命令 |
| 兼容层 | `src-tauri/assets/preload_shim.js` | 把 Electron 渲染层的进程通信 API `ipcRenderer`（send/invoke/on/sendSync）映射成 Tauri 命令与事件 |
| 桥接/命令 | `src-tauri/src/main.rs` | 命令注册、IPC 分发、启动流程、外链校验 |
| 播放内核 | `src-tauri/src/audio` | rodio + symphonia，HTTP Range 流或本地文件读取、EQ、变速 |
| 桌面外壳 | `src-tauri/src/desktop` | 窗口、托盘、快捷键、SMTC、桌面歌词窗、后台队列 |
| 媒体层 | `src-tauri/src/media` | 下载队列、本地曲库、磁盘缓存、路径校验 |
| 扩展层 | `src-tauri/src/ext` | LX 音源代理、插件导入、登录窗、更新、远程控制 |

## 线程与窗口纪律（硬规则）

1. **所有 rodio/cpal 对象只在一条 `amp-audio` 线程里**。命令通过 mpsc 送进去，每条命令有超时；窗口隐藏、销毁甚至崩溃都不影响播放。
2. **不要在 UI 线程上同步创建 WebView2 窗口**。在界面线程上调用 `run_on_main_thread` 时，闭包会立即嵌套执行而不是排队，嵌套里建窗口会把消息泵锁死（历史上打开歌词窗/恢复主窗口都会卡死）。所有建窗都从别的线程投递。
3. **托盘/媒体键动作先判断渲染层是否可用**（窗口存在、未被 `TrySuspend` 挂起，且主窗口已通过 `renderer:ready` 完成接管），不可用就由 Rust 直接操作内核或后台队列。
4. **后台队列是渲染层的镜像**：渲染层通过 `queue:sync`（invoke；列表没变时只发索引等轻量字段）同步歌曲列表、索引、音质、cookie、播放模式与私人 FM 标记；界面销毁后 Rust 据此在播完时自动续播、响应托盘切歌。
5. **播放提交串行化**：前台 `audio_play` / `audio_stop`、后台切歌、定时关闭暂停共用 `desktop/playback.rs` 的提交锁与 generation；当前台接管时 generation 前进，旧请求与后台未提交动作一并作废。
6. **配置写盘串行化**：所有写者共用一把进程级锁 + 唯一临时文件，避免并发写坏 `config.json`（写坏会导致下次启动回退默认值）。

## 后台策略

| 模式 | 行为 | 占用 |
| --- | --- | --- |
| `destroy`（默认） | 隐藏即销毁 WebView，只留 Rust 进程与音频线程 | 约 45 MB |
| `suspend` | 保留窗口并 `SetIsVisible(false)+TrySuspend` | 数百 MB，界面恢复较快 |
| `keep` | 只隐藏窗口 | 与前台一致 |

切换方式：改 `%APPDATA%\com.amp.tauri\config.json` 的 `set.backgroundMode`（暂无界面入口）。

## 关键数据流

- **播放**：渲染层 `audio_play` → 内核线程建解码链（数据源 → 解码器 → EQ/变速 → 输出流）→ 进度事件 `audio:event` 回流 → 渲染层/歌词窗更新。
- **后台续播**：内核检出「播完/异常中止」→ `handle_track_end` 按播放模式与私人 FM 标记决定重播、顺序推进、停止，或向本地 API 请求私人 FM 的下一首 → 更新托盘与 SMTC。
- **窗口重建**：建窗时把内核状态、队列快照、配置注入初始化脚本（`__AMP_BOOTSTRAP__`）供首屏使用；渲染层随后走「播放接管」流程与 Rust 对齐，再交回控制权，避免用本地旧状态盖掉后台播放。
- **播放接管**：渲染层先暂停队列与收藏镜像、暂不处理内核事件，读取 `renderer:state` 快照，重建列表、定时器与播放状态，再携带内核 `revision` 调用 `renderer:ready`；接管成功后重新启用镜像，接管期间暂存的后台动作（`pendingActions`）与收藏、历史变更随回复一并交回并按顺序执行。
- **输出设备恢复**：`audio/engine.rs` 统一处理前台、后台与暂停期间的设备变化，由输出错误回调或设备变化触发重建；系统默认输出每 2 秒检查一次，指定设备每 30 秒检查一次。重建期间保留歌曲、位置、倍速、音量和暂停状态，设备未就绪时重试；渲染层按 `recoveringOutput` 冻结进度，实际选择变化通过 `audio-output-changed` 同步。续播只同步内核实际状态，失败时不自动重新取址。
- **后台能力兜底**：收藏（`desktop/favorite.rs`）和听歌历史（`desktop/play_history.rs`）在界面销毁/挂起期间由 Rust 接管，渲染层通过 `favorite:sync` 同步镜像、界面重建时用 `favorite:take-changes` / `background-history:take` 取回变更并合并。定时关闭（`desktop/sleep_timer.rs`）反过来常驻 Rust：渲染层只在用户修改时提交 `sleep-timer:sync`，平时接收 `sleep-timer:state`，到期与曲数递减都由 Rust 执行。
- **本地 API**：`ncm-api-rs` 用 axum 在 `127.0.0.1:<api_port>` 起本地 HTTP 服务，渲染层的网易云请求都走它；端口占用时顺延，全部占用时应用照常启动，只是在线功能不可用。

## 安全边界

- 渲染层到原生的文件类通道只允许操作下载目录、缓存目录、应用数据目录与用户选择过的曲库目录；拒绝 UNC 与路径穿越。
- 外链只允许 http/https，统一交给系统浏览器；主窗口拦截非本地源导航。
- 不可信文本（歌名、ID3 标签、歌手简介、更新说明）按纯文本渲染，更新说明先过白名单净化再渲染。
- Cookie 只用于本地 API 与后台解析，日志与错误信息统一脱敏。
