<template>
  <n-modal
    v-model:show="visible"
    preset="card"
    :title="t('settings.remoteControl.title')"
    class="remote-control-modal"
    style="max-width: 650px; width: 100%"
  >
    <n-scrollbar>
      <div class="remote-control-setting">
        <n-form label-placement="left" label-width="auto" :style="{ maxWidth: '640px' }">
          <n-form-item :label="t('settings.remoteControl.enable')">
            <n-switch v-model:value="remoteControlConfig.enabled" />
          </n-form-item>

          <n-form-item :label="t('settings.remoteControl.port')">
            <n-input-number
              v-model:value="remoteControlConfig.port"
              :min="1024"
              :max="65535"
              :disabled="!remoteControlConfig.enabled"
            />
          </n-form-item>

          <n-form-item :label="t('settings.remoteControl.allowedIps')">
            <div class="allowed-ips-container">
              <div
                v-for="(_, index) in remoteControlConfig.allowedIps"
                :key="index"
                class="ip-item"
              >
                <n-input
                  v-model:value="remoteControlConfig.allowedIps[index]"
                  :disabled="!remoteControlConfig.enabled"
                />
                <n-button
                  quaternary
                  circle
                  type="error"
                  :disabled="!remoteControlConfig.enabled"
                  @click="removeIp(index)"
                >
                  <template #icon>
                    <n-icon><i class="ri-delete-bin-line"></i></n-icon>
                  </template>
                </n-button>
              </div>
              <n-button
                secondary
                size="small"
                :disabled="!remoteControlConfig.enabled"
                @click="addIp"
              >
                <template #icon>
                  <n-icon><i class="ri-add-line"></i></n-icon>
                </template>
                {{ t('settings.remoteControl.addIp') }}
              </n-button>
              <n-text depth="3" size="small" class="allow-all-hint">
                {{ t('settings.remoteControl.emptyListHint') }}
              </n-text>
            </div>
          </n-form-item>

          <n-form-item>
            <n-space>
              <n-button type="primary" @click="saveConfig">
                {{ t('common.save') }}
              </n-button>
              <n-button @click="resetConfig">
                {{ t('common.reset') }}
              </n-button>
            </n-space>
          </n-form-item>

          <n-collapse-transition :show="remoteControlConfig.enabled">
            <div class="remote-info">
              <n-alert type="info">
                <template #icon>
                  <n-icon><i class="ri-information-line"></i></n-icon>
                </template>
                <p>{{ t('settings.remoteControl.accessInfo') }}</p>
                <div class="access-url">
                  <n-tag>本机</n-tag>
                  <a
                    class="access-link"
                    :href="`http://localhost:${remoteControlConfig.port}/`"
                    target="_blank"
                    rel="noreferrer"
                  >
                    http://localhost:{{ remoteControlConfig.port }}/
                  </a>
                </div>
                <div
                  v-for="ip in localIpAddresses"
                  :key="ip"
                  class="access-url"
                >
                  <n-tag type="success">手机</n-tag>
                  <a
                    class="access-link"
                    :href="`http://${ip}:${remoteControlConfig.port}/`"
                    target="_blank"
                    rel="noreferrer"
                  >
                    http://{{ ip }}:{{ remoteControlConfig.port }}/
                  </a>
                </div>
                <p class="wifi-hint">
                  手机和电脑需连接同一个 WiFi，用手机浏览器打开标注「手机」的地址。
                </p>
                <p class="apply-hint">
                  保存后立即生效；若端口被占用，服务不会启动（日志里有提示），换一个端口再保存即可。
                </p>
              </n-alert>
            </div>
          </n-collapse-transition>
        </n-form>
      </div>
    </n-scrollbar>
  </n-modal>
</template>

<script setup lang="ts">
import { cloneDeep } from 'lodash';
import { useMessage } from 'naive-ui';
import { onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';

const { t } = useI18n();
const message = useMessage();

// 控制弹窗显示的属性
const visible = defineModel('visible', { default: false });

// 默认配置
const defaultConfig: {
  enabled: boolean;
  port: number;
  allowedIps: string[];
} = {
  enabled: false,
  port: 31888,
  allowedIps: []
};

// 远程控制配置
const remoteControlConfig = ref({ ...defaultConfig });

// 本地IP地址列表
const localIpAddresses = ref<string[]>([]);

// 获取本地IP地址
const getLocalIpAddresses = () => {
  if (window.electron) {
    window.electron.ipcRenderer.invoke('get-local-ip-addresses').then((ips: string[]) => {
      localIpAddresses.value = ips;
    });
  }
};

// 读取远程控制配置。
// 后端 `get-remote-control-config` 已经接了（ext::handle_invoke），正常会直接返回；
// 老配置里可能还没有 remoteControl 键，返回空时再退回 get-store-value 读一遍。
const loadRemoteControlConfig = async (): Promise<any> => {
  const config = await window.electron.ipcRenderer.invoke('get-remote-control-config');
  if (config) return config;
  const stored = await window.electron.ipcRenderer.invoke('get-store-value', 'remoteControl');
  return stored || null;
};

// 添加IP地址
const addIp = () => {
  remoteControlConfig.value.allowedIps.push('');
};

// 删除IP地址
const removeIp = (index: number) => {
  remoteControlConfig.value.allowedIps.splice(index, 1);
};

// 保存配置
const saveConfig = () => {
  // 过滤空IP
  remoteControlConfig.value.allowedIps = remoteControlConfig.value.allowedIps.filter(
    (ip) => ip.trim() !== ''
  );

  if (window.electron) {
    window.electron.ipcRenderer.send(
      'update-remote-control-config',
      cloneDeep(remoteControlConfig.value)
    );
    message.success(t('settings.remoteControl.saveSuccess'));
  }
};

// 重置配置
const resetConfig = () => {
  if (window.electron) {
    loadRemoteControlConfig().then((config) => {
      if (config) {
        remoteControlConfig.value = config;
      } else {
        remoteControlConfig.value = { ...defaultConfig };
      }
    });
  }
};

// 组件挂载时，获取当前配置
onMounted(async () => {
  if (window.electron) {
    try {
      const config = await loadRemoteControlConfig();
      if (config) {
        remoteControlConfig.value = config;
      }
      // 获取本地IP地址
      getLocalIpAddresses();
    } catch (error) {
      console.error('获取远程控制配置失败:', error);
    }
  }
});
</script>

<style lang="scss" scoped>
.remote-control-setting {
  padding: 0 20px;
}

.allowed-ips-container {
  display: flex;
  flex-direction: column;
  gap: 10px;
  width: 100%;

  .ip-item {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .allow-all-hint {
    margin-top: 5px;
  }
}

.remote-info {
  margin-top: 16px;

  .access-url {
    margin-top: 10px;
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .access-link {
    color: var(--primary-color, #4f8cff);
    text-decoration: none;
    word-break: break-all;

    &:hover {
      text-decoration: underline;
    }
  }

  .wifi-hint {
    margin-top: 12px;
    color: var(--text-color-3, #8b93a3);
    font-size: 12px;
    line-height: 1.6;
  }

  .apply-hint {
    margin-top: 4px;
    color: var(--text-color-3, #8b93a3);
    font-size: 12px;
    line-height: 1.6;
  }
}
</style>
