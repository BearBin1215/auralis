export const APP_UPDATE_STATUS = {
  idle: 'idle',
  checking: 'checking',
  available: 'available',
  notAvailable: 'not-available',
  error: 'error'
} as const;

// AURALIS-PATCH: 上游默认指向它自己的 Electron 仓库，这里留空，避免把用户导向上游安装包。
// 实际链接由 Rust 侧的 `DEFAULT_REPO` 决定（可被 `set.appUpdateRepo` 覆盖），检查更新的
// 结果通过 `app-update:state` 下发；这里只是收到状态之前的初始值。
export const APP_UPDATE_RELEASE_URL = '';

export type AppUpdateStatus = (typeof APP_UPDATE_STATUS)[keyof typeof APP_UPDATE_STATUS];

export type AppUpdateState = {
  supported: boolean;
  status: AppUpdateStatus;
  currentVersion: string;
  availableVersion: string | null;
  releaseNotes: string;
  releaseDate: string | null;
  releasePageUrl: string;
  errorMessage: string | null;
  checkedAt: number | null;
};

export function createDefaultAppUpdateState(currentVersion = ''): AppUpdateState {
  return {
    supported: false,
    status: APP_UPDATE_STATUS.idle,
    currentVersion,
    availableVersion: null,
    releaseNotes: '',
    releaseDate: null,
    releasePageUrl: APP_UPDATE_RELEASE_URL,
    errorMessage: null,
    checkedAt: null
  };
}
