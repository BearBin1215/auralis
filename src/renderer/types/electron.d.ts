/**
 * AMP-PATCH: 按 Tauri 兼容层（src-tauri/assets/preload_shim.js）的实际形状重写桥接类型。
 * 上游原本依赖 src/preload/index.d.ts 里的 Electron 类型；主进程移除后那份声明不再存在，
 * 这里提供同名全局声明，并给未逐条实现的接口留索引签名，等对应里程碑再收紧。
 */
import type { LocalMusicMeta } from './localMusic';

/** Electron ipcRenderer 的兼容实现（由注入脚本提供） */
export interface IpcRendererLike {
  send: (channel: string, ...args: any[]) => void;
  sendSync: (channel: string, ...args: any[]) => any;
  invoke: (channel: string, ...args: any[]) => Promise<any>;
  on: (channel: string, listener: (...args: any[]) => void) => void;
  once: (channel: string, listener: (...args: any[]) => void) => void;
  off: (channel: string, listener: (...args: any[]) => void) => void;
  removeListener: (channel: string, listener: (...args: any[]) => void) => void;
  removeAllListeners: (channel?: string) => void;
}

export interface ElectronLike {
  ipcRenderer: IpcRendererLike;
  process: { platform: string; versions: Record<string, string> };
  webFrame: { setZoomFactor: (zl: number) => void; setZoomLevel: (zl: number) => void };
}

/** 上游渲染层用到的具名接口；其余通道走索引签名 */
export interface IElectronAPI {
  [key: string]: any;

  // 窗口
  minimize: () => void;
  maximize: () => void;
  isMaximized: () => Promise<boolean>;
  toggleFullScreen: () => void;
  isFullScreen: () => Promise<boolean>;
  close: () => void;
  quitApp: () => void;
  restart: () => void;
  dragStart: () => void;
  miniTray: () => void;
  miniWindow: () => void;
  restore: () => void;
  resizeWindow: (width: number, height: number) => void;
  resizeMiniWindow: (showPlaylist?: boolean) => void;
  onWindowMaximizedState: (callback: (maximized: boolean) => void) => void;
  onWindowFullScreenState: (callback: (fullscreen: boolean) => void) => void;

  // 歌词窗
  openLyric: () => void;
  sendLyric: (data: any) => void;
  sendSong: (data: any) => void;
  onLyricWindowClosed: (callback: () => void) => void;
  onLyricWindowReady: (callback: () => void) => void;
  onLanguageChanged: (callback: (locale: string) => void) => void;

  // 更新
  getAppUpdateState: () => Promise<any>;
  checkAppUpdate: (manual?: boolean) => Promise<any>;
  downloadAppUpdate: () => Promise<any>;
  installAppUpdate: () => Promise<any>;
  openAppUpdatePage: () => Promise<any>;
  onAppUpdateState: (callback: (state: any) => void) => void;
  removeAppUpdateListeners: () => void;

  // 音源与插件
  unblockMusic: (id: number, data: any, sources?: string[]) => Promise<any>;
  importCustomApiPlugin: () => Promise<{ name: string; content: string } | null>;
  importLxMusicScript: () => Promise<{ name: string; content: string } | null>;
  importMusicSourcePlugin: () => Promise<any>;
  fetchMusicSourcePlugin: (url: string) => Promise<any>;
  lxMusicHttpRequest: (request: any) => Promise<any>;
  lxMusicHttpCancel: (requestId: string) => void;
  getSearchSuggestions: (keyword: string) => Promise<any>;

  // 下载
  downloadAdd: (task: any) => Promise<any>;
  downloadAddBatch: (tasks: any[]) => Promise<any>;
  downloadPause: (taskId: string) => Promise<any>;
  downloadResume: (taskId: string) => Promise<any>;
  downloadCancel: (taskId: string) => Promise<any>;
  downloadCancelAll: () => Promise<any>;
  downloadGetQueue: () => Promise<any>;
  downloadSetConcurrency: (n: number) => void;
  downloadGetCompleted: () => Promise<any>;
  downloadDeleteCompleted: (filePath: string) => Promise<any>;
  downloadClearCompleted: () => Promise<any>;
  getEmbeddedLyrics: (filePath: string) => Promise<any>;
  downloadProvideUrl: (taskId: string, url: string) => Promise<any>;
  onDownloadProgress: (cb: (data: any) => void) => void;
  onDownloadStateChange: (cb: (data: any) => void) => void;
  onDownloadBatchComplete: (cb: (data: any) => void) => void;
  onDownloadRequestUrl: (cb: (data: any) => void) => void;
  removeDownloadListeners: () => void;

  // 本地音乐
  scanLocalMusic: (folderPath: string) => Promise<{ files: string[]; count: number }>;
  scanLocalMusicWithStats: (
    folderPath: string
  ) => Promise<{ files: { path: string; modifiedTime: number }[]; count: number }>;
  parseLocalMusicMetadata: (filePaths: string[]) => Promise<LocalMusicMeta[]>;

  // WebDAV
  webdavGetConfig: () => Promise<any>;
  webdavSaveConfig: (config: any) => Promise<void>;
  webdavTest: () => Promise<any>;
  webdavUpload: (content: string) => Promise<any>;
  webdavDownload: () => Promise<any>;
}

declare global {
  interface Window {
    electron: ElectronLike;
    ipcRenderer: IpcRendererLike;
    api: IElectronAPI;
    /** Rust 注入的启动配置（见 docs/architecture.md） */
    __AMP_BOOTSTRAP__?: {
      set: Record<string, any>;
      shortcuts: Record<string, any>;
      ports: { api: number; assets: number };
      version: string;
      platform: string;
      isDev: boolean;
      appDataDir: string;
    };
    /** 注入脚本自报的运行时信息 */
    __AMP_SHIM__?: { version: string; isDev: boolean; ports: Record<string, number> };
    /** naive-ui 在 window 上挂的消息/对话框实例（上游写法） */
    $message?: any;
    $dialog?: any;
    $notification?: any;
    $loadingBar?: any;
  }
}