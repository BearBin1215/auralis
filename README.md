<div align="center">
  <img src="branding/logo.svg" width="88" alt="Auralis logo" />
  <h1>Auralis</h1>
  <p>Alger Music Player 的 Tauri 重写版：界面沿用上游 Vue 渲染层，播放内核与桌面外壳用 Rust 重写。</p>
  <p>
    <img alt="platform" src="https://img.shields.io/badge/Windows-10%2B-0078D6?style=flat-square" />
    <img alt="tauri" src="https://img.shields.io/badge/Tauri-2-24C8DB?style=flat-square" />
    <img alt="license" src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" />
  </p>
</div>

> [!IMPORTANT]
> **这是非官方版本。** Auralis 是个人自用、小范围分享的项目，不是
> [Alger Music Player](https://github.com/algerkong/AlgerMusicPlayer) 的官方发布，与上游作者没有隶属关系，
> 也不代表上游的立场与质量。
>
> 本项目仅供学习交流，**禁止商用**，不附带、不存储任何音乐内容。播放依赖你自己的网易云账号与公开接口，
> 请支持正版；因使用产生的任何后果由使用者自负。

## 这是什么

Auralis 把 Alger Music Player 的 Electron 主进程整个换成 Rust + Tauri 2，界面层原样复用上游 v5.1.0 的
Vue 3 渲染层（按 `docs/patches.md` 打了少量适配补丁）。这样做的直接收益是体积与内存：

- 不再打包 Chromium，安装包约 5 MB；
- 播放、EQ、下载、媒体键全部在 Rust 侧，隐藏到托盘时把 WebView 进程整个销毁，后台常驻降到 45–65 MB（实测 45.6 MB，播放不断）；
- 界面被销毁或崩溃时音乐不中断，重新唤起后接管正在播放的内核，不从头重放。

## 功能

| 分类 | 能力 |
| --- | --- |
| 播放 | 在线流式播放、本地文件（mp3/flac/wav/m4a/ogg）、10 段均衡器、变速、音量、输出设备切换、播放队列与记忆 |
| 桌面 | 托盘菜单、迷你播放条、桌面歌词窗（透明置顶 / 鼠标穿透 / 位置记忆）、全局快捷键、系统媒体控制（SMTC + 媒体键） |
| 曲库 | 搜索、歌单/专辑/排行榜/MV、每日推荐、收藏与历史、下载队列（标签与封面写入）、本地曲库扫描、磁盘缓存命中 |
| 扩展 | 外挂音源（酷我/咪咕/酷狗）、LX 音源脚本 HTTP 代理、自定义音源插件导入、扫码/手机号/Cookie 登录、局域网远程控制 |
| 界面 | 上游全部业务页面（首页、歌单、专辑、歌手、排行榜、MV、搜索、设置、下载、本地音乐），明暗主题、多语言、迷你模式 |

## 截图

| 主界面 | 桌面歌词 |
| --- | --- |
| ![主界面](docs/images/home.jpg) | ![桌面歌词](docs/images/desktop-lyric.jpg) |

![关于页](docs/images/about.jpg)

## 系统要求

- Windows 10 1809 及以上（WebView2 运行时；Windows 11 自带）
- 约 12.8 MB 磁盘空间（另加缓存与下载目录）

## 安装

1. 在 Releases 里下载 `Auralis_<版本>_x64-setup.exe` 并安装（当前用户安装，不需要管理员权限）。
2. 没有代码签名，Windows SmartScreen 会提示「未知发布者」，选择「更多信息 → 仍要运行」。
3. 从旧名 `AMP Tauri` 升级时请先卸载旧版：安装目录与快捷方式随产品名变化，配置目录不变。

免安装运行：解压便携版后直接运行 exe 即可，首次运行会在 `%APPDATA%\com.amp.tauri\` 生成配置。

## 从源码构建

要求：Node 20+、pnpm 11、Rust（`rust-toolchain.toml` 已锁定 `stable-x86_64-pc-windows-msvc`）、
Visual Studio 生成工具（MSVC + Windows SDK）、WebView2 运行时。

```bash
pnpm install
pnpm tauri dev          # 开发模式（Vite + 热更新）
pnpm tauri build        # 打 Windows 安装包
```

产物在 `src-tauri/target/release/bundle/nsis/`。本机直连 GitHub 不稳定时，`tauri build` 可能卡在下载 NSIS
工具链，处理办法见 [docs/packaging.md](docs/packaging.md)。

> [!NOTE]
> 修改 `src/renderer` 下的文件时请先停掉 `pnpm tauri dev`。Windows 上文件监听器遇到编辑器/脚本的临时文件
> 偶发 `EBUSY`，会让 Vite 进程退出。

## 使用要点

- **登录**：右上角「登录」支持扫码、手机号、Cookie；也可以从设置里打开独立的网易云登录窗口扫码，成功后自动回传 Cookie。
- **外挂音源**：VIP/下架歌曲会按「咪咕 → 酷狗」（默认顺序，`pyncmd` 不可用已跳过）找同名曲目，解析出的直链只在本机播放；可在「设置 → 播放设置」里调整启用平台。
- **桌面歌词**：托盘菜单或歌词按钮打开，歌词窗自己跟内核进度，主窗口隐藏后仍继续滚动；锁图标切换鼠标穿透。
- **后台策略**：默认隐藏到托盘即销毁 WebView。要换策略得手动改 `%APPDATA%\com.amp.tauri\config.json` 里的 `set.backgroundMode`（`destroy` / `suspend` / `keep`），目前没有界面入口。媒体键与托盘切歌在无界面时由 Rust 直接完成。
- **远程控制**：「设置 → 应用设置 → 远程控制」开启后，手机浏览器打开页面上的地址即可控制播放（同一局域网，首次可能需要在防火墙放行）。
- **磁盘缓存**：播放过的歌曲会缓存在本地，再播同一首直接读磁盘；统计与清理在「设置 → 系统管理」。

## 已知限制

- 硬件媒体键没有在真机上逐一按压验证；系统媒体卡片的封面缩略图与拖动定位未接。
- 自动更新只做到「检查 + 下载」，安装一步未接。更新源要手动在 `%APPDATA%\com.amp.tauri\config.json` 的 `set.appUpdateRepo` 填 `owner/repo`，目前没有界面入口；没填时会提示「未配置更新源」。
- 系统通知降级为托盘提示；远程控制没有 token 鉴权，仅靠 IP 白名单与局域网隔离。
- 桌面界面被销毁期间「收藏」动作会被丢弃；后台切歌只支持网易云曲目。
- 磁盘缓存首播中途切歌或拖进度会丢弃半成品（不续传）；非 WAV 本地格式未逐个实测。
- 安装包未做代码签名。

更完整的验证记录与未验证项见 [docs/acceptance.md](docs/acceptance.md)。

## 排障

| 场景 | 做法 |
| --- | --- |
| 播放没声音 | 设置里切换输出设备；确认内核自检通过（见下） |
| 后台占用想更低 | 保持默认 `set.backgroundMode = "destroy"` |
| 登录失效 | 本地 API 把未登录映射成 401/301，重新扫码或更新 Cookie |
| 接口异常 | 本地 NCM API 跑在 `127.0.0.1:30488` 起顺延的端口，端口写在配置里 |

排障开关（环境变量）：

```powershell
$env:AMP_AUDIO_SELFTEST = "1"        # 启动后自动跑一遍真实播放链路
$env:AMP_AUDIO_STATUS_FILE = "D:\status.json"  # 内核每 250ms 落一次播放状态
$env:AMP_SMTC_DEBUG = "1"            # 每 5 秒打印系统媒体会话
$env:AMP_DEBUG_IPC = "1"             # 开放 debug-dispatch / debug-now-playing 通道
```

配置与数据位置：`%APPDATA%\com.amp.tauri\`（配置、下载记录、缓存索引）、`%LOCALAPPDATA%\com.amp.tauri\`（磁盘缓存）。

## 项目结构

| 路径 | 内容 |
| --- | --- |
| `src/renderer` | 上游 Vue 渲染层（改动见 `docs/patches.md`） |
| `src-tauri/src/audio` | 播放内核：HTTP/本地文件取流、symphonia 解码、cpal 输出、EQ、变速 |
| `src-tauri/src/desktop` | 窗口、托盘、快捷键、SMTC、桌面歌词窗、后台队列 |
| `src-tauri/src/media` | 下载队列、本地曲库扫描、磁盘缓存 |
| `src-tauri/src/ext` | LX 音源代理、插件导入、登录窗、更新、远程控制 |
| `src-tauri/src/source` | 外挂音源解析（酷我/咪咕/酷狗） |
| `docs` | 架构、补丁清单、验收记录、性能、打包与发布 |
| `branding` | 图标源文件 |

## 与上游的关系

- 界面与业务逻辑来自 [algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer) v5.1.0（MIT），
  版权归上游作者；本项目新增的 Rust 后端、Tauri 配置与脚本按 MIT 发布。
- 许可全文：`LICENSE.upstream`（上游）与 `LICENSE`（本项目）；第三方组件与归属细节见 [NOTICE.md](NOTICE.md)。
- 上游 README 的声明同样适用于本项目的使用场景：**仅用于学习交流，禁止商业用途，请支持正版**。
- 上游升级时按「整份导入渲染层 → 重放补丁」处理，补丁清单见 [docs/patches.md](docs/patches.md)；
  我们在开发中发现的 upstream bug 会回报给上游，而不是只在本地绕过。

## 文档

- [docs/README.md](docs/README.md) — 文档索引（先看这页决定读哪篇）
- [docs/architecture.md](docs/architecture.md) — 分层、播放内核、桌面外壳、线程与窗口纪律
- [docs/acceptance.md](docs/acceptance.md) — 每个里程碑的命令、证据与未验证项
- [docs/patches.md](docs/patches.md) — 对上游渲染层的全部改动
- [docs/performance.md](docs/performance.md) — 内存与 CPU 实测
- [docs/packaging.md](docs/packaging.md) — 构建与安装包
- [docs/release.md](docs/release.md) — 发布流程（自用/小圈子）
- [CHANGELOG.md](CHANGELOG.md) — 版本记录

## 致谢

- [algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer)：界面与业务逻辑
- [ncm-api-rs](https://crates.io/crates/ncm-api-rs)、[Tauri](https://tauri.app/)、[rodio](https://github.com/RustAudio/rodio)、
  [symphonia](https://github.com/pdeljanov/Symphonia)、[lofty](https://github.com/Serial-ATA/lofty-rs)
- 以及 `NOTICE.md` 里列出的其余第三方组件