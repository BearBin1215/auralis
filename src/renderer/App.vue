<template>
  <div class="app-container h-full w-full" :inert="rendererRestoring || undefined" :class="{ mobile: isMobile, noElectron: !isElectron }">
    <n-config-provider :theme="theme === 'dark' ? darkTheme : lightTheme">
      <n-dialog-provider>
        <n-message-provider>
          <router-view></router-view>
          <disclaimer-modal></disclaimer-modal>
        </n-message-provider>
      </n-dialog-provider>
    </n-config-provider>
  </div>
</template>

<script setup lang="ts">
import { isTauri } from '@tauri-apps/api/core';
import { cloneDeep } from 'lodash';
import { darkTheme, lightTheme } from 'naive-ui';
import { computed, nextTick, onMounted, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { useRouter } from 'vue-router';

import DisclaimerModal from '@/components/common/DisclaimerModal.vue';
import { usePlayerStore } from '@/store/modules/player';
import { usePlayerCoreStore } from '@/store/modules/playerCore';
import { useSettingsStore } from '@/store/modules/settings';
import { useSleepTimerStore } from '@/store/modules/sleepTimer';
import { useUserStore } from '@/store/modules/user';
import { isElectron } from '@/utils';
import { checkLoginStatus } from '@/utils/auth';

import { initAudioListeners, initMusicHook, syncLyricWindow } from './hooks/MusicHook';
import { audioService } from './services/audioService';
import { applyBackgroundHistory } from './services/backgroundHistory';
import { applyBackgroundFavorites, initFavoriteMirror, pauseFavoriteMirror } from './services/favoriteMirror';
import { initLxMusicRunner } from './services/LxMusicSourceRunner';
import { initQueueMirror, pauseQueueMirror, syncSavedQueue } from './services/queueMirror';
import { isMobile } from './utils';
import { useAppShortcuts } from './utils/appShortcuts';

const { locale } = useI18n();
const settingsStore = useSettingsStore();
const playerStore = usePlayerStore();
const playerCoreStore = usePlayerCoreStore();
const userStore = useUserStore();
const router = useRouter();
const rendererRestoring = ref(isTauri());

// 监听语言变化
watch(
  () => settingsStore.setData.language,
  (newLanguage) => {
    if (newLanguage && newLanguage !== locale.value) {
      locale.value = newLanguage;
    }
  },
  { immediate: true }
);

const theme = computed(() => {
  return settingsStore.theme;
});

// 监听字体变化并应用
watch(
  () => [settingsStore.setData.fontFamily, settingsStore.setData.fontScope],
  ([newFont, fontScope]) => {
    const appElement = document.body;
    if (newFont && fontScope === 'global') {
      appElement.style.fontFamily = newFont;
    } else {
      appElement.style.fontFamily = '';
    }
  }
);

const handleSetLanguage = (value: string) => {
  console.log('应用语言变更:', value);
  if (value) {
    locale.value = value;
    // AURALIS-PATCH: 托盘修改语言后同步设置状态，后续保存沿用同一语言。
    settingsStore.setData.language = value;
  }
};

settingsStore.initializeSettings();
settingsStore.initializeTheme();
settingsStore.initializeSystemFonts();

// 初始化登录状态 - 从 localStorage 恢复用户信息和登录类型
const loginInfo = checkLoginStatus();
if (loginInfo.isLoggedIn) {
  if (loginInfo.user && !userStore.user) {
    userStore.setUser(loginInfo.user);
  }
  if (loginInfo.loginType && !userStore.loginType) {
    userStore.setLoginType(loginInfo.loginType);
  }
}

handleSetLanguage(settingsStore.setData.language);

// 监听迷你模式状态
if (isElectron) {
  window.api.onLanguageChanged(handleSetLanguage);
  window.electron.ipcRenderer.on('mini-mode', (_, value) => {
    settingsStore.setMiniMode(value);
    if (value) {
      // 存储当前路由
      localStorage.setItem('currentRoute', router.currentRoute.value.path);
      router.push('/mini');
    } else {
      // 恢复当前路由
      const currentRoute = localStorage.getItem('currentRoute');
      if (currentRoute) {
        router.push(currentRoute);
        localStorage.removeItem('currentRoute');
      } else {
        router.push('/');
      }
    }
  });
}

// 后台策略会销毁界面进程，重建时用这里记录的路由回到原页面（迷你模式路由不参与）。
const LAST_ROUTE_KEY = 'auralis-last-route';
if (isElectron) {
  router.afterEach((to) => {
    if (to.path !== '/mini') {
      localStorage.setItem(LAST_ROUTE_KEY, to.fullPath);
    }
  });
  const lastRoute = localStorage.getItem(LAST_ROUTE_KEY);
  if (lastRoute && router.currentRoute.value.path === '/') {
    void router.replace(lastRoute).catch(() => {});
  }
}

// 使用应用内快捷键
useAppShortcuts();

// AURALIS-PATCH: 建窗快照只供首屏使用；接管前重新读取一份完整快照，监听与状态恢复完成后再交回控制权。
let restoring: Promise<void> | null = null;
let reconcileAgain = false;
const reconcileRenderer = (resume = false): Promise<void> => {
  if (restoring) { reconcileAgain = true; return restoring; }
  restoring = (async () => {
    rendererRestoring.value = true;
    const ipc = window.electron.ipcRenderer as any;
    pauseQueueMirror(true);
    pauseFavoriteMirror(true);
    audioService.setRendererActive(false);
    await audioService.kernelListenerReady;
    await ipc.ready?.();
    let first = true;
    for (;;) {
      const snapshot = await ipc.invoke('renderer:state');
      Object.assign((window as any).__AURALIS_BOOTSTRAP__, snapshot);
      Object.assign(settingsStore.setData, snapshot.set);
      await applyBackgroundFavorites(snapshot.favorites);
      await applyBackgroundHistory(snapshot.history);
      const sleepTimer = useSleepTimerStore();
      if (snapshot.sleepTimer) sleepTimer.applyKernelSleepTimer(snapshot.sleepTimer);
      else await sleepTimer.syncKernelSleepTimer();
      const resuming = resume || !first || !!snapshot.nowPlaying;
      if (!resuming && !snapshot.audio.url && !snapshot.queue.initialized && snapshot.queue.songs.length === 0) {
        // AURALIS-PATCH: 首次迁移页面保存的状态时先同步列表，避免 audio_play 在空队列中只写入当前一首。
        await syncSavedQueue();
      }
      await playerCoreStore.initializePlayState(resuming);
      first = false;
      const result = await ipc.invoke('renderer:ready', snapshot.audio?.revision);
      if (result.ready) {
        await applyBackgroundFavorites(result.favorites);
        await applyBackgroundHistory(result.history);
        sleepTimer.applyKernelSleepTimer(result.sleepTimer);
        break;
      }
    }
    audioService.setRendererActive(true);
    pauseQueueMirror(false);
    pauseFavoriteMirror(false);
    rendererRestoring.value = false;
    void syncLyricWindow().catch((error) => console.error('同步桌面歌词窗口状态失败:', error));
  })().finally(() => {
    restoring = null;
    if (reconcileAgain) {
      reconcileAgain = false;
      void reconcileRenderer(true).catch((error) => console.error('同步播放状态失败:', error));
    }
  });
  return restoring;
};

if (isElectron && isTauri()) {
  window.electron.ipcRenderer.on('queue:changed', () => {
    void reconcileRenderer(true).catch((error) => console.error('同步原生队列失败:', error));
  });
  window.electron.ipcRenderer.on('renderer-resume', () => {
    void reconcileRenderer(true).catch((error) => console.error('恢复播放状态失败:', error));
  });
}

/** AURALIS-PATCH: 把旧 WebView 歌词窗的 localStorage 设置迁入原生配置。Rust 记录版本号，重复调用无副作用。 */
const migrateLegacyLyricSettings = async () => {
  if (!isTauri()) return;
  const readLegacy = (key: string) => {
    try {
      return JSON.parse(localStorage.getItem(key) || '{}');
    } catch {
      return {};
    }
  };
  try {
    const result = await window.electron.ipcRenderer.invoke('lyric-legacy-migrate', {
      settings: readLegacy('lyricData'),
      fontSize: Number(localStorage.getItem('lyricFontSize') || '') || undefined,
      corrections: readLegacy('lyric-correction-map')
    });
    if (!result?.ok) throw new Error('原生歌词设置迁移未完成');
  } catch (error) {
    console.warn('[lyric] 旧设置迁移跳过:', error);
  }
};

onMounted(async () => {
  await migrateLegacyLyricSettings();
  playerStore.setIsPlay(false);

  // 检查网络状态，离线时自动跳转到本地音乐页面
  if (!navigator.onLine) {
    console.log('检测到无网络连接，跳转到本地音乐页面');
    router.push('/local-music');
  }

  // 监听网络状态变化，断网时跳转到本地音乐页面
  window.addEventListener('offline', () => {
    console.log('网络连接断开，跳转到本地音乐页面');
    router.push('/local-music');
  });

  // 初始化 MusicHook，注入 playerStore
  initMusicHook(playerStore);
  // 队列镜像：界面被后台策略销毁后，托盘/媒体键的上一首、下一首靠它。
  // 收藏镜像：后台托盘的收藏动作由 Rust 处理，界面重建时先合并变更再同步回去。
  if (isElectron) {
    if (isTauri()) {
      await reconcileRenderer();
    } else {
      await applyBackgroundFavorites();
      await playerStore.initializePlayState();
      await applyBackgroundHistory();
    }
    initFavoriteMirror();
    initQueueMirror();
  } else {
    await playerStore.initializePlayState();
  }

  // 初始化音频设备变化监听器
  playerCoreStore.initAudioDeviceListener();

  // 初始化落雪音源（如果有激活的音源）
  const activeLxApiId = settingsStore.setData?.activeLxMusicApiId;
  if (activeLxApiId) {
    const lxMusicScripts = settingsStore.setData?.lxMusicScripts || [];
    const activeScript = lxMusicScripts.find((script: any) => script.id === activeLxApiId);
    if (activeScript && activeScript.script) {
      try {
        console.log('[App] 初始化激活的落雪音源:', activeScript.name);
        await initLxMusicRunner(activeScript.script);
      } catch (error) {
        console.error('[App] 初始化落雪音源失败:', error);
      }
    }
  }

  // 如果有正在播放的音乐，则初始化音频监听器
  if (playerStore.playMusic && playerStore.playMusic.id) {
    // 使用 nextTick 确保 DOM 更新后再初始化
    await nextTick();
    initAudioListeners();
    if (isElectron && !isTauri()) {
      window.api.sendSong(cloneDeep(playerStore.playMusic));
    }
  }

  audioService.releaseOperationLock();
});
</script>

<style lang="scss" scoped>
.app-container {
  user-select: none;
}

.mobile {
  .text-base {
    font-size: 14px !important;
  }
}

.html:has(.mobile) {
  font-size: 14px;
}
</style>
