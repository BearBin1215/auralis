# AMP Tauri

Alger Music Player（[algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer)，MIT）的 Tauri 版：
界面与业务逻辑沿用上游 Vue 3 渲染层，Electron 主进程用 Rust + Tauri 2 重写。

> 状态：M0（骨架）开发中。当前可跑通「界面加载 + 注入桥接层」，没有后端 API 与播放能力。
> 界面与业务逻辑版权归上游作者所有，本项目按 MIT 协议保留其声明；仅个人自用。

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