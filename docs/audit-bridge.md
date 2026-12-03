## 桥接调用汇总

| 调用 | 次数 |
| --- | --- |
| `electron.ipcRenderer.invoke` | 28 |
| `electron.ipcRenderer.send` | 21 |
| `electron.ipcRenderer.on` | 15 |
| `api.sendLyric` | 6 |
| `channel:send(set-ignore-mouse)` | 6 |
| `channel:send(set-store-value)` | 6 |
| `electron.ipcRenderer.sendSync` | 6 |
| `api.resizeMiniWindow` | 4 |
| `channel:invoke(get-store-value)` | 4 |
| `channel:on(music-download-complete)` | 4 |
| `channel:sendSync(get-store-value)` | 4 |
| `electron.ipcRenderer` | 4 |
| `channel:invoke(check-file-exists)` | 3 |
| `channel:invoke(clear-disk-cache)` | 3 |
| `channel:invoke(select-directory)` | 3 |
| `channel:on(music-download-progress)` | 3 |
| `channel:on(music-download-queued)` | 3 |
| `channel:on(play)` | 3 |
| `channel:send(control-back)` | 3 |
| `channel:send(open-directory)` | 3 |
| `electron.ipcRenderer.removeAllListeners` | 3 |
| `api.checkAppUpdate` | 2 |
| `api.invoke` | 2 |
| `api.miniTray` | 2 |
| `api.openAppUpdatePage` | 2 |
| `api.quitApp` | 2 |
| `api.removeAppUpdateListeners` | 2 |
| `api.sendSong` | 2 |
| `channel:invoke(get-remote-control-config)` | 2 |
| `channel:on(end)` | 2 |
| `channel:on(pause)` | 2 |
| `channel:on(playerror)` | 2 |
| `channel:on(seek)` | 2 |
| `channel:send(close-lyric)` | 2 |
| `channel:send(download-music)` | 2 |
| `channel:send(restart)` | 2 |
| `channel:sendSync(get-platform)` | 2 |
| `electron.ipcRenderer.removeListener` | 2 |
| `api.close` | 1 |
| `api.downloadAppUpdate` | 1 |
| `api.dragStart` | 1 |
| `api.getAppUpdateState` | 1 |
| `api.getSearchSuggestions` | 1 |
| `api.importCustomApiPlugin` | 1 |
| `api.importLxMusicScript` | 1 |
| `api.installAppUpdate` | 1 |
| `api.lxMusicHttpCancel` | 1 |
| `api.lxMusicHttpRequest` | 1 |
| `api.minimize` | 1 |
| `api.miniWindow` | 1 |
| `api.onAppUpdateState` | 1 |
| `api.onLanguageChanged` | 1 |
| `api.onLyricWindowClosed` | 1 |
| `api.onLyricWindowReady` | 1 |
| `api.openLyric` | 1 |
| `api.parseLocalMusicMetadata` | 1 |
| `api.restore` | 1 |
| `api.scanLocalMusicWithStats` | 1 |
| `api.unblockMusic` | 1 |
| `channel:invoke(cache-lyric)` | 1 |
| `channel:invoke(clear-downloaded-music)` | 1 |
| `channel:invoke(clear-lyrics-cache)` | 1 |
| `channel:invoke(delete-downloaded-music)` | 1 |
| `channel:invoke(get-cached-lyric)` | 1 |
| `channel:invoke(get-content-zoom)` | 1 |
| `channel:invoke(get-disk-cache-config)` | 1 |
| `channel:invoke(get-disk-cache-stats)` | 1 |
| `channel:invoke(get-downloaded-music)` | 1 |
| `channel:invoke(get-downloads-path)` | 1 |
| `channel:invoke(get-local-ip-addresses)` | 1 |
| `channel:invoke(get-system-fonts)` | 1 |
| `channel:invoke(resolve-cached-music-url)` | 1 |
| `channel:invoke(save-lyric-file)` | 1 |
| `channel:invoke(set-disk-cache-config)` | 1 |
| `channel:invoke(shortcuts:get-config)` | 1 |
| `channel:invoke(shortcuts:save)` | 1 |
| `channel:invoke(switch-disk-cache-directory)` | 1 |
| `channel:on(global-shortcut)` | 1 |
| `channel:on(gpu-acceleration-update-error)` | 1 |
| `channel:on(gpu-acceleration-updated)` | 1 |
| `channel:on(loaderror)` | 1 |
| `channel:on(lyric-control-back)` | 1 |
| `channel:on(mini-mode)` | 1 |
| `channel:on(music-download-error)` | 1 |
| `channel:on(nexttrack)` | 1 |
| `channel:on(previoustrack)` | 1 |
| `channel:on(receive-lyric)` | 1 |
| `channel:on(seek_start)` | 1 |
| `channel:on(send-cookies)` | 1 |
| `channel:on(update-app-shortcuts)` | 1 |
| `channel:on(url_expired)` | 1 |
| `channel:removeAllListeners(send-cookies)` | 1 |
| `channel:send(change-language)` | 1 |
| `channel:send(clear-audio-cache)` | 1 |
| `channel:send(clear-downloads-history)` | 1 |
| `channel:send(disable-shortcuts)` | 1 |
| `channel:send(enable-shortcuts)` | 1 |
| `channel:send(lyric-drag-end)` | 1 |
| `channel:send(lyric-drag-move)` | 1 |
| `channel:send(lyric-drag-start)` | 1 |
| `channel:send(lyric-ready)` | 1 |
| `channel:send(open-login)` | 1 |
| `channel:send(set-content-zoom)` | 1 |
| `channel:send(show-notification)` | 1 |
| `channel:send(top-lyric)` | 1 |
| `channel:send(update-gpu-acceleration)` | 1 |
| `channel:send(update-play-state)` | 1 |
| `channel:send(update-remote-control-config)` | 1 |
| `ipcRenderer.invoke` | 1 |
| `ipcRenderer.send` | 1 |

