# 构建与发布

> 定位：非官方、非商业、小范围分发。仓库：https://github.com/Linternoka/auralis（私有）。

## 环境

- Windows 10 1809+，WebView2 运行时（Win11 自带）
- Node 22.12+、pnpm 11
- Rust stable（MSVC 工具链，`rust-toolchain.toml` 已锁定）+ Visual Studio 生成工具（MSVC / Windows SDK）
- NSIS 3.13（本机离线工具链，见下）

## 日常命令与产物

```powershell
pnpm install
pnpm tauri dev      # 开发（Vite + 热更新）
pnpm tauri build    # Windows 安装包
```

| 产物 | 说明 |
| --- | --- |
| `src-tauri/target/release/bundle/nsis/Auralis_<版本>_x64-setup.exe` | 安装包（约 5.2 MiB），主产物 |
| `Auralis-portable-win-x64.zip` | 便携版（CI 生成，含 exe 与三份许可文件） |
| `src-tauri/target/release/amp-tauri.exe` | 主程序（约 12.8 MB） |
| `dist/` | 前端产物（约 7 MB，构建时被打进二进制） |
| `SHA256SUMS.txt` | 校验和（CI 或手动生成，分发给他人时一起给） |

安装后占用约 13 MB。安装目录里的 exe 内部名仍是 `amp-tauri.exe`，快捷方式、窗口标题与卸载项显示的是 Auralis。

## 发布前检查

```powershell
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --bin amp-tauri
cd ..
pnpm build        # 先构建：生成 auto-imports.d.ts / components.d.ts，typecheck 依赖它们
pnpm typecheck
```

同时更新 `CHANGELOG.md` 与 `src-tauri/tauri.conf.json` 的 `version`（`package.json` / `Cargo.toml` 保持一致）。

## NSIS 离线工具链

`tauri build` 默认会去 GitHub 下载 NSIS 工具链，本机直连不稳时会卡住。预置办法：

1. 下载两份工具：NSIS 3.13 压缩包（`nsis-3.13.zip`，在 [tauri-apps/binary-releases](https://github.com/tauri-apps/binary-releases/releases) 的 Releases 下载）与 `nsis_tauri_utils` 插件 zip（在 [tauri-apps/nsis-tauri-utils](https://github.com/tauri-apps/nsis-tauri-utils/releases) 下载，版本需与第 3 步目录里的 0.6.1 一致），解压后把 NSIS 3.13 与插件放到 `%TEMP%\amp-nsis-tools\nsis-3.13`；
2. 构建前设置 `$env:NSIS_PATH = "$env:TEMP\amp-nsis-tools\nsis-3.13"`；
3. 插件 zip 可能被 Defender 误报为 `Trojan:Win32/Suschil!rfn`（NSIS 插件常见误报），解压后把 `nsis_tauri_utils.dll` 放回 `%LOCALAPPDATA%\tauri\NSIS-plugins\nsis_tauri_utils-0.6.1\Plugins\{x86-unicode,x86-ansi,amd64-unicode}` 即可完全离线。

## CI

`.github/workflows/build.yml`，推 `v*` tag 触发，自动跑检查、打包并把安装包/便携包/校验和挂到 Release。该工作流尚未在真实 Actions 上跑过，首次使用请手动 Run workflow 验证。

## 安装包行为

- 安装模式可选（`installMode: both`）：当前用户安装无需 UAC，装到 `%LOCALAPPDATA%\Auralis`；所有用户安装需要 UAC，装到 `%PROGRAMFILES%\Auralis`；
- 开始菜单快捷方式 `Auralis.lnk`，卸载项随安装模式写入 `HKCU` 或 `HKLM` 下的 `Software\Microsoft\Windows\CurrentVersion\Uninstall\Auralis`；
- 安装目录带 `LICENSE`、`LICENSE.upstream`、`NOTICE.md` 三份许可文件；
- 未签名，首次运行会触发 SmartScreen「未知发布者」提示。

## CSP 与权限

`tauri.conf.json` 的 CSP 为 `default-src 'self'`，`connect/img/media` 允许 http/https（在线曲库与音频流需要），`style-src` 保留 `unsafe-inline`（naive-ui 运行时注入样式）。capabilities 只给 main/lyric 窗口最小权限。改 CSP 前先确认在线播放、封面加载与登录流程都不受影响。

## 打 tag 与分发

分发前手动生成校验和：

```powershell
Get-ChildItem src-tauri/target/release/bundle/nsis/*.exe |
  ForEach-Object { "{0}  {1}" -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name } |
  Set-Content SHA256SUMS.txt
```

```powershell
git add -A
git commit -m "chore(release): v<版本>"
git tag v<版本>
git push origin main --tags
```

私有仓库的 Release 只有拿到权限的协作者能下载；只想安装使用的朋友直接发安装包更快。对方下载慢时再给网盘镜像，镜像文件同样附 SHA256。

## 更新与升级

- 应用内更新：`%APPDATA%\com.amp.tauri\config.json` 的 `set.appUpdateRepo` 填 `owner/repo`，重启后「检查更新」可用；目前没有界面入口。只能下载安装包，安装需手动运行。
- 升级：直接覆盖安装，配置在 `%APPDATA%\com.amp.tauri\` 不会丢。
- 回滚：保留上一版安装包，卸载当前版本后装回。
- 出问题先看 `%APPDATA%\com.amp.tauri\` 的配置与日志，再确认是否属于 README「已知限制」中列出的问题。

## 分发红线

不收费、不接广告、不做会员版、不在公开渠道推广；不内置音源脚本；不打包或分享音乐文件；不代登录、不收集他人 Cookie；安装包与截图里不放上游的名字、图标、公众号与捐赠信息。
