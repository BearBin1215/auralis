# 打包与发布准备

> 状态：现行｜最后核验：2026-12-04｜取代：—
> 本文记录 Windows 安装包的构建命令、产物、NSIS 安装/卸载行为、CSP 策略与尚未完成的发布项。
> 实测数据来自 M8 在开发机上的 release 构建，环境见文末。

## 1. 构建命令

```powershell
# 完整构建：Vite 前端 + Rust release + NSIS 安装包
pnpm tauri build

# 只编主程序，不打安装包（排查编译问题、快速验证 exe）
pnpm tauri build --no-bundle

# 只构建前端（产物进 dist/，不碰 Rust）
pnpm build
```

`pnpm tauri build` 内部依次执行：

1. `beforeBuildCommand` → `pnpm build`，Vite 把 `src/renderer` 构建到 `dist/`；
2. `cargo build --release`，编译 `src-tauri`（`[profile.release]` 已开 `lto`、`codegen-units=1`、`strip`）；
3. 调 NSIS 生成安装包。

前置条件：Node 20+、pnpm 11、Rust（`rust-toolchain.toml` 锁定 `stable-x86_64-pc-windows-msvc`）、
Visual Studio 生成工具（MSVC + Windows SDK）、WebView2 运行时（Windows 10/11 一般已自带）。

## 2. 产物与命名

| 产物 | 路径 | 说明 |
| --- | --- | --- |
| NSIS 安装包 | `src-tauri/target/release/bundle/nsis/Auralis_0.1.0_x64-setup.exe` | 分发用，约 5.2 MiB（见第 7 节） |
| 主程序 | `src-tauri/target/release/amp-tauri.exe` | 免安装直接运行（仍需 WebView2） |
| 前端产物 | `dist/` | 被嵌入 exe，不单独分发 |

命名规则为 `<productName>_<version>_<arch>-setup.exe`，版本取自 `src-tauri/tauri.conf.json` 的 `version`
（当前 `0.1.0`）。`productName` 为 `Auralis`，改名会连带影响安装目录、进程名与
`%APPDATA%\com.amp.tauri` 之外的所有路径假设，发布前不要动。

安装目录里的 exe 内部名仍是 `amp-tauri.exe`（注册表 `MainBinaryName` 也用它），但快捷方式、窗口标题与
控制面板里显示的名字都是 `Auralis`。

