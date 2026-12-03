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