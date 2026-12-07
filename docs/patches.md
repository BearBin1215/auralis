# 对上游渲染层的改动（补丁清单）

> 状态：现行｜最后核验：2026-12-07｜取代：—
>
> `src/renderer`、`src/i18n`、`src/shared` 来自上游 v5.1.0（MIT；上游仓库与同步方式见 [UPSTREAM.md](../UPSTREAM.md)）。下面是按功能分组的改动；每处在代码里都有 `AMP-PATCH` 注释，逐条细节用 `git log` 查本仓库历史。

## 1. 去品牌化与推广清理

- 删除上游的推广/捐赠内容：欢迎下载页（`TrafficWarningDrawer`）、捐赠弹层（`DisclaimerModal` 里的捐赠/二维码流程）、捐赠列表、安装 App/移动端更新弹窗、设置里的「捐赠支持」页、支付宝/微信/公众号图片。
- `TitleBar` / `index.html` / `playerCore` 的标题、`AboutTab` 文案改成 Auralis；关于页写清与上游的关系、许可与出处。
- 搜索栏去掉「喝咖啡」与 GitHub 捐赠按钮、去掉上游更新检查跳转；`index.html` 去掉 SEO 与作者元数据。
- i18n 删除 `donation` 命名空间与已移除功能的文案（`installApp`、收付款、咖啡等）。

## 2. 播放适配

- `services/audioService.ts`、`store/modules/playerCore.ts`：播放改走 Rust 内核命令，界面崩溃/销毁不中断。
- 输出设备恢复统一由 Rust 内核处理；前端同步 `audio-output-changed` 的实际选择，按 `recoveringOutput` 冻结失效输出的进度，避免设备恢复失败时重新取址或跳歌。窗口恢复沿用内核倍速，不再延迟重设。
- `hooks/MusicHook.ts`：切歌、歌词推送与媒体会话元数据改为读取内核状态；内核数据缺失的字段按可选值处理。
- `views/lyric/index.vue`：歌词窗自己轮询内核进度（`lrcTimeArray` 按秒比较），主窗口销毁后仍继续滚动；主界面不在时按 `lyric:state` 的当前曲目自行取词（后台打开歌词窗、后台切歌都能加载）。
- `services/lyricLoader.ts`（新增）：歌词取用与解析（磁盘缓存 / 本地 API、逐字歌词、翻译行对齐），主窗口 `loadLrc` 与桌面歌词窗共用，避免两套解析规则走样。
- `services/queueMirror.ts`：把队列/索引/音质/cookie/播放模式/私人 FM 标记同步给 Rust，供托盘与后台连播使用；镜像队列时保留未过期的在线播放地址（自定义 API / 外挂直链 / 缓存地址）并同步 `sources`（已启用外挂音源），供后台切歌兜底解析。
- `store/modules/sleepTimer.ts`：设置/取消/曲数变化时把定时状态同步给 Rust（`sleep-timer:sync`），界面不在时由 Rust 到点暂停。
- `services/favoriteMirror.ts`（新增）：收藏集合与登录态同步给 Rust；界面重建时取回后台收藏变更。
- `services/backgroundHistory.ts`（新增）：把后台切歌期间记下的歌曲合并进本地听歌历史。
- `App.vue`：启动时合并后台收藏变更与后台播放记录、同步持久化的定时关闭；桌面歌词窗忽略迷你模式事件（否则歌词页会被导航到迷你播放器）。
- `store/modules/playerCore.ts`：`isFmPlaying` 加入持久化，界面重建后后台仍能识别正在播放私人 FM。

## 3. 桌面与窗口

- `layout/components/TitleBar.vue`：无边框窗口的拖拽与窗口按钮走 Tauri 命令。
- 迷你模式、桌面歌词窗、登录窗、快捷键设置、更新检查等界面能力改为调用 Tauri 命令（`utils/update.ts` 走 `app-update:*` 通道）。
- `shared/shortcuts.ts`、`components/settings/ShortcutSettings.vue`、`utils/appShortcuts.ts`：添加桌面歌词开关动作，默认全局 `Ctrl+Alt+D`；应用内模式调用同一原生开关通道。`views/lyric/index.vue`：锁按钮在锁定时保持可见，支持从托盘解锁并保存状态。
- `views/lyric/index.vue`：拖动时检查主鼠标键是否仍按下，并在释放、失焦和卸载时移除监听器；原生端同步检查系统按键状态，防止遗漏释放事件后继续跟随鼠标。锁按钮常驻后移除旧悬停状态和鼠标离开通知，显示由 CSS 控制。
- `components/lyric/ThemeColorPanel.vue`：阻止面板内的鼠标按下事件冒泡，关闭、选色和输入时不再触发外层窗口拖动。
- `views/set/tabs/AboutTab.vue`、`ServerSetting.vue`：外链统一走系统浏览器，不再用 `window.open`。

## 4. 界面行为与性能

- `layout/components/SearchBar.vue`：展开动画改 `flex-grow` 插值；搜索类型下拉从悬停改点击，避免误触。
- `views/login/index.vue`：去掉 `animate.css` 双层动画，切 tab 改成 0.16s CSS 过渡。
- `views/download/DownloadPage.vue`：已下载列表分批渲染（首屏 60 条，滚动或按钮每批 +60），动画延迟 clamp。
- `components/common/UpdateModal.vue`：release notes 先过白名单净化再渲染（不新增依赖）。
- 全局：`v-html` 只保留在净化后的更新说明里，歌名/歌手简介一律文本插值。

## 5. Tauri 兼容层

- `src-tauri/assets/preload_shim.js`：把 Electron 的 `ipcRenderer`（send/invoke/on/sendSync）映射到 Tauri 命令与事件；统一注入用户配置与 `__AMP_BOOTSTRAP__` 启动快照（内核状态与队列快照，机制见 [architecture.md](architecture.md)「关键数据流 · 窗口重建」）；失败时把错误抛出（脱敏后上报），不再静默返回 null。

## 6. 依赖升级适配

- vue-router 5：全局前置守卫从 `next()` 回调改为返回值写法（`next()` 已弃用，运行时会告警）。
- vue-tsc 3：`v-for` 遍历 `any` 时索引推导为 `string | number`，`views/search/SearchResult.vue` 用 `Number(index)` 转成数字，`layout/components/AppMenu.vue` 的 `isChecked` / `iconStyle` 参数放宽为 `number | string`。

## 同步上游的做法

1. 记下新版本 commit，整份替换 `src/renderer`、`src/i18n`、`src/shared`；
2. 按本清单逐组重放改动（`AMP-PATCH` 注释可 grep）；
3. 跑 `pnpm typecheck`、`pnpm build`，再实测播放、歌词窗、托盘、下载页与设置页。