## 按文件

### .upstream/src/renderer/App.vue

- api.onLanguageChanged
- api.sendSong
- channel:on(mini-mode)
- electron.ipcRenderer.on

### .upstream/src/renderer/api/musicParser.ts

- api.unblockMusic

### .upstream/src/renderer/api/search.ts

- api.getSearchSuggestions

### .upstream/src/renderer/components/common/DisclaimerModal.vue

- api.quitApp

### .upstream/src/renderer/components/common/DownloadDrawer.vue

- channel:on(music-download-complete)
- channel:on(music-download-progress)
- channel:on(music-download-queued)
- electron.ipcRenderer.on

### .upstream/src/renderer/components/common/UpdateModal.vue

- api.checkAppUpdate
- api.downloadAppUpdate
- api.getAppUpdateState
- api.installAppUpdate
- api.onAppUpdateState
- api.openAppUpdatePage
- api.removeAppUpdateListeners

### .upstream/src/renderer/components/login/CookieLogin.vue

- channel:on(send-cookies)
- channel:removeAllListeners(send-cookies)
- channel:send(open-login)
- electron.ipcRenderer.on
- electron.ipcRenderer.removeAllListeners
- electron.ipcRenderer.send

### .upstream/src/renderer/components/player/MiniPlayBar.vue

- api.resizeMiniWindow
- api.restore

### .upstream/src/renderer/components/settings/MusicSourceSettings.vue

- api.importCustomApiPlugin
- api.importLxMusicScript

### .upstream/src/renderer/components/settings/ServerSetting.vue

- channel:invoke(get-local-ip-addresses)
- channel:invoke(get-remote-control-config)
- channel:send(update-remote-control-config)
- electron.ipcRenderer.invoke
- electron.ipcRenderer.send

### .upstream/src/renderer/components/settings/ShortcutSettings.vue

- channel:invoke(shortcuts:get-config)
- channel:invoke(shortcuts:save)
- channel:send(disable-shortcuts)
- channel:send(enable-shortcuts)
- channel:sendSync(get-platform)
- channel:sendSync(get-store-value)
- electron.ipcRenderer.invoke
- electron.ipcRenderer.send
- electron.ipcRenderer.sendSync

### .upstream/src/renderer/hooks/MusicHook.ts

- api.onLyricWindowClosed
- api.onLyricWindowReady
- api.openLyric
- api.sendLyric
- api.sendSong
- channel:on(end)
- channel:on(lyric-control-back)
- channel:on(nexttrack)
- channel:on(pause)
- channel:on(play)
- channel:on(previoustrack)
- channel:on(seek)
- channel:on(seek_start)
- channel:on(url_expired)
- channel:send(close-lyric)

### .upstream/src/renderer/hooks/useDownload.ts

- channel:invoke(save-lyric-file)
- channel:on(music-download-complete)
- channel:on(music-download-error)
- channel:send(download-music)
- electron.ipcRenderer

### .upstream/src/renderer/hooks/useDownloadStatus.ts

- channel:on(music-download-complete)
- channel:on(music-download-progress)
- channel:on(music-download-queued)
- electron.ipcRenderer
- electron.ipcRenderer.on

### .upstream/src/renderer/hooks/usePlayerHooks.ts

- channel:invoke(cache-lyric)
- channel:invoke(get-cached-lyric)
- channel:invoke(resolve-cached-music-url)
- electron.ipcRenderer
- electron.ipcRenderer.invoke

### .upstream/src/renderer/hooks/useZoom.ts

