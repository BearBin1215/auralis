# AMP Tauri

Alger Music Player（[algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer)，MIT）的 Tauri 版：
界面与业务逻辑沿用上游 Vue 3 渲染层，Electron 主进程用 Rust + Tauri 2 重写。

> 状态：M4（桌面外壳与后台策略）完成。界面加载、本地 NCM API、播放内核、托盘/迷你模式/全局快捷键/窗口状态都已接通；
> 隐藏到托盘默认销毁 WebView，后台占用约 61 MB 且播放不中断。
> 界面与业务逻辑版权归上游作者所有，本项目按 MIT 协议保留其声明；仅个人自用。

## 已实现

- 骨架：Tauri 2 建窗、注入 Electron 兼容层、配置文件读写、无 DevTools 时的自检通道
- 本地 NCM API：内嵌 `ncm-api-rs`（127.0.0.1，端口顺延），覆盖不可用的 `/song/url/v1`
- 播放内核（Rust）：HTTP Range 流式读取、symphonia 解码、cpal 输出、10 段均衡器、输出设备枚举/切换；
  渲染层 `audioService` 只是适配层，窗口隐藏或 WebView 崩溃都不会打断播放
- 桌面外壳：托盘菜单、单实例、窗口状态记忆、迷你播放条、全局快捷键、系统媒体控制（SMTC，含硬件媒体键）；
  隐藏到托盘默认销毁 WebView（`set.backgroundMode` 可切 `suspend`/`keep`），重建后接管在播的内核

未做：桌面歌词窗、下载与本地曲库、扩展音源、自动更新（M5–M7）。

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