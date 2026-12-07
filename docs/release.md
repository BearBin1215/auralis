# 发布流程

> 状态：现行｜最后核验：2026-12-07｜取代：—
>
> 定位：非官方、非商业、小范围分发。仓库：https://github.com/Linternoka/auralis（私有）。

## 1. 发布前检查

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

## 2. 构建

```powershell
$env:NSIS_PATH = "$env:TEMP\amp-nsis-tools\nsis-3.13"   # 本机离线 NSIS，见 packaging.md
pnpm tauri build
```

CI：`.github/workflows/build.yml`，推 `v*` tag 触发，自动跑检查、打包并把安装包/便携包/校验和挂到 Release。该工作流尚未在真实 Actions 上跑过，首次使用请手动 Run workflow 验证。

## 3. 产物与校验和

| 产物 | 说明 |
| --- | --- |
| `Auralis_<版本>_x64-setup.exe` | 安装包，主产物 |
| `Auralis-portable-win-x64.zip` | 便携版（含 exe 与三份许可文件） |
| `SHA256SUMS.txt` | 校验和，分发给他人时一起给 |

```powershell
Get-ChildItem src-tauri/target/release/bundle/nsis/*.exe |
  ForEach-Object { "{0}  {1}" -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name } |
  Set-Content SHA256SUMS.txt
```

## 4. 更新源（可选）

在 `%APPDATA%\com.amp.tauri\config.json` 的 `set.appUpdateRepo` 填 `owner/repo`，重启后「检查更新」可用；目前没有界面入口。只能下载安装包，安装需手动运行。

## 5. 打 tag 与分发

```powershell
git add -A
git commit -m "chore(release): v<版本>"
git tag v<版本>
git push origin main --tags
```

私有仓库的 Release 只有拿到权限的协作者能下载；只想安装使用的朋友直接发安装包更快。
对方下载慢时再给网盘镜像，镜像文件同样附 SHA256。

## 6. 升级与回滚

- 升级：直接覆盖安装，配置在 `%APPDATA%\com.amp.tauri\` 不会丢；
- 回滚：保留上一版安装包，卸载当前版本后装回；
- 出问题先看 `%APPDATA%\com.amp.tauri\` 的配置与日志，再确认是否属于「已知限制」中列出的问题。

## 分发红线

不收费、不接广告、不做会员版、不在公开渠道推广；不内置音源脚本；不打包或分享音乐文件；
不代登录、不收集他人 Cookie；安装包与截图里不放上游的名字、图标、公众号与捐赠信息。