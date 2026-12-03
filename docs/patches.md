# 上游代码补丁清单

> 状态：现行｜最后核验：2026-12-03｜取代：—
>
> 原则：`src/renderer` 尽量保持上游原样，所有改动都记在这里，并在代码里用
> `AMP-PATCH:` 注释标记，方便上游合并时定位。

| # | 文件 | 改动 | 原因 |
| --- | --- | --- | --- |
| 1 | `src/renderer/index.html` | 删除百度统计脚本；标题改为 `Auralis`（见 41）；去掉上游 SEO 元数据里的品牌名依赖（保留其余） | 本地桌面应用不应上报统计 |
| 2 | `src/renderer/layout/components/TitleBar.vue` | 标题栏加 `data-tauri-drag-region`；删掉 `@mousedown="drag"` 与 `drag()` 函数 | WebView2 不认 `-webkit-app-region`，拖拽改由 Tauri 处理 |
| 3 | `src/renderer/store/modules/settings.ts` | `@/../main/set.json` → `@shared/set.json` | 主进程目录已移除，默认配置搬到共享层 |
| 4 | `src/renderer/views/set/tabs/SystemTab.vue` | 同上 | 同上 |
| 5 | `src/renderer/types/electron.d.ts` | 按注入脚本的实际形状重写：声明 `window.electron/ipcRenderer/api`、`__AMP_BOOTSTRAP__`、`$message` 等；未实现接口留索引签名 | 上游这份类型依赖被移除的 `src/preload`，且与桥接层不一致 |
| 6 | `src/renderer/utils/request.ts` | `withCredentials: false`；301 或 401 都按登录失效处理 | 本地 API 的 CORS 不带凭据；Rust 版把未登录映射成 401 |
| 7 | `src/renderer/services/audioService.ts` | 整体重写为 Rust 播放内核的适配层：删掉 Howl/Howler、Web Audio EQ 图与 `<audio>` 节点，改为 `audio_*` 命令 + `audio:event` 事件；类名、方法名、事件名、localStorage 键全部保持不变 | 播放必须活过窗口隐藏/WebView 崩溃，只能放在 Rust |
| 8 | `src/renderer/services/preloadService.ts` | 预加载改成调用内核 `audio_probe`（只探元数据），返回 `PreloadedTrack`；时长校验与 `audio-duration-mismatch` 事件保留 | 页面不再持有 audio 元素，原「预加载一个音频实例」失去意义 |
| 9 | `src/renderer/services/eqService.ts` | 删除 | 全仓库无引用的死代码，且依赖 howler/tunajs；EQ 已在 Rust 内核实现 |
| 10 | `src/renderer/types/audio.d.ts` | 新增 `AmpSound`、`PreloadedTrack` 类型 | 适配层的类型契约 |
| 11 | `src/renderer/hooks/MusicHook.ts`、`src/renderer/store/modules/playerCore.ts` | 只改类型引用：`Howl` → `AmpSound` / `PreloadedTrack`，逻辑不动 | 同上 |
| 12 | `package.json` | 移除 `howler`、`tunajs`、`@types/howler` | 不再需要，减小打包体积 |
| 13 | `src-tauri/assets/preload_shim.js` | `ipcRenderer.on` 回调改成 Electron 形状 `(event, payload)`；`window.api.onX` 包装器只传 payload | 上游监听器普遍写 `(_, value)`，之前只传一个参数会拿到 undefined |
| 14 | `src/renderer/App.vue` | 记录并恢复上次路由（`amp-last-route`，`/mini` 不参与） | 后台策略销毁界面后重建要回到原页面 |
| 15 | `src/renderer/store/modules/playerCore.ts` | `initializePlayState` 把 `bootstrap.audio.playing` 也算作恢复播放态 | 界面重建时内核还在播，界面不能显示暂停 |
| 16 | `src/renderer/services/audioService.ts` | 重建后的第一次 `play()` 接管仍在播放的内核（不重新解码） | 避免界面重建把正在放的歌从头重放 |
| 17 | `src/renderer/services/preloadService.ts` | 内核正在播同一首歌时复用其地址与时长，跳过探测请求 | 同上，省一次网络请求 |
| 18 | `src/renderer/services/queueMirror.ts` | 新增：watch 播放列表/索引/音质，400 ms 合并后 `queue:sync` 给 Rust（歌曲对象裁掉 lyric/playMusicUrl 等大字段） | 界面销毁后上一首/下一首要在 Rust 侧可执行 |
| 19 | `src/renderer/App.vue` | 启动时 `initQueueMirror()`；歌词窗里不再 `setIsPlay(false)` | 同上；否则歌词窗会把 Rust 的真实播放态覆盖成暂停 |
| 20 | `src/renderer/hooks/MusicHook.ts` | 歌词窗 ready/close 监听提到模块级；收到 ready 先置 `isLyricWindowOpen` 再推歌词；主窗口重建时回填并补推；新增 `reloadLyricsForCurrentSong()` | 托盘直接开歌词窗、后台切歌后重建都需要 |
| 21 | `src/renderer/store/modules/playerCore.ts` | `initializePlayState` 增加「界面重建恢复」分支：优先 `bootstrap.queue`（索引以 Rust 为准），内核在播同曲就直接接管不重放，接管后补拉歌词 | 后台切歌后重建不能回滚到 localStorage 里的旧歌 |
| 22 | `src/renderer/views/lyric/index.vue` | 歌词进度改成 150 ms 轮询内核 `audio_status`（`positionSecs` 为唯一时间基准），拿不到再退回推送时间 | 主窗口销毁后歌词窗要能继续跟唱 |
| 23 | `src/renderer/services/LxMusicSourceRunner.ts` | lx 音源 HTTP 改成「立即回执 + `lx-music-http-response` 事件回填」，兼容旧的同步返回 | 同步等 30 秒会把界面卡住，取消也排不上队 |
| 24 | `src/renderer/components/settings/MusicSourceSettings.vue` | 显示导入失败原因（后端把错误放在返回值里，shim 吞异常） | 导入失败时要能看见为什么 |
| 25 | `src/renderer/components/settings/ServerSetting.vue` | 读远程控制配置时回退 `get-store-value('remoteControl')` | 配置由 Rust 侧持久化，通道未通时仍有兜底 |
| 26 | `src/renderer/components/settings/ServerSetting.vue` | 远程控制地址改成可点的实际链接（本机 + 每个局域网 IP），补「同一 WiFi」「保存后立即生效」提示 | Rust 侧已有真实服务端，页面要给出能直接打开的地址 |
| 27 | `src/renderer/components/common/DisclaimerModal.vue` | 删掉「同意免责声明后再弹捐赠/公众号二维码」的整段流程与图片引用，只保留免责声明 | 本项目不保留上游的推广与捐赠入口 |
| 28 | `src/renderer/App.vue` | 移除 `TrafficWarningDrawer`（欢迎页：下载客户端/公众号二维码/支付宝微信收款码） | 同上 |
| 29 | `src/renderer/components/Coffee.vue`、`components/common/DonationList.vue`、`views/set/tabs/DonationTab.vue`、`api/donation.ts`、`assets/{alipay,wechat,gzh}.png` | 整文件删除（捐赠弹层、设置里的「捐赠支持」页、捐赠列表接口与三张收款码/公众号图） | 同上 |
| 30 | `src/renderer/components/common/InstallAppModal.vue`、`MobileUpdateModal.vue` | 整文件删除（无引用的「安装 App / 手机端更新」推广弹窗，链到上游 APK） | 同上 |
| 31 | `src/renderer/layout/components/SearchBar.vue` | 去掉 GitHub/咖啡捐赠按钮与 `donate.alger.fun` 跳转；搜索类型下拉从 `trigger="hover"` 改 `trigger="click"` 并 `@click.stop`；搜索框展开动画改成 `flex-grow` 插值 + tabs 离场时长 0；去掉上游 `checkUpdate` 调用 | 悬停就会弹类型菜单属误触；`max-width: 240px → 9999px` 的过渡会「先窜到位再慢慢挪」，且 tabs 离场占位造成中途跳一下 |
| 32 | `src/renderer/layout/components/TitleBar.vue` | 去掉「下载桌面版」按钮（指向上游下载页）；标题文案 `Alger Music` → `Auralis`（见 41） | 推广入口与品牌一致性 |
| 33 | `src/renderer/index.html` | 去掉上游 SEO 描述/关键词/作者元数据 | 桌面应用不需要，且是上游品牌信息 |
| 34 | `src/renderer/utils/update.ts` | 删掉上游 GitHub release、`music.alger.fun` 与一串 GitHub 代理节点，`checkUpdate` 改走 Rust 的 `app-update:check` + 状态轮询 | 避免把用户导向上游 Electron 安装包；本项目没有发布仓库时应明确回报「未配置更新源」 |
| 35 | `src/shared/appUpdate.ts` | `APP_UPDATE_RELEASE_URL` 默认留空 | 同上 |
| 36 | `src/renderer/views/set/tabs/AboutTab.vue` + 中英文文案 | 去掉「官网更新」「点个 star」与作者推广，新增「与上游的关系」「许可证」「上游项目」三段说明 | 用户要求写清本版本与原版的关系 |
| 37 | `src/renderer/views/login/index.vue` | 去掉 `animate.css` 入场动画与「置空 → 150ms → 切换 → 50ms」的切换流程，改用 `opacity/transform` 的 CSS 过渡 | 切一次登录方式要 0.8 s 且中间有空白帧，看起来卡 |
| 38 | `src/renderer/views/lyric/index.vue` | 内核轮询成为唯一时间源：`receive-lyric` 的 `update` 播报只当兜底，不再用它更新 `nowTime/nowIndex` | 主窗口每秒推的旧进度与内核抢时间源，当前行来回跳，表现就是「歌词一直不停滚动」 |
| 39 | `src/renderer/services/audioService.ts` | `updateMediaSessionMetadata` 对 `track.song/ar/al` 全部按可选处理 | 本地音乐/外挂音源/裁剪过的队列对象缺字段时会在播放链里抛错（控制台一直报 `reading 'album'`） |
| 40 | `src-tauri/src/api_server.rs` | 覆盖 `/login/qr/key`（补 `data.unikey` 包装）、`/login/qr/create`（用 qrcode 画 SVG data URL 填 `qrimg`）、`/login/qr/check`（把响应 cookie 合并进 body） | `ncm-api-rs` 不生成二维码图片且返回结构与渲染层期望的 Node 版不一致，应用内扫码登录一直是空的 |
| 41 | 全仓品牌串 | `AMP Tauri` → `Auralis`：`tauri.conf.json#productName`、窗口标题、托盘提示、页面标题、`document.title`、关于页文案、README/NOTICE/LICENSE、`package.json` | 用户要求换成正式名称；`identifier`（com.amp.tauri）与配置目录保持不变，升级后设置不丢 |
| 42 | `src/renderer/layout/components/AppMenu.vue`、`components/common/UpdateModal.vue` | 侧栏顶部图标与更新弹窗图标改用 `@/assets/logo.svg`（原来分别用上游 `icon.png` / `logo.png`）；新增 `src/renderer/public/favicon.ico` | 换新 logo，侧栏人像位与更新弹窗保持一致 |
| 43 | `src-tauri/icons/**`、`branding/logo.svg` | 用新 logo（几何四色图形）执行 `pnpm tauri icon branding/logo.svg`，覆盖全部平台图标与安装包图标 | 旧图标是上游 `build/icon.png`，版权与观感都该换 |