- channel:invoke(get-content-zoom)
- channel:send(set-content-zoom)
- ipcRenderer.invoke
- ipcRenderer.send

### .upstream/src/renderer/layout/components/SearchBar.vue

- channel:send(restart)
- electron.ipcRenderer.send

### .upstream/src/renderer/layout/components/TitleBar.vue

- api.close
- api.dragStart
- api.miniTray
- api.miniWindow
- api.minimize
- api.quitApp

### .upstream/src/renderer/services/LxMusicSourceRunner.ts

- api.lxMusicHttpCancel
- api.lxMusicHttpRequest

### .upstream/src/renderer/services/audioService.ts

- channel:on(end)
- channel:on(loaderror)
- channel:on(pause)
- channel:on(play)
- channel:on(playerror)
- channel:on(seek)

### .upstream/src/renderer/store/modules/localMusic.ts

- api.parseLocalMusicMetadata
- api.scanLocalMusicWithStats
- channel:invoke(check-file-exists)
- electron.ipcRenderer.invoke

### .upstream/src/renderer/store/modules/playerCore.ts

- channel:on(play)
- channel:on(playerror)
- channel:send(update-play-state)
- electron.ipcRenderer.send

### .upstream/src/renderer/store/modules/settings.ts

- api.invoke
- channel:invoke(get-system-fonts)
- channel:send(change-language)
- channel:send(set-store-value)
- channel:sendSync(get-store-value)
- electron.ipcRenderer.send
- electron.ipcRenderer.sendSync

### .upstream/src/renderer/store/modules/sleepTimer.ts

- channel:send(show-notification)
- electron.ipcRenderer
- electron.ipcRenderer.send

### .upstream/src/renderer/utils/appShortcuts.ts

- channel:on(global-shortcut)
- channel:on(update-app-shortcuts)
- channel:sendSync(get-store-value)
- electron.ipcRenderer.on
- electron.ipcRenderer.removeListener
- electron.ipcRenderer.sendSync

### .upstream/src/renderer/utils/fileOperation.ts

- channel:invoke(select-directory)
- channel:send(open-directory)
- electron.ipcRenderer.invoke
- electron.ipcRenderer.send

### .upstream/src/renderer/utils/index.ts

- channel:sendSync(get-store-value)
- electron.ipcRenderer.sendSync

### .upstream/src/renderer/views/download/DownloadPage.vue

- channel:invoke(check-file-exists)
- channel:invoke(clear-downloaded-music)
- channel:invoke(delete-downloaded-music)
- channel:invoke(get-downloaded-music)
- channel:invoke(get-downloads-path)
- channel:invoke(get-store-value)
- channel:invoke(select-directory)
- channel:on(music-download-complete)
- channel:on(music-download-progress)
- channel:on(music-download-queued)
- channel:send(open-directory)
- channel:send(set-store-value)
- electron.ipcRenderer.invoke
- electron.ipcRenderer.on
- electron.ipcRenderer.send

### .upstream/src/renderer/views/local-music/index.vue

- channel:invoke(check-file-exists)
- channel:invoke(select-directory)
- electron.ipcRenderer.invoke

### .upstream/src/renderer/views/lyric/index.vue

- channel:on(receive-lyric)
- channel:send(close-lyric)
- channel:send(control-back)
- channel:send(lyric-drag-end)
- channel:send(lyric-drag-move)
- channel:send(lyric-drag-start)
- channel:send(lyric-ready)
- channel:send(set-ignore-mouse)
- channel:send(top-lyric)

### .upstream/src/renderer/views/set/tabs/AboutTab.vue

- api.checkAppUpdate
- api.openAppUpdatePage

### .upstream/src/renderer/views/set/tabs/BasicTab.vue

- channel:on(gpu-acceleration-update-error)
- channel:on(gpu-acceleration-updated)
- channel:send(update-gpu-acceleration)
- electron.ipcRenderer.on
- electron.ipcRenderer.removeAllListeners
- electron.ipcRenderer.send

### .upstream/src/renderer/views/set/tabs/PlaybackTab.vue

- channel:sendSync(get-platform)
- electron.ipcRenderer.sendSync

### .upstream/src/renderer/views/set/tabs/SystemTab.vue

- api.invoke
- channel:invoke(clear-disk-cache)
- channel:invoke(clear-lyrics-cache)
- channel:invoke(get-disk-cache-config)
- channel:invoke(get-disk-cache-stats)
- channel:invoke(set-disk-cache-config)
- channel:invoke(switch-disk-cache-directory)
- channel:send(clear-audio-cache)
- channel:send(clear-downloads-history)
- channel:send(restart)
- channel:send(set-store-value)
- electron.ipcRenderer.invoke
- electron.ipcRenderer.send
