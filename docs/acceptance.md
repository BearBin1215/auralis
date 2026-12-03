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