# Auralis

Auralis 是 Alger Music Player（[algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer)，MIT）的 Tauri 重写版（非上游官方发布）：
界面与业务逻辑沿用上游 Vue 3 渲染层，Electron 主进程用 Rust + Tauri 2 重写。

> 状态：M0–M7 完成，M8（安装包）收尾。界面加载、本地 NCM API、原生播放内核、托盘/迷你模式/全局快捷键/
> 系统媒体控制、桌面歌词窗、下载与本地曲库、外挂音源与扩展能力都已接通；
> 隐藏到托盘默认销毁 WebView，后台占用约 61 MB 且播放不中断，媒体键与歌词窗照常工作。
> 界面与业务逻辑版权归上游作者所有，本项目按 MIT 协议保留其声明；仅个人自用。

## 已实现

- 骨架：Tauri 2 建窗、注入 Electron 兼容层、配置文件读写、无 DevTools 时的自检通道
- 本地 NCM API：内嵌 `ncm-api-rs`（127.0.0.1，端口顺延），覆盖不可用的 `/song/url/v1`
- 播放内核（Rust）：HTTP Range 流式读取 + 本地文件直读、symphonia 解码、cpal 输出、10 段均衡器、
  输出设备枚举/切换；渲染层 `audioService` 只是适配层，窗口隐藏或 WebView 崩溃都不会打断播放
- 桌面外壳：托盘菜单、单实例、窗口状态记忆、迷你播放条、全局快捷键、系统媒体控制（SMTC，含硬件媒体键）；
  隐藏到托盘默认销毁 WebView（`set.backgroundMode` 可切 `suspend`/`keep`），重建后接管在播的内核
- 桌面歌词窗：透明置顶、不占任务栏、鼠标穿透、位置记忆；进度直接跟 Rust 内核，主窗口销毁后仍能跟唱
- 后台队列接管：界面销毁期间托盘/媒体键的上一首、下一首由 Rust 按队列镜像自己解析并播放
- 下载与本地曲库：下载队列（进度/失败事件、歌词与标签写入）、已下载列表与删除、目录扫描与元数据解析、
  磁盘缓存统计与清理
- 扩展能力：外挂音源（酷我/咪咕/酷狗，VIP 歌自动换源）、LX 音源脚本 HTTP 代理、自定义音源插件导入、
  网易云登录窗、更新检查（需自行配置发布仓库）、远程控制（手机浏览器控制播放）、语言与 GPU 开关
- 磁盘缓存：播放时边读边落盘，再播同一首直接读本地文件（命中判定带大小校验），统计/清理纳入真实文件

## 已知缺口

- 硬件媒体键没有真按过（SMTC 注册与回调已挂、系统侧会话已确认在播）；系统媒体卡片的封面缩略图与拖动定位未接。
- 自动更新的「安装」一步未接（只到下载），且默认没有发布仓库，检查更新会明确回报「未配置更新源」。
- 系统通知降级成托盘提示；远程控制没有 token 鉴权（只靠 IP 白名单 + 局域网隔离），音量回显在手机端不跟桌面端同步。
- 界面销毁期间的「收藏」动作没有接收者（仅打日志）；后台切歌只支持网易云曲目。
- 磁盘缓存首次播放中途切歌/拖进度会丢弃半成品（不续传）。
- 非 WAV 的本地文件（flac/m4a/ogg）未逐个实测；大曲库首次解析会占用几秒。
- 打包未做代码签名。

## 技术构成

- 前端：Vue 3 + naive-ui + Pinia + vue-router（上游代码，见 `UPSTREAM.md`）
- 外壳：Tauri 2 + WebView2
- 后端：Rust（NCM API、原生播放内核、窗口/托盘/快捷键/下载/本地曲库等）

## 开发

要求：Node 20+、pnpm 11、Rust（`rust-toolchain.toml` 已锁 `stable-x86_64-pc-windows-msvc`）、VS 生成工具、WebView2 运行时。

```bash
pnpm install
pnpm tauri dev
```

首次运行会编译 Rust 依赖（约 3–8 分钟），之后窗口里应出现 Alger 播放器界面。

前端单独调试（不带 Tauri 桥接，仅供样式排查）：

```bash
pnpm dev
```

构建安装包：

```bash
pnpm tauri build
```

## 排障

- `AMP_AUDIO_SELFTEST=1 pnpm tauri dev`：启动后自动取一首真实歌曲，跑一遍探测→播放→进度→跳转→暂停/恢复→EQ→停止，打印每一步结果。
- `AMP_AUDIO_STATUS_FILE=<路径>`：内核每 250 ms 把播放状态写进文件，用来验证窗口隐藏或渲染进程崩溃后播放是否继续。
- `AMP_SMTC_DEBUG=1`：每 5 秒打印系统侧媒体会话（appId/标题/播放状态），确认媒体卡片与媒体键的宿主会话在播。
- `AMP_DEBUG_IPC=1`：开放 `debug-dispatch`（模拟托盘/媒体键动作）与 `debug-now-playing`，没有桌面操控时也能验证「界面销毁后的媒体键行为」。
- `node scripts/audio-adapter-test.mjs`：应用带 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333` 启动后，在真实页面里联调渲染层适配层与内核契约。

## 目录

| 路径 | 内容 |
| --- | --- |
| `src/renderer` | 上游渲染层（改动见 `docs/patches.md`） |
| `src/i18n`、`src/shared` | 上游共享的国际化与类型 |
| `src-tauri` | Rust 后端与 Tauri 配置 |
| `docs` | 架构、补丁清单、验收与侦查记录 |
| `scripts` | 一次性侦查脚本（导入依赖、桥接清单） |

## 许可

上游代码 MIT，见 `LICENSE.upstream`。本项目新增部分同样按 MIT 发布。