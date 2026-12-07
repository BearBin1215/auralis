# 构建与打包

> 状态：现行｜最后核验：2026-12-07｜取代：—

## 环境

- Windows 10 1809+，WebView2 运行时（Win11 自带）
- Node 22.12+、pnpm 11
- Rust stable（MSVC 工具链，`rust-toolchain.toml` 已锁定）+ Visual Studio 生成工具（MSVC / Windows SDK）
- NSIS 3.13（本机离线工具链，见下）

## 命令

```powershell
pnpm install
pnpm tauri dev      # 开发（Vite + 热更新）
pnpm tauri build    # 安装包
```

产物：

| 产物 | 路径 |
| --- | --- |
| 安装包 | `src-tauri/target/release/bundle/nsis/Auralis_<版本>_x64-setup.exe`（约 5.2 MiB） |
| 主程序 | `src-tauri/target/release/amp-tauri.exe`（约 12.8 MB） |
| 前端 | `dist/`（约 7 MB，构建时被打进二进制） |

安装后占用约 13 MB。安装目录里的 exe 内部名仍是 `amp-tauri.exe`，快捷方式、窗口标题与卸载项显示的是 Auralis。

## NSIS 离线打包

`tauri build` 默认会去 GitHub 下载 NSIS 工具链，本机直连不稳时会卡住。预置办法：

1. 下载两份工具：NSIS 3.13 压缩包（`nsis-3.13.zip`，在 [tauri-apps/binary-releases](https://github.com/tauri-apps/binary-releases/releases) 的 Releases 下载）与 `nsis_tauri_utils` 插件 zip（在 [tauri-apps/nsis-tauri-utils](https://github.com/tauri-apps/nsis-tauri-utils/releases) 下载，版本需与第 3 步目录里的 0.6.1 一致），解压后把 NSIS 3.13 与插件放到 `%TEMP%\amp-nsis-tools\nsis-3.13`；
2. 构建前设置 `$env:NSIS_PATH = "$env:TEMP\amp-nsis-tools\nsis-3.13"`；
3. 插件 zip 可能被 Defender 误报为 `Trojan:Win32/Suschil!rfn`（NSIS 插件常见误报），解压后把 `nsis_tauri_utils.dll` 放回 `%LOCALAPPDATA%\tauri\NSIS-plugins\nsis_tauri_utils-0.6.1\Plugins\{x86-unicode,x86-ansi,amd64-unicode}` 即可完全离线。

## 安装包行为

- 安装模式可选（`installMode: both`）：当前用户安装无需 UAC，装到 `%LOCALAPPDATA%\Auralis`；所有用户安装需要 UAC，装到 `%PROGRAMFILES%\Auralis`；
- 开始菜单快捷方式 `Auralis.lnk`，卸载项随安装模式写入 `HKCU` 或 `HKLM` 下的 `Software\Microsoft\Windows\CurrentVersion\Uninstall\Auralis`；
- 安装目录带 `LICENSE`、`LICENSE.upstream`、`NOTICE.md` 三份许可文件；
- 未签名，首次运行会触发 SmartScreen「未知发布者」提示。

## CSP 与权限

`tauri.conf.json` 的 CSP 为 `default-src 'self'`，`connect/img/media` 允许 http/https（在线曲库与音频流需要），`style-src` 保留 `unsafe-inline`（naive-ui 运行时注入样式）。capabilities 只给 main/lyric 窗口最小权限。改 CSP 前先确认在线播放、封面加载与登录流程都不受影响。