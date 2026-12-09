/**
 * AURALIS-PATCH: 按 Tauri 兼容层（src/renderer/platform/bridge.ts）的实际形状重写桥接类型。
 * 上游原本依赖 src/preload/index.d.ts 里的 Electron 类型；主进程移除后那份声明不再存在，
 * 这里只声明已经实现的接口，未知接口在编译和运行时都会报错。
 */
import type { LocalMusicMeta } from './localMusic';
import type { ILyric, SongResult } from './music';

/** Electron ipcRenderer 的兼容实现（由前端公开 SDK 桥提供） */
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

/** 已实现的具名接口，其余业务通道通过 invoke 调用。 */
export interface IElectronAPI {

  invoke: (channel: string, ...args: any[]) => Promise<any>;

  // 窗口
  unmaximize: () => Promise<any>;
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
  sendLyric: (data: ILyric & { playMusic: Pick<SongResult, 'id'> }) => void;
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
  getSearchSuggestions: (keyword: string) => Promise<any>;

  // 本地音乐
  scanLocalMusic: (folderPath: string) => Promise<{ files: string[]; count: number }>;
  scanLocalMusicWithStats: (
    folderPath: string
  ) => Promise<{ files: { path: string; modifiedTime: number }[]; count: number }>;
  parseLocalMusicMetadata: (filePaths: string[]) => Promise<LocalMusicMeta[]>;


}

declare global {
  interface Window {
    electron: ElectronLike;
    ipcRenderer: IpcRendererLike;
    api: IElectronAPI;
    /** Rust 注入的启动配置（见 docs/architecture.md） */
    __AURALIS_BOOTSTRAP__?: {
      set: Record<string, any>;
      shortcuts: Record<string, any>;
      authenticated: boolean;
      version: string;
      platform: string;
      isDev: boolean;
      appDataDir: string;
    };
    /** 公开 SDK 桥自报的运行时信息 */
    __AURALIS_SHIM__?: { version: string; isDev: boolean; configPath: string };
    /** naive-ui 在 window 上挂的消息/对话框实例（上游写法） */
    $message?: any;
    $dialog?: any;
    $notification?: any;
    $loadingBar?: any;
  }
}
