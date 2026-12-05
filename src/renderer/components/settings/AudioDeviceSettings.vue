<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';

import { usePlayerCoreStore } from '@/store/modules/playerCore';

const { t } = useI18n();
const playerStore = usePlayerCoreStore();

const isLoading = ref(false);
const isTesting = ref(false);
const deviceOptions = computed(() => [
  { label: t('settings.playback.systemDefaultOutput'), value: 'default' },
  ...playerStore.availableAudioDevices.map((device) => ({
    label: device.label,
    value: device.deviceId
  }))
]);

const handleRefresh = async () => {
  isLoading.value = true;
  await playerStore.refreshAudioDevices();
  isLoading.value = false;
};

const handleDeviceChange = async (deviceId: string) => {
  isLoading.value = true;
  await playerStore.setAudioOutputDevice(deviceId);
  isLoading.value = false;
};

const handleTest = () => {
  isTesting.value = true;

  try {
    // 内核设备 id 是设备名，不是浏览器的 sinkId，Web Audio 无法按它定向输出；
    // 这里只验证系统默认输出链路是否正常。
    const audioContext = new AudioContext();

    const oscillator = audioContext.createOscillator();
    const gainNode = audioContext.createGain();

    oscillator.connect(gainNode);
    gainNode.connect(audioContext.destination);

    oscillator.frequency.value = 440;
    gainNode.gain.value = 0.3;

    oscillator.start();
    setTimeout(() => {
      oscillator.stop();
      audioContext.close();
      isTesting.value = false;
    }, 500);
  } catch (error) {
    console.error('测试音频失败:', error);
    isTesting.value = false;
  }
};

onMounted(() => {
  handleRefresh();
});
</script>

<template>
  <div class="space-y-3">
    <div class="flex items-center justify-between">
      <span class="text-sm text-gray-700 dark:text-gray-300">
        {{ t('settings.playback.audioDevice') }}
      </span>
      <div class="flex items-center gap-2">
        <n-button size="tiny" :loading="isLoading" quaternary @click="handleRefresh">
          <template #icon>
            <i class="ri-refresh-line"></i>
          </template>
        </n-button>
        <n-button size="tiny" :loading="isTesting" quaternary @click="handleTest">
          <template #icon>
            <i class="ri-volume-up-line"></i>
          </template>
          {{ t('settings.playback.testAudio') }}
        </n-button>
      </div>
    </div>

    <n-select
      :value="playerStore.audioOutputDeviceId"
      :options="deviceOptions"
      :loading="isLoading"
      :placeholder="t('settings.playback.selectAudioDevice')"
      @update:value="handleDeviceChange"
    />
  </div>
</template>
