## 第三方包使用统计（渲染层 + i18n + shared）

| 包 | 引用次数 | 文件数 | 上游已声明 |
| --- | --- | --- | --- |
| vue | 134 | 133 | yes |
| vue-i18n | 85 | 85 | yes |
| naive-ui | 53 | 51 | yes |
| vue-router | 38 | 38 | yes |
| pinia | 22 | 22 | yes |
| @vueuse/core | 15 | 15 | yes |
| lodash | 11 | 11 | yes |
| axios | 6 | 6 | yes |
| tinycolor2 | 4 | 3 | yes |
| howler | 3 | 3 | yes |
| marked | 2 | 2 | yes |
| pinyin-match | 2 | 2 | yes |
| tunajs | 1 | 1 | yes |
| https: | 1 | 1 | NO |
| pinia-plugin-persistedstate | 1 | 1 | yes |
| crypto-js | 1 | 1 | yes |
| jsencrypt | 1 | 1 | yes |

## 上游未声明的包（需补进 package.json 或改代码）

- https: (1)

## electron / node 耦合点

### window.* — 33 处
.upstream/src/renderer/api/musicParser.ts
.upstream/src/renderer/api/search.ts
.upstream/src/renderer/App.vue
.upstream/src/renderer/components/common/DisclaimerModal.vue
.upstream/src/renderer/components/common/DownloadDrawer.vue
.upstream/src/renderer/components/common/UpdateModal.vue
.upstream/src/renderer/components/login/CookieLogin.vue
.upstream/src/renderer/components/player/MiniPlayBar.vue
.upstream/src/renderer/components/settings/MusicSourceSettings.vue
.upstream/src/renderer/components/settings/ServerSetting.vue
.upstream/src/renderer/components/settings/ShortcutSettings.vue
.upstream/src/renderer/hooks/MusicHook.ts
.upstream/src/renderer/hooks/useDownload.ts
.upstream/src/renderer/hooks/useDownloadStatus.ts
.upstream/src/renderer/hooks/usePlayerHooks.ts
.upstream/src/renderer/hooks/useZoom.ts
.upstream/src/renderer/layout/components/SearchBar.vue
.upstream/src/renderer/layout/components/TitleBar.vue
.upstream/src/renderer/services/LxMusicSourceRunner.ts
.upstream/src/renderer/store/modules/localMusic.ts
.upstream/src/renderer/store/modules/playerCore.ts
.upstream/src/renderer/store/modules/settings.ts
.upstream/src/renderer/store/modules/sleepTimer.ts
.upstream/src/renderer/utils/appShortcuts.ts
.upstream/src/renderer/utils/fileOperation.ts
.upstream/src/renderer/utils/index.ts
.upstream/src/renderer/utils/request.ts
.upstream/src/renderer/views/download/DownloadPage.vue
.upstream/src/renderer/views/local-music/index.vue
.upstream/src/renderer/views/set/tabs/AboutTab.vue
.upstream/src/renderer/views/set/tabs/BasicTab.vue
.upstream/src/renderer/views/set/tabs/PlaybackTab.vue
.upstream/src/renderer/views/set/tabs/SystemTab.vue

## @main/ 引用

- 无