<template>
  <setting-section :title="t('settings.sections.about')">
    <setting-item :title="t('settings.about.version')">
      <template #description>
        <div class="flex flex-wrap items-center gap-2">
          <span>{{ currentVersion }}</span>
          <span v-if="hasUpdate" class="text-primary">
            {{ t('settings.about.hasUpdate') }} {{ availableVersion }}
          </span>
        </div>
        <div v-if="hasUpdateError" class="mt-2 text-xs text-amber-600">
          <i class="ri-information-line mr-1"></i>
          {{ appUpdateState.errorMessage || t('settings.about.messages.checkError') }}
        </div>
      </template>
      <template #action>
        <!-- 浏览器预览没有更新源，不显示检查与更新入口 -->
        <div v-if="isElectron" class="flex items-center gap-2 flex-wrap">
          <s-btn :loading="checking" @click="checkForUpdates(true)">
            {{ checking ? t('settings.about.checking') : t('settings.about.checkUpdate') }}
          </s-btn>
          <s-btn v-if="hasUpdate" variant="primary" @click="openReleasePage">
            {{ t('settings.about.gotoUpdate') }}
          </s-btn>
        </div>
      </template>
    </setting-item>

    <setting-item
      :title="t('settings.about.repoTitle')"
      :description="t('settings.about.repoDesc')"
      clickable
      @click="openRepo"
    >
      <s-btn @click.stop="openRepo">
        <i class="ri-github-line mr-1"></i>{{ t('settings.about.gotoRepo') }}
      </s-btn>
    </setting-item>

    <setting-item :title="t('settings.about.licenseTitle')">
      <template #description>
        <span>{{ t('settings.about.licenseDesc') }}</span>
        <button
          class="ml-1 underline underline-offset-2 transition-colors hover:text-primary"
          @click.stop="openUpstream"
        >
          {{ t('settings.about.upstreamRepo') }}
        </button>
      </template>
    </setting-item>
  </setting-section>
</template>

<script setup lang="ts">
import { computed, inject, onMounted, onUnmounted } from 'vue';
import { useI18n } from 'vue-i18n';

import { useSettingsStore } from '@/store/modules/settings';
import { isElectron } from '@/utils';

import config from '../../../../../package.json';
import { APP_UPDATE_STATUS, type AppUpdateState } from '../../../../shared/appUpdate';
import { SETTINGS_MESSAGE_KEY } from '../keys';
import SBtn from '../SBtn.vue';
import SettingItem from '../SettingItem.vue';
import SettingSection from '../SettingSection.vue';

const { t } = useI18n();
const settingsStore = useSettingsStore();
const message = inject(SETTINGS_MESSAGE_KEY)!;

// AURALIS-PATCH: 关于页只保留版本、本仓库与许可证三项，出处链接指向本仓库与上游仓库
// （上游基线见 docs/patches.md）；更新检查改为进入本页时触发，结果以文字呈现，不再弹窗。
const REPO_URL = 'https://github.com/BearBin1215/auralis';
const UPSTREAM_REPO_URL = 'https://github.com/algerkong/AlgerMusicPlayer';

const appUpdateState = computed(() => settingsStore.appUpdateState);
const currentVersion = computed(() => appUpdateState.value.currentVersion || config.version);
const availableVersion = computed(() => appUpdateState.value.availableVersion ?? '');
const hasUpdate = computed(() => appUpdateState.value.status === APP_UPDATE_STATUS.available);
const checking = computed(() => appUpdateState.value.status === APP_UPDATE_STATUS.checking);
const hasUpdateError = computed(() => appUpdateState.value.status === APP_UPDATE_STATUS.error);

// 检查结论由 Rust 侧通过 `app-update:state` 事件回推，只有手动点击才给消息提示。
let manualFeedbackPending = false;

const applyAppUpdateState = (state: AppUpdateState) => {
  settingsStore.setAppUpdateState(state);

  if (!manualFeedbackPending) return;
  if (state.status === APP_UPDATE_STATUS.idle || state.status === APP_UPDATE_STATUS.checking) {
    return;
  }

  manualFeedbackPending = false;
  if (state.status === APP_UPDATE_STATUS.notAvailable) {
    message.success(t('settings.about.latest'));
  } else if (state.status === APP_UPDATE_STATUS.error) {
    message.error(state.errorMessage || t('settings.about.messages.checkError'));
  }
};

const checkForUpdates = async (isClick = false) => {
  manualFeedbackPending = isClick;
  try {
    applyAppUpdateState(await window.api.checkAppUpdate(isClick));
  } catch (error) {
    manualFeedbackPending = false;
    console.error('检查更新失败:', error);
    if (isClick) {
      message.error(t('settings.about.messages.checkError'));
    }
  }
};

const openReleasePage = () => {
  void window.api.openAppUpdatePage();
};

const openRepo = () => {
  window.open(REPO_URL);
};

const openUpstream = () => {
  window.open(UPSTREAM_REPO_URL);
};

onMounted(async () => {
  if (!isElectron) return;

  window.api.removeAppUpdateListeners();
  window.api.onAppUpdateState(applyAppUpdateState);

  try {
    applyAppUpdateState(await window.api.getAppUpdateState());
  } catch (error) {
    console.error('读取更新状态失败:', error);
  }

  await checkForUpdates();
});

onUnmounted(() => {
  if (isElectron) {
    window.api.removeAppUpdateListeners();
  }
});
</script>