| 44 | `src/renderer/services/queueMirror.ts`、`src-tauri/src/desktop/queue.rs` | 队列镜像增加 `mode`（playlist.playMode）与 `isFm`（playerCore.isFmPlaying）；Rust 侧后台播完按「单曲循环重播 / FM 再取一首 / 顺序末首停止 / 随机与心动顺序推进」分派，并补 `mark_stopped` 回落托盘状态 | 界面临时销毁后，播放模式与私人 FM 的语义原本只在渲染层，后台队列只会「顺序下一首」，单曲循环、顺序末首、FM 全部走样 |
| 45 | `src-tauri/src/webview_ext.rs`、`src-tauri/src/desktop/window.rs` | 新增进程级「渲染层已挂起」标志：`TrySuspend` 完成回调置位、`resume()`/显示窗口时清空；`queue::handle_track_end` 与 `desktop::dispatch_action` 改用 `renderer_available`（窗口存在且未挂起）判断 | `set.backgroundMode = suspend` 时 WebView 的 JS 冻结，`end` 事件没人处理，后台一首一停；托盘动作也会发给冻结的渲染层 |
| 46 | `src/renderer/views/download/DownloadPage.vue` | 已下载列表改成分批渲染（首屏 60 条，滚动到底或点「加载更多」每次 +60；动画延迟 clamp 在前 30 项） | 上游原代码全量 `v-for` + `index*0.03s` 延迟，上千条记录时一次建上千 DOM、最后一条要等 30 秒 |
| 47 | `src/renderer/store/modules/playerCore.ts` | `isFmPlaying` 加入 persist 白名单 | 界面销毁重建后 FM 状态丢失，队列镜像会把它当普通单曲列表，FM 续播断掉 |
## 待办补丁（后续里程碑）

| 里程碑 | 文件 | 计划改动 |
| --- | --- | --- |
| M1 | `src/renderer/utils/index.ts` | `local://` 图片改走 Tauri asset 协议 |
| M8 | `src/renderer/utils/update.ts` 等 | 更新流程改 Tauri 命令（目前检查走 `app-update:check` 事件链，安装端未接） |