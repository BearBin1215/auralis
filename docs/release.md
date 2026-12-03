# 发布流程（自用 / 小圈子）

> 状态：现行｜最后核验：2026-12-04｜取代：—
> 定位：**非官方、非商业、小范围分发**。发布目标是「自己换机、朋友装机」能拿到一个能跑的安装包，
> 不追公开分发渠道，不做签名与自动安装。

## 1. 发布前检查

在仓库根目录依次跑，全绿才继续：

```powershell
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --bin amp-tauri
cd ..
pnpm build      # 先构建：auto-imports.d.ts / components.d.ts 被 .gitignore 忽略，只在构建时生成
pnpm typecheck
```

同时更新：

1. `CHANGELOG.md` 增加本次版本条目；
2. `src-tauri/tauri.conf.json` 的 `version`（以及 `package.json`，保持两边一致）；
3. `src-tauri/Cargo.toml` 的 `version`（不参与界面显示，但避免版本号分叉）；
4. `docs/acceptance.md` 如本次有关键行为变化，补一节证据；
5. `docs/patches.md` 如改动了 `src/renderer`，补一条补丁说明。

版本号建议：小改动 `0.1.x`，功能成组 `0.x.0`；第一个对外版本保持 `0.1.0` 或直接 `1.0.0`。

## 2. 构建

本机（Windows）：

```powershell
# 本机直连 GitHub 不稳时，用预置的 NSIS 工具链离线打包
$env:NSIS_PATH = "$env:TEMP\amp-nsis-tools\nsis-3.13"
pnpm tauri build
```

CI（GitHub Actions，见 `.github/workflows/build.yml`）：推 `v*` tag 触发，自动跑检查、打包、算校验和并挂到 Release。
仓库已推送到 GitHub 私有仓库 `Linternoka/auralis`（`origin`，本地 `main` 与 `origin/main` 同步）；
**该工作流尚未在真实 CI 上跑过**，首次用前先在 Actions 页面手动 Run workflow 验证。

## 3. 产物

| 产物 | 路径 | 说明 |
| --- | --- | --- |
| 安装包 | `src-tauri/target/release/bundle/nsis/Auralis_<版本>_x64-setup.exe` | 自用/小圈子的主产物 |
| 便携版 | `Auralis-portable-win-x64.zip`（打包 `Auralis.exe` 以及 `LICENSE`、`LICENSE.upstream`、`NOTICE.md`） | 免安装，仍需要 WebView2；三份许可文件随包分发 |
| 校验和 | `SHA256SUMS.txt` | 分发给他人时一起给 |

生成校验和：

```powershell
Get-ChildItem src-tauri/target/release/bundle/nsis/*.exe |
  ForEach-Object { "{0}  {1}" -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name } |
  Set-Content SHA256SUMS.txt
```

## 4. 更新源配置

应用内「检查更新」读的是配置项 `set.appUpdateRepo`，打包产物里没有写死发布仓库：

1. 编辑 `%APPDATA%\com.amp.tauri\config.json`，在 `set` 里加 `"appUpdateRepo": "Linternoka/auralis"`；
2. 重启应用后，关于页的「检查更新」才会去查该仓库的 Releases；
3. **目前没有界面入口**，只能手改配置；不填或格式不是 `owner/repo` 时，检查更新会明确提示「未配置更新源」。

CI 只负责产出并挂 Release，不会改用户机器上的这份配置。

## 5. 打 tag 与上传

```powershell
git add -A
git commit -m "chore(release): v<版本>"
git tag v<版本>
# 推送需要本人确认，不在自动化里做
git push origin main --tags
```

自家仓库是私有的：Release 只对拿到权限的人可见，这正好符合「小圈子」。上传时把安装包、便携包、`SHA256SUMS.txt`
一起挂上，Release 正文直接复用 `CHANGELOG.md` 对应条目，并注明：

- 非官方版本，与上游 Alger Music Player 无隶属关系；
- 未签名，SmartScreen 会提示未知发布者；
- 从旧名 `AMP Tauri` 升级需先卸载旧版。

如果对方下载慢，再单独给网盘/蓝奏云镜像，镜像文件同样附 SHA256；不做官网、不做在线安装器。

## 6. 升级与回滚

- 升级：直接装新版本覆盖（currentUser 安装、同 identifier），配置在 `%APPDATA%\com.amp.tauri\` 不会被覆盖。
- 回滚：保留上一版安装包；卸载当前版本后装回旧包。配置格式只增字段，旧版能读新配置（多出的键会被忽略）。
- 出了问题先看 `%APPDATA%\com.amp.tauri\` 下的配置与日志，再对照 `docs/acceptance.md` 的已知限制，
  确认是不是「本来就没做」的功能。

## 7. 分发红线（自用也要守）

- 不收费、不接广告、不做「会员版」，不在公开渠道推广；
- 不打包、不分享音乐文件；下载功能只服务「自己账号能播的歌」；
- 不把上游的名字/图标/公众号/捐赠信息放进安装包或截图；
- 别人反馈问题时，先确认对方用的是自己的账号与网络，不代登录、不收集 Cookie。