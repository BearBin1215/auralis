# 上游代码与补丁

`src/renderer`、`src/i18n`、`src/shared` 来自上游 [algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer)（MIT），本文件记录上游基线、导入范围、渲染层补丁清单与同步流程。每处补丁在代码里都有 `AURALIS-PATCH` 注释，逐条细节用 `git log` 查本仓库历史。

## 基线

| 项 | 值 |
| --- | --- |
| 仓库 | https://github.com/algerkong/AlgerMusicPlayer |
| 版本 | v5.1.0 |
| commit | `59f71148af96a35b055b5bda87983a4a2c738e08` |
| 许可 | MIT（见 `LICENSE.upstream`） |

## 导入范围

| 上游路径 | 本项目路径 | 说明 |
| --- | --- | --- |
| `src/renderer/**` | `src/renderer/**` | 原样导入，仅打补丁（见下） |
| `src/i18n/**` | `src/i18n/**` | 语言包与 i18n 入口 |
| `src/shared/**` | `src/shared/**` | 前后端共享类型（appUpdate、shortcuts） |
| `src/main/set.json` | `src/shared/set.json` | 默认配置，前后端唯一来源 |
| `resources/favicon.ico` | `public/favicon.ico` | 页面图标 |
| `LICENSE` | `LICENSE.upstream` | 保留上游许可 |

未导入：`src/main/**`（Electron 主进程，Rust 重写）、`src/preload/**`（由平台桥替代）、electron-vite / electron-builder 配置、`android/`、`docs/` 图片、`.github/`。

## 补丁清单

### 1. 去品牌化与推广清理

- 删除上游的推广/捐赠内容：欢迎下载页（`TrafficWarningDrawer`）、捐赠弹层（`DisclaimerModal` 里的捐赠/二维码流程）、捐赠列表、安装 App/移动端更新弹窗、设置里的「捐赠支持」页、支付宝/微信/公众号图片。
- `TitleBar` / `index.html` / `playerCore` 的标题、`AboutTab` 文案改成 Auralis；关于页只保留版本、本仓库与许可证三项，出处链接指向本仓库与上游仓库。
- 搜索栏去掉「喝咖啡」与 GitHub 捐赠按钮、去掉上游更新检查跳转与版本号旁的 New 标记；`index.html` 去掉 SEO 与作者元数据。
- i18n 删除 `donation` 命名空间与已移除功能的文案（`installApp`、收付款、咖啡等）。

### 2. 播放适配

