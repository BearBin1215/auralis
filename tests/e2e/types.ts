export interface LyricLine {
  text: string;
  trText: string;
  startTime: number;
  duration: number;
  words: { text: string; startTime: number; duration: number; space?: boolean }[];
}

export interface Track {
  id: string | number;
  name: string;
  source?: string;
  ar?: { id?: number; name: string }[];
  al?: { id: number; name: string };
  dt?: number;
  playMusicUrl?: string;
  expiredAt?: number;
  lyric?: { lrcArray: LyricLine[]; lrcTimeArray: number[] };
}

export interface PlayOptions {
  paused: boolean;
  volume: number;
  rate: number;
  eqEnabled: boolean;
  eqGains: number[];
}

export interface AudioStatus {
  playing: boolean;
  paused: boolean;
  positionSecs: number;
  durationSecs: number;
  rate: number;
  url: string | null;
}

export interface QueueState {
  songs: Track[];
  mode: number;
  index: number;
  nowPlaying: Track | null;
}

export interface LyricStatus {
  song: Track | null;
  positionSecs: number;
  playing: boolean;
  lineCount: number;
  index: number;
  text: string | null;
  wordCount: number;
  translation: string | null;
  settings: { isLock: boolean };
  correction: number;
}

interface RendererStores {
  playlist: {
    playMode: number;
    playListIndex: number;
    setPlayList(songs: Track[], sync?: boolean): void;
  };
  playerCore: { playMusic: Partial<Track>; play: boolean };
  playHistory: { musicHistory: Track[] };
  settings: { isMiniMode: boolean };
}

interface AppElement extends HTMLElement {
  __vue_app__: {
    config: { globalProperties: { $pinia: { _s: {
      get<K extends keyof RendererStores>(key: K): RendererStores[K];
    } } } };
  };
}

declare global {
  interface Document {
    querySelector(selectors: "#app"): AppElement | null;
    querySelector<E extends Element = Element>(selectors: string): E | null;
  }
  interface Window {
    __AURALIS_BOOTSTRAP__: { appDataDir: string };
    electron: { ipcRenderer: {
      sendSync(channel: "get-store-value", key: "set"): { musicQuality: string };
    } };
  }
}
