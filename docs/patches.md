# 上游代码补丁清单

> 状态：现行｜最后核验：2026-12-03｜取代：—
>
> 原则：`src/renderer` 尽量保持上游原样，所有改动都记在这里，并在代码里用
> `AMP-PATCH:` 注释标记，方便上游合并时定位。

| # | 文件 | 改动 | 原因 |
| --- | --- | --- | --- |
| 1 | `src/renderer/index.html` | 删除百度统计脚本；标题改为 `AMP Tauri`；去掉上游 SEO 元数据里的品牌名依赖（保留其余） | 本地桌面应用不应上报统计 |
| 2 | `src/renderer/layout/components/TitleBar.vue` | 标题栏加 `data-tauri-drag-region`；删掉 `@mousedown="drag"` 与 `drag()` 函数 | WebView2 不认 `-webkit-app-region`，拖拽改由 Tauri 处理 |
| 3 | `src/renderer/store/modules/settings.ts` | `@/../main/set.json` → `@shared/set.json` | 主进程目录已移除，默认配置搬到共享层 |
| 4 | `src/renderer/views/set/tabs/SystemTab.vue` | 同上 | 同上 |
| 5 | `src/renderer/types/electron.d.ts` | 按注入脚本的实际形状重写：声明 `window.electron/ipcRenderer/api`、`__AMP_BOOTSTRAP__`、`$message` 等；未实现接口留索引签名 | 上游这份类型依赖被移除的 `src/preload`，且与桥接层不一致 |
| 6 | `src/renderer/utils/request.ts` | `withCredentials: false`；301 或 401 都按登录失效处理 | 本地 API 的 CORS 不带凭据；Rust 版把未登录映射成 401 |

## 待办补丁（后续里程碑）

| 里程碑 | 文件 | 计划改动 |
| --- | --- | --- |
| M2 | `src/renderer/services/audioService.ts` | 内部换成 Rust 播放内核的适配器，公开方法与事件名保持不变 |
| M2 | `src/renderer/services/eqService.ts` | EQ 参数改发命令给 Rust |
| M2 | `src/renderer/services/musicSource/*`、`api/music.ts` | 解析结果直接交给播放内核，不再拼 `<audio>` 地址 |
| M1 | `src/renderer/utils/request.ts` | `withCredentials: false`；端口取 bootstrap |
| M1 | `src/renderer/utils/index.ts` | `local://` 图片改走 Tauri asset 协议 |
| M3+ | `src/renderer/utils/update.ts` 等 | 更新流程改 Tauri 命令 |
| M0 收尾 | `src/renderer/types/electron.d.ts` | 按 shim 实际形状重写 |