- `views/local-music/index.vue`、`hooks/useSongItem.ts`：双击、按钮、右键与“播放全部”统一先申请原生授权，再同步点击时的筛选列表并播放；取消授权时保留当前歌曲和队列。授权规则见[安全边界](architecture.md#安全边界)。移除不再使用的 `localMusic.fileNotFound` 文案。
- `services/audioService.ts`、`store/modules/playerCore.ts`：播放改走 Rust 内核命令，界面崩溃/销毁不中断；初始音量、倍速、EQ 与暂停态随播放命令一并提交，已失效的请求与旧音频对象不再干扰当前歌曲。
- 输出设备恢复统一由 Rust 内核处理；前端同步 `audio-output-changed` 的实际选择，按 `recoveringOutput` 冻结失效输出的进度，避免设备恢复失败时重新取址或跳歌。窗口恢复沿用内核倍速，不再延迟重设。
- `hooks/MusicHook.ts`：切歌、歌词推送与媒体会话元数据改为读取内核状态；内核数据缺失的字段按可选值处理。统一监听歌曲与歌词回填，解析完成且属于实际播放歌曲后才推送；主窗口重建期间保留桌面歌词已有内容，避免被「暂无歌词」或本地旧歌的歌词覆盖而闪烁。
- `desktop/lyric/`：桌面歌词改为独立 Win32 分层窗口，线程调度、歌词模型、窗口输入与 Direct2D/DirectWrite 绘制分别位于对应子模块；歌词取用、解析、校正、播放进度和控制动作均由 Rust 维护，主窗口销毁后仍可运行。
- `services/queueMirror.ts`：把队列/索引/播放模式/私人 FM 标记同步给 Rust；音质与全局音源读取原生设置，列表未变时只发轻量字段；发送串行化，收到成功回复才记录已同步内容。镜像队列时保留未过期的在线播放地址（自定义 API / 外挂直链 / 缓存地址）并同步每首歌单独指定的 `enabledSources`，供后台切歌解析。
- `store/modules/sleepTimer.ts`：用户修改定时时通过 `sleep-timer:sync` 提交，Rust 统一执行到期暂停与曲数递减，通过 `sleep-timer:state` 同步结果；恢复窗口读取原生状态，避免重新启用已完成的定时器。
- `services/favoriteMirror.ts`（新增）：收藏集合同步给 Rust；界面重建时取回后台收藏变更。
- `services/backgroundHistory.ts`（新增）：把后台切歌期间记下的歌曲合并进本地听歌历史。
- `App.vue`、`store/modules/playerCore.ts`：启动或恢复时先暂停镜像与界面操作，通过 `renderer:state` / `renderer:ready` 接管最新播放快照，合并后台收藏与播放记录，再恢复同步。冷启动优先采用原生持久化的队列和索引，按自动播放设置加载当前曲目；只有原生尚未初始化队列时才同步页面保存的列表，已保存的空队列不会重新加载页面旧曲目。将旧 localStorage 中的桌面歌词设置、字号与校正记录一次性迁入原生配置。
- `store/modules/playerCore.ts`：`isFmPlaying` 加入持久化，界面重建后后台仍能识别正在播放私人 FM。
- `store/modules/settings.ts`：初始化不回写整份配置，保存时串行提交变化字段，防止旧回复覆盖新修改；Rust 确认写盘后返回并广播结果，曲库目录由原生维护。

### 3. 桌面与窗口

- `layout/components/TitleBar.vue`：无边框窗口的拖拽与窗口按钮走 Tauri 命令。
- 迷你模式、登录窗、快捷键设置、更新检查等界面能力改为调用 Tauri 命令（关于页走 `app-update:check` / `app-update:open-release-page` 通道）。
- `shared/shortcuts.ts`、`components/settings/ShortcutSettings.vue`、`utils/appShortcuts.ts`：添加桌面歌词开关动作，默认全局 `Ctrl+Alt+D`；应用内模式调用同一原生开关通道。原生歌词窗提供锁定、置顶、拖动、缩放和托盘解锁。
- 删除 `views/lyric/index.vue`、`ThemeColorPanel.vue`、歌词路由及专用 WebView IPC/权限；颜色选择使用 Win32 对话框。主窗口仅在歌词解析完成、窗口就绪或播放接管后提交歌词文本，进度由 Rust 内核直接提供。
- `components/player/PlayBar.vue` 根据原生歌词窗的实际状态标记开关。主窗口接管播放后重新读取歌词窗状态，原生歌词窗打开时可从播放栏关闭。
- `views/set/tabs/AboutTab.vue`、`ServerSetting.vue`：外链交给系统浏览器打开（`window.open` 由兼容层接管后转 `open-external`）。

### 4. 界面行为与性能

- `layout/components/SearchBar.vue`：展开动画改 `flex-grow` 插值；搜索类型下拉从悬停改点击，避免误触。
- `views/login/index.vue`：去掉 `animate.css` 双层动画，切 tab 改成 0.16s CSS 过渡。
- `views/user/index.vue`：用户页去掉个人主页背景图，左侧卡片改为与其余界面一致的白底配色（暗色模式保持深色），同步调整文字与列表配色。
- `views/download/DownloadPage.vue`：已下载列表分批渲染（首屏 60 条，滚动或按钮每批 +60），动画延迟 clamp。
- 删除 `components/common/UpdateModal.vue` 与 `sanitizeHtml.ts`：更新提醒不再弹窗，改为进入关于页时检查并以文字提示新版本，「前往更新」用系统浏览器打开发布页；随之移除弹窗状态、`comp.update` 文案、桥接层的下载/安装接口，以及 Rust 侧 `app-update:download` / `app-update:quit-and-install` 下载链路与共享状态里的下载字段。浏览器预览没有更新源，`utils/update.ts` 一并删除。
- 全局：不再使用 `v-html`，歌名/歌手简介一律文本插值。
- `components/lyric/MusicFull.vue`、`MusicFullMobile.vue`、`hooks/MusicHook.ts`：普通歌词当前句改为整句高亮，不再按句时长做模拟扫光；YRC 提供真实逐字时间时保留逐字高亮。

### 5. Tauri 兼容层

- `main.ts` 先执行 `platform/bridge.ts` 安装 IPC 兼容层，再加载路由和状态模块，确保这些模块初始化时已能访问 `window.electron`。`platform/bridge.ts` 使用 Tauri 公开 SDK 适配上游 IPC，管理异步监听、窗口权限入口、错误上报与配置镜像。Rust 注入 JSON 快照。
- `platform/session.ts`、登录组件、用户 store 与请求适配器：凭据交给原生会话，页面只判断登录标记；浏览器预览保留原有 token 流程。
- `api/music.ts`、`hooks/usePlayerHooks.ts`：点播、下载备用取址和手动重解析调用原生解析链；删除无人使用的前端策略工厂、失败缓存、GD/LX 策略及旧 HTTP IPC 桥。浏览器预览继续调用远程 API，自定义 JSON API 的既有优先级保留。
- `MusicHook`、`audioService`：移除前端自然结束续播和歌词控制转发；Rust 始终调度切歌，页面按原生快照恢复，不保留待移交动作。

### 6. 依赖升级适配

- vue-router 5：全局前置守卫从 `next()` 回调改为返回值写法（`next()` 已弃用，运行时会告警）。
- vue-tsc 3：`v-for` 遍历 `any` 时索引推导为 `string | number`，`views/search/SearchResult.vue` 用 `Number(index)` 转成数字，`layout/components/AppMenu.vue` 的 `isChecked` / `iconStyle` 参数放宽为 `number | string`。

## 同步上游

上游继续在 `main` 上迭代，同步流程：

1. 取新版本 tag，按「导入范围」比对改动量（`git diff --stat v5.1.0 <new> -- src/renderer src/i18n src/shared`），整份替换 `src/renderer`、`src/i18n`、`src/shared`；
2. 新建分支，用 `git diff` 检查覆盖有没有盖掉本项目的补丁，按上面清单逐组重放（`AURALIS-PATCH` 注释可 grep）；
3. 上游改动涉及 Electron 专属能力时，同时在 Rust 侧补充对应命令；
4. 跑 `pnpm typecheck`、`pnpm build`，实测播放、歌词窗、托盘、下载页与设置页；
5. 合并后更新本文件的基线表。

不自动跟随主线。侦查用的浅克隆放在 `.upstream/`（已 gitignore），可随时 `git clone --depth 1 --branch v5.1.0` 重建。
