import { useDateFormat } from '@vueuse/core';

import config from '../../../package.json';
import { APP_UPDATE_STATUS, type AppUpdateState } from '../../shared/appUpdate';

/**
 * AURALIS-PATCH: 上游这份文件会去 GitHub release 与自家 CDN 拉「最新版本」，
 * 还内置了一串 GitHub 代理节点与上游仓库地址。本项目没有自己的发布仓库，
 * 也不该把用户导向上游 Electron 安装包，所以这里改成：
 *  - Electron/Tauri 下走 Rust 侧 `app-update:*` 通道（可在设置里配置更新仓库）；
 *  - 纯浏览器里直接返回 null（没有更新源）。
 */

export interface UpdateResult {
  hasUpdate: boolean;
  latestVersion: string;
  currentVersion: string;
  releaseInfo: {
    tag_name: string;
    body: string;
    html_url: string;
    assets: Array<{
      browser_download_url: string;
      name: string;
    }>;
  } | null;
}

const POLL_INTERVAL = 500;
const POLL_TIMES = 20;

/** 把 Rust 侧的更新状态映射成界面用的 UpdateResult。 */
const fromAppUpdateState = (state: AppUpdateState | null): UpdateResult | null => {
  if (!state) return null;
  const hasUpdate = state.status === APP_UPDATE_STATUS.available;
  if (!hasUpdate) return null;
  return {
    hasUpdate: true,
    latestVersion: state.availableVersion || '',
    currentVersion: state.currentVersion || config.version,
    releaseInfo: {
      tag_name: state.availableVersion || '',
      body: state.releaseNotes || '',
      html_url: state.releasePageUrl || '',
      assets: []
    }
  };
};

/**
 * 检查更新（Tauri 下是 Rust 侧异步检查，这里轮询状态）。
 */
export const checkUpdate = async (
  currentVersion: string = config.version
): Promise<UpdateResult | null> => {
  const ipc = window.electron?.ipcRenderer;
  if (!ipc) return null;

  try {
    await ipc.invoke('app-update:check', false);
    for (let i = 0; i < POLL_TIMES; i++) {
      await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL));
      const state = (await ipc.invoke('app-update:get-state')) as AppUpdateState | null;
      if (!state) continue;
      if (state.status === APP_UPDATE_STATUS.checking || state.status === APP_UPDATE_STATUS.idle) {
        continue;
      }
      return fromAppUpdateState(state);
    }
  } catch (error) {
    console.warn('检查更新失败:', error);
  }
  void currentVersion;
  return null;
};

/**
 * 格式化时间
 */
export const formatDate = (dateStr: string): string => {
  return useDateFormat(new Date(dateStr), 'YYYY-MM-DD HH:mm').value;
};

/**
 * 比较两个版本号
 * @param v1 版本号1
 * @param v2 版本号2
 * @returns 如果v1大于v2返回1，如果v1小于v2返回-1，如果相等返回0
 */
export const compareVersions = (v1: string, v2: string): number => {
  const v1Parts = v1.split('.').map(Number);
  const v2Parts = v2.split('.').map(Number);

  for (let i = 0; i < Math.max(v1Parts.length, v2Parts.length); i++) {
    const v1Part = v1Parts[i] || 0;
    const v2Part = v2Parts[i] || 0;

    if (v1Part > v2Part) return 1;
    if (v1Part < v2Part) return -1;
  }

  return 0;
};