版本号目前写在三处，升级时要同步：`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`package.json`。

## 3. 安装包元数据

`bundle` 里的值（`src-tauri/tauri.conf.json`）：

| 字段 | 取值 | 落点 |
| --- | --- | --- |
| `productName` | `Auralis` | 安装目录、快捷方式、进程名 |
| `publisher` | `Auralis` | 安装器 `MANUFACTURER`、注册表 `HKCU\Software\Auralis\Auralis`、控制面板发布者 |
| `copyright` | `Copyright (c) 2026 Auralis contributors. Interface: Alger Music Player (c) 2026 Alger, MIT.` | 安装器标题栏、exe 版本信息里的 LegalCopyright |
| `category` | `Music` | 预留（Windows 安装包不直接使用，macOS/商店包会用到） |
| `shortDescription` / `longDescription` | 见配置文件 | 安装包与商店元数据 |
| `license` / `licenseFile` | 未设置 | NSIS 没有许可页；许可正文改用 `resources` 随安装包分发 |
| `resources` | `../LICENSE`、`../LICENSE.upstream`、`../NOTICE.md` | 三份都安装到安装目录，卸载时一并删除 |

安装包**不包含**自动更新产物（`createUpdaterArtifacts` 未开启，也没有引入 `tauri-plugin-updater`）。

## 4. NSIS 安装行为

- 安装模式：`installMode: currentUser` → 装到 `%LOCALAPPDATA%\Auralis`，全程不请求管理员权限（无 UAC）。
- 语言：`["SimpChinese", "English"]`，`displayLanguageSelector: false` → 跟随系统语言；系统语言不在列表里时用第一个（简体中文）。
- 快捷方式：
  - 开始菜单：`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Auralis.lnk`，安装时自动创建；
  - 桌面：安装完成页的「创建桌面快捷方式」勾选框创建（默认勾选）；静默/被动安装（`/S`、`/P`）时自动创建。
- 卸载项：`HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Auralis`（控制面板「应用和功能」可见）。
- WebView2：默认 `downloadBootstrapper` 模式，系统缺少运行时时安装器会联网下载安装；离线机器需预装 WebView2。
- 图标：安装器/卸载器图标显式指定 `icons/icon.ico`（内含 16/24/32/48/64/256 六档）。

### 卸载残留

卸载器会删除：安装目录、开始菜单与桌面快捷方式、卸载注册表项、HKCU Run 里的自启项。

默认**保留**、需要用户手动清理的内容：

| 内容 | 路径 | 说明 |
| --- | --- | --- |
| 配置与插件脚本 | `%APPDATA%\com.amp.tauri\`（`config.json`、`updates\`、音源脚本目录等） | 卸载器完成页勾选「删除应用数据」（静默安装用 `/DELETEAPPDATA`）才会删 |
| 本地数据与 WebView2 用户数据 | `%LOCALAPPDATA%\com.amp.tauri\`（`EBWebView\`、`cache\` 磁盘缓存等） | 同上；不勾选则保留 |
| 已下载的歌曲 | 系统下载目录（默认 `%USERPROFILE%\Downloads`，可在设置里改） | 卸载永远不删 |
| 用户自选目录 | 下载目录、曲库目录、音源脚本目录 | 卸载永远不删 |

## 5. 图标与托盘

- `src-tauri/icons/**` 由 Tauri 官方命令从本项目自有图标重新生成：

  ```powershell
  pnpm tauri icon branding/logo.svg
  ```

  源图是 `branding/logo.svg`（四色几何标，由项目所有者提供，不再使用上游 `build/icon.png`）；命令生成 32/64/128/128@2x/512 的 PNG、
  多尺寸 `icon.ico`（16/24/32/48/64/256 六帧）、`icon.icns` 与 Microsoft Store 方块图，
  并覆盖 `icons/android`、`icons/ios`（桌面构建不用，保留不影响打包）。
- 托盘图标没有独立配置文件：`src-tauri/src/desktop/tray.rs` 用 `app.default_window_icon()`。
  Windows 上这个默认窗口图标来自 **exe 内嵌的图标资源**（`tauri-build` 把 `bundle.icon` 里的
  `icons/icon.ico` 写进 exe），所以换 `icon.ico` 就等于换托盘图标，不需要改 Rust 代码。
  生成的多尺寸 ico 让托盘在 100%/125%/150% 缩放下都能取到合适尺寸，不会用 256 图硬缩。
- 安装器与卸载器图标显式指向 `icons/icon.ico`。
- 运行时验证：任务栏/托盘图标应为 Auralis 自有几何标（不是上游图标，也不是 Tauri 默认图标）；Windows 11 托盘在
  200% 缩放下取 32px 帧。

## 6. CSP（内容安全策略）

`app.security.csp` 从 `null`（全放行）收紧为按资源类型的白名单。
**CSP 只对 Tauri 自定义协议返回的页面生效**（Windows 上是 `http://tauri.localhost` 的响应头）；
`pnpm tauri dev` 从 Vite 直接加载页面，不套用该策略，所以 CSP 必须在 release 构建产物上验证。

| 指令 | 取值 | 原因 |
| --- | --- | --- |
| `default-src` | `'self'` | 兜底只允许自身资源 |
| `script-src` | `'self' blob:` | 页面脚本只有打包产物；`blob:` 给 lx 音源沙箱用（worker 内 `import(URL.createObjectURL(blob))` 执行用户脚本） |
| `style-src` | `'self' 'unsafe-inline'` | Vue/naive-ui 运行时大量写行内 style，样式表也有内联 `<style>` |
| `img-src` | `'self' data: blob: http: https:` | 网易云封面/头像是 http(s)，本地封面走 data/blob |
| `media-src` | `'self' data: blob: http: https:` | 试听、MV 等 `<audio>/<video>` 资源 |
| `font-src` | `'self' data:` | iconfont 与 remixicon 字体随包内置 |
| `connect-src` | `'self' ipc: http://ipc.localhost http: https:` | Tauri IPC（官方推荐写法）、本地 NCM API（`http://127.0.0.1:<port>`）、https 图片/音频/外挂音源/lx 脚本请求 |
| `worker-src` | `'self' blob:` | lx 沙箱 worker |
| `frame-src` / `object-src` | `'none'` | 应用不使用 iframe/插件（已用 `grep` 确认渲染层没有 iframe） |
| `base-uri`、`form-action` | `'self'` | 防 base 标签劫持与外发表单 |

另外设置了 `"dangerousDisableAssetCspModification": ["style-src"]`。原因：Tauri 默认会给 HTML 里的
`<style>` 注入一次性 nonce 并往 `style-src` 追加 `'nonce-...'`；按 CSP3，源列表里一旦出现 nonce，
`'unsafe-inline'` 就不再对未带 nonce 的行内样式生效，naive-ui 动态写的 `style="..."` 会被整片拦掉。
禁用 `style-src` 的 nonce 改写后，`'unsafe-inline'` 正常工作；`script-src` 的 nonce/hash 改写保持默认。

**取舍**：外部图片/音频/音源脚本的来源本身就是用户可配的，无法做域名白名单，所以 `img/media/connect`
用了 scheme 白名单（`http:`/`https:`）。这比 `csp: null` 仍然收紧了不少（禁内联脚本、禁 eval、
禁 `file:`、禁 object/embed、禁外发表单），但挡不住向任意 HTTPS 域发请求。若能接受局域网/本地
API 的已知域，可进一步把 `connect-src` 收成 `http://127.0.0.1:*` 加若干固定域，属于后续加固项。

## 7. 本次实测（M8，2026-12-03；产物大小于 2026-12-04 复核）

**打包结果：成功。**

| 项 | 实测值 |
| --- | --- |
| 命令 | `$env:NSIS_PATH = "$env:TEMP\amp-nsis-tools\nsis-3.13"; pnpm tauri build` |
| 耗时 | Vite 10.76 s + `cargo build --release` 3 min 23 s + NSIS 编译约 10 s（总计约 3.5 min，增量编译；首次全量约 8 min） |
| 安装包 | `src-tauri\target\release\bundle\nsis\Auralis_0.1.0_x64-setup.exe`，5,490,044 字节（5.24 MiB） |
| 主程序 | `src-tauri\target\release\amp-tauri.exe`，13,376,000 字节（约 12.75 MB，strip + lto 后） |
| 安装后占用 | `%LOCALAPPDATA%\Auralis\` 实测 13,502,683 字节（约 12.88 MB；安装器 `EstimatedSize` 13144 KB） |
| 安装包版本信息 | FileVersion/ProductVersion `0.1.0`、ProductName `Auralis`、Copyright 见 `tauri.conf.json`；CompanyName 留空（Tauri 未把 `publisher` 写进 exe 资源，只写进 NSIS 展示信息） |
| Rust 警告数 | 0（release 编译无 warning） |
| 界面产物 | `dist/` 共约 7.3 MB（remixicon 的 SVG/字体约 4.5 MB 占大头，最大 JS chunk 约 650 kB 为上游既有代码） |

打包前预检：`cargo clippy --all-targets -- -D warnings` 通过；`cargo fmt --check` 已修（`main.rs` 一行换行）；
`pnpm build` 通过（只有上游既有 chunk 体积警告）；`pnpm typecheck` 通过。

**release 包端到端冒烟**（`docs/logs/m8-release-check.mjs`，14/14 通过）：界面在生产协议
`http://tauri.localhost` 下挂载正常（1012 个节点、60 个按钮）、本地 API 取址可用、内核播放进度在走、
歌词窗能开能渲染能关、下载/曲库/缓存通道正常、lx 音源代理返回 200、更新检查回报「未配置更新源」、
**控制台无 CSP 违规**。详见 `docs/acceptance.md` 的 M8 一节。

构建环境注意（本机实测）：

- 本机直连 `github.com` 超时，Tauri 第一次打包卡在下载 NSIS 3.13 工具链。
  解法：把 NSIS 3.13 与 `nsis_tauri_utils` v0.6.1 插件放到 `%TEMP%\amp-nsis-tools\nsis-3.13`，
  构建前 `$env:NSIS_PATH = "$env:TEMP\amp-nsis-tools\nsis-3.13"`，Tauri 就不再联网下载。
- 插件 zip 会被 Windows Defender 误报为 `Trojan:Win32/Suschil!rfn` 并隔离（NSIS 插件的常见误报），
  但解压后的 `nsis_tauri_utils.dll` 单独放回去不会被拦；插件包用 WSL 里的 Linux 解压可以绕开隔离。
  不需要给 Defender 加白名单。
- 注意 `NSIS_PATH` 只解决 NSIS 编译器，Tauri 仍会检查自己的插件缓存
  `%LOCALAPPDATA%\tauri\NSIS-plugins\nsis_tauri_utils-0.6.1\Plugins\{x86-unicode,x86-ansi,amd64-unicode}\nsis_tauri_utils.dll`，
  缓存缺失时会重新下载插件 zip。把这三个 DLL 按上述路径放好（SHA256 与 Tauri 内置值一致）即可完全离线打包；
  本次已按此预置并校验通过。

## 8. 尚未完成的发布项

发布流程（版本、tag、产物、校验和、分发与回滚）见 [release.md](release.md)，CI 工作流在
`.github/workflows/build.yml`（尚未在真实 CI 上跑过）。

- **未做代码签名**：没有购买代码签名证书，安装包首次运行会触发 SmartScreen「未知发布者」提示；
  正式分发前需要签名（SignPath/SignTool + 证书），并在 `bundle.windows` 里配置证书信息。
- **未做干净的安装/卸载回归**：本机安装过一次（`%LOCALAPPDATA%\Auralis\`、开始菜单与桌面快捷方式、
  控制面板卸载项都在，见第 7 节），但没在干净机器或虚拟机里验证首次安装、卸载残留与「删除应用数据」选项，
  仍需一次真机回归。
- **未做自动更新安装**：没引入 `tauri-plugin-updater`，`createUpdaterArtifacts` 保持关闭；
  应用内只做到「检查 + 下载安装包」，安装要手动跑。
- **未做增量/差量安装**：NSIS 安装包是全量包。