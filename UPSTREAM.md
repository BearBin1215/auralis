# 上游基线与同步方式

> 状态：现行｜最后核验：2026-12-07｜取代：—

## 基线

| 项 | 值 |
| --- | --- |
| 仓库 | https://github.com/algerkong/AlgerMusicPlayer |
| 版本 | v5.1.0 |
| commit | `59f71148af96a35b055b5bda87983a4a2c738e08` |
| 许可 | MIT（见 `LICENSE.upstream`） |

## 导入了什么

| 上游路径 | 本项目路径 | 说明 |
| --- | --- | --- |
| `src/renderer/**` | `src/renderer/**` | 原样导入，仅打补丁（清单见 `patches.md`） |
| `src/i18n/**` | `src/i18n/**` | 语言包与 i18n 入口 |
| `src/shared/**` | `src/shared/**` | 前后端共享类型（appUpdate、shortcuts） |
| `src/main/set.json` | `src/shared/set.json` | 默认配置，前后端唯一来源 |
| `resources/favicon.ico` | `public/favicon.ico` | 页面图标 |
| `LICENSE` | `LICENSE.upstream` | 保留上游许可 |

未导入：`src/main/**`（Electron 主进程，Rust 重写）、`src/preload/**`（由注入脚本替代）、electron-vite / electron-builder 配置、`android/`、`docs/` 图片、`.github/`。

## 同步方式

上游继续在 `main` 上迭代。同步流程：

1. 取新版本 tag，按上表比对改动量（`git diff --stat v5.1.0 <new> -- src/renderer src/i18n src/shared`）。
2. 新建分支，把上游新版本文件覆盖进 `src/`，用 `git diff` 检查是否覆盖掉本项目的补丁。
3. 逐个恢复 `docs/patches.md` 里列出的补丁，跑 `pnpm build` 与手测清单。
4. 合并完成后更新本文件的基线表。

不自动跟随主线：上游改动涉及 Electron 专属能力时，需要同时在 Rust 侧补充对应命令。

## 参考克隆

侦查用的浅克隆放在 `.upstream/`（已 gitignore），可随时 `git clone --depth 1 --branch v5.1.0` 重建。