# 上游代码补丁清单

> 状态：现行｜最后核验：2026-12-03｜取代：—
>
> 原则：`src/renderer` 尽量保持上游原样，所有改动都记在这里，并在代码里用
> `AMP-PATCH:` 注释标记，方便上游合并时定位。

| # | 文件 | 改动 | 原因 |
| --- | --- | --- | --- |
| 1 | `src/renderer/index.html` | 删除百度统计脚本；标题改为 `AMP Tauri`；去掉上游 SEO 元数据里的品牌名依赖（保留其余） | 本地桌面应用不应上报统计 |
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

## 待办补丁（后续里程碑）

| 里程碑 | 文件 | 计划改动 |
| --- | --- | --- |
| M1 | `src/renderer/utils/index.ts` | `local://` 图片改走 Tauri asset 协议 |
| M8 | `src/renderer/utils/update.ts` 等 | 更新流程改 Tauri 命令（目前检查走 `app-update:check` 事件链，安装端未接） |