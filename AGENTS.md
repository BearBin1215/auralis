# Agent 协作文档

## 项目定位

高性能音乐播放器，用 Tauri 2 重写自上游 [Alger Music Player](https://github.com/algerkong/AlgerMusicPlayer)，后台播放时关闭前端渲染进程以减少内存占用。

小圈子/个人向应用，不追求过度产品化。

## 行为准则

- 修改代码时将目标上下文作为整体修改，综合考虑全局，不要为了少改动而拒绝更优方案。
- 用户未主动提出的功能、非核心需求不要自行判断，让用户决定。
- 文档、注释编写使用书面语，不要使用口语化的表述。

## 开发文档索引

| 文档 | 内容 |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | 架构文档，分层、安全边界等 |
| [docs/patches.md](docs/patches.md) | 上游基线、对上游渲染进程的改动清单（带 `AURALIS-PATCH` 注释）与同步上游流程；改渲染层或同步上游时看 |
| [docs/build.md](docs/build.md) | 构建、安装包、发布流程、离线 NSIS、CSP 与权限约束 |
| [docs/testing.md](docs/testing.md) | 单元测试、WebdriverIO 端到端测试、隔离机制与运行环境 |
