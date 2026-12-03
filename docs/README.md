# 文档索引

> 状态：现行｜最后核验：2026-12-04｜取代：—
>
> 每篇文档头一行都带 `状态：现行｜最后核验：YYYY-MM-DD｜取代：—`，过期不删、改状态并在「取代」里写新篇名。
> 命令流水与一次性日志放 `docs/logs/`（不进版本库），结论与证据放下面这些文档。

| 文档 | 用来回答什么问题 | 什么时候读 |
| --- | --- | --- |
| [architecture.md](architecture.md) | 分层怎么切、播放内核/桌面外壳/歌词窗/媒体层/扩展层各自负责什么、线程与窗口纪律 | 改后端、排查卡死/时序问题 |
| [../UPSTREAM.md](../UPSTREAM.md) | 上游基线（仓库 / 版本 / commit）与「整份导入 + 重放补丁」的同步方式 | 同步上游、判断某处是不是原样代码 |
| [patches.md](patches.md) | 对上游 `src/renderer` 改了哪些地方、为什么改 | 同步上游、判断某处能不能动 |
| [acceptance.md](acceptance.md) | 每个里程碑跑了什么命令、看到什么证据、哪些没验证 | 接手项目、发布前自查 |
| [performance.md](performance.md) | 内存与 CPU 实测、后台策略的取舍 | 调性能、回答「为什么这么占内存」 |
| [packaging.md](packaging.md) | 构建命令、产物命名、NSIS 安装行为、CSP、离线打包 | 打安装包 |
| [release.md](release.md) | 发布前检查、版本与 tag、产物校验、分发与回滚 | 发版 |
| [audit-bridge.md](audit-bridge.md) | 上游渲染层调用了哪些 Electron 通道（桥接清单） | 补通道、查漏 |
| [audit-imports.md](audit-imports.md) | 上游文件导入关系 | 同上 |
| [../CHANGELOG.md](../CHANGELOG.md) | 每个版本改了什么 | 发版、写 Release Notes |
| [../NOTICE.md](../NOTICE.md) | 代码来源、许可状态、第三方组件与图标归属 | 分发、回应许可问题 |

## 一次性材料的位置

| 类型 | 位置 | 是否进版本库 |
| --- | --- | --- |
| 构建/运行日志、CDP 测试脚本与截图 | `docs/logs/` | 否（`.gitignore`） |
| README 截图 | `docs/images/` | 是（已压缩到 200 KB 以内） |
| 侦查脚本 | `scripts/` | 是 |
| 图标源文件 | `branding/` | 是 |