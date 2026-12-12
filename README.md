<div align="center">
  <img src="branding/logo.svg" width="80" alt="Auralis logo" />
  <h1>Auralis</h1>
  <p>Alger Music Player 的 Tauri 重写版：界面沿用上游 Vue 渲染层，播放内核与桌面外壳用 Rust 重写。</p>
</div>

> [!IMPORTANT]
> 非官方版本，与 [Alger Music Player](https://github.com/algerkong/AlgerMusicPlayer) 作者无隶属关系。
> 仅供学习交流、禁止商用，不附带任何音乐内容；播放依赖你自己的账号，请支持正版。

## 功能

- 播放：在线流式、本地文件、10 段 EQ、变速、输出设备切换；播放不依赖界面进程
- 桌面：托盘、迷你模式、Win32 原生桌面歌词、全局快捷键、系统媒体控制（媒体键 / SMTC）
- 曲库：搜索、歌单/专辑/排行榜/MV/每日推荐、收藏历史、下载、本地曲库、磁盘缓存
- 扩展：外挂音源、LX 音源脚本、自定义音源插件、扫码/手机号/Cookie 登录、局域网远程控制
- 省资源：隐藏到托盘即销毁 WebView，后台只剩 Rust 进程，音乐不会中断

## 截图

![主界面](docs/images/home.jpg)

![桌面歌词](docs/images/desktop-lyric.jpg)

## 安装

从 Releases 下载 `Auralis_<版本>_x64-setup.exe`，安装时可选择当前用户（无需管理员权限）或所有用户（需要管理员权限）；未签名，SmartScreen 提示时选「仍要运行」。需要 Windows 10 1809+ 与 WebView2（Win11 自带）。配置在 `%APPDATA%\com.auralis.app\`。

## 从源码构建

需要 Node 22.12+、pnpm 11、Rust stable（MSVC 工具链）、WebView2。

```bash
pnpm install
pnpm tauri dev     # 开发
pnpm tauri build   # 打 Windows 安装包，产物在 src-tauri/target/release/bundle/nsis/
```

本机直连 GitHub 不稳定时，NSIS 工具链的离线处理见 [docs/build.md](docs/build.md)。

改 `src/renderer` 前先停掉 `pnpm tauri dev`：Windows 上文件监听器遇到临时文件偶发 `EBUSY`，会让 Vite 退出。

## 使用要点

- 登录：右上角「登录」支持扫码、手机号、Cookie；也可以从设置里打开网易云登录窗扫码。
- 默认播放器：安装时可勾选「设为默认音乐播放器」，再到 Windows 设置的默认应用中选择 Auralis 为音乐播放器，音乐启动键将按系统选择启动。未勾选仍可从音乐文件的「打开方式」使用 Auralis。
- 桌面歌词：使用 Win32 原生窗口，不创建额外 WebView。默认按 `Ctrl+Alt+D` 打开或关闭，主窗口在后台时也可使用；可在快捷键设置中修改。悬停显示控制栏，支持字号、主题色、译文及滚动/单行/双行模式；拖动歌词区域调整位置，右下角调整尺寸。锁定后点击常驻锁按钮或从托盘菜单解锁。
- 后台策略：默认隐藏即销毁界面，可用 `set.backgroundMode`（`destroy` / `suspend` / `keep`）调整，需手动改 `config.json`。
- 远程控制：设置 → 应用设置 → 远程控制，手机浏览器打开页面地址即可（同一局域网）。
- 更新：默认从 `BearBin1215/auralis` 的 Release 检查；要指向别的仓库就改 `config.json` 的 `set.appUpdateRepo`（`owner/repo`），目前没有界面入口。

## 已知限制

- 媒体键未在真机逐一验证；系统媒体卡片不支持封面缩略图与拖动定位。
- 自动更新只能完成「下载」，安装需手动运行；安装包未签名。
- 系统通知降级为托盘提示；远程控制无 token，仅靠局域网隔离。
- 后台连播的私人 FM 需要登录态；第三方 LX 脚本依赖的 API 不尽相同，不能保证所有脚本兼容。
- 后台连播切到本地音乐时没有在线歌词可取，桌面歌词窗会显示「无歌词」；网易云曲目不受影响。
- 后台收藏需要登录态才会同步到网易云，未登录时只记本地、重开界面后合并；后台外挂解析按歌名/歌手匹配，可能命中同名的其它版本（与前台兜底逻辑一致）。
- 后台输出设备变化会定期检查（默认设备 2 秒、指定设备 30 秒），拔掉耳机/蓝牙断开后最多约半分钟回退到默认设备。

## 与上游的关系

界面与业务逻辑来自 [algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer) v5.1.0（MIT，版权归上游作者）；
本项目新增的 Rust 后端与配置按 MIT 发布。许可全文见 `LICENSE` 与 `LICENSE.upstream`，第三方组件见 [NOTICE.md](NOTICE.md)。
上游基线、渲染层补丁清单与同步方式见 [docs/patches.md](docs/patches.md)。

## 文档

- [docs/architecture.md](docs/architecture.md)：分层、播放内核、桌面外壳、线程与窗口纪律
- [docs/patches.md](docs/patches.md)：上游基线、渲染层补丁与同步方式
- [docs/build.md](docs/build.md)：构建、打包与发布流程
- [docs/testing.md](docs/testing.md)：单元测试、真实应用 E2E 与运行环境
- [CHANGELOG.md](CHANGELOG.md)：版本记录
