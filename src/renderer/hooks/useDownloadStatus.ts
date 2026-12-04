import { computed, ref } from 'vue';
import { useRouter } from 'vue-router';

// 模块级共享状态：搜索栏角标、下载抽屉、下载页共用同一份任务列表。
// 事件驱动的列表会漏任务：下载页挂载晚于入队时收不到 queued 事件，WebView 被挂起
// 期间事件全部丢失。漏掉的部分靠 syncDownloadTasks 与 Rust 队列核对。
const downloadList = ref<any[]>([]);
let initialized = false;

// 「完成事件」与「快照核对」之间存在毫秒级竞态：刚结束的任务可能被稍旧的快照补回列表。
// 记住最近结束的文件名，短暂跳过即可。
const recentlyFinished = new Map<string, number>();
const FINISHED_TTL = 10_000;

const isRecentlyFinished = (filename: string) => {
  const at = recentlyFinished.get(filename);
  if (at === undefined) return false;
  if (Date.now() - at > FINISHED_TTL) {
    recentlyFinished.delete(filename);
    return false;
  }
  return true;
};

const markFinished = (filename: string) => {
  if (filename) recentlyFinished.set(filename, Date.now());
};

const upsertTask = (data: any) => {
  const existing = downloadList.value.find((item) => item.filename === data.filename);
  if (existing) {
    Object.assign(existing, {
      ...data,
      songInfo: data.songInfo || existing.songInfo
    });
  } else {
    downloadList.value.push({ ...data });
  }
};

const removeTask = (filename: string) => {
  downloadList.value = downloadList.value.filter((item) => item.filename !== filename);
};

/** 与 Rust 下载队列核对：补回页面未挂载 / WebView 挂起期间错过的排队与进度任务。 */
export const syncDownloadTasks = async () => {
  const ipcRenderer = window.electron?.ipcRenderer;
  if (!ipcRenderer) return;

  try {
    const tasks = await ipcRenderer.invoke('get-downloading-tasks');
    if (!Array.isArray(tasks)) return;

    const existing = new Map(downloadList.value.map((item) => [item.filename, item]));
    downloadList.value = tasks
      .filter((task) => task && task.filename && !isRecentlyFinished(task.filename))
      .map((task) => {
        const previous = existing.get(task.filename);
        return previous
          ? { ...previous, ...task, songInfo: task.songInfo || previous.songInfo }
          : { ...task };
      });
  } catch (error) {
    console.warn('同步下载任务失败:', error);
  }
};

const initDownloadListeners = () => {
  if (initialized) return;

  const ipcRenderer = window.electron?.ipcRenderer;
  if (!ipcRenderer) return;

  ipcRenderer.on('music-download-progress', (_, data) => {
    if (data.progress === 100) {
      data.status = 'completed';
    }

    upsertTask(data);

    if (data.status === 'completed') {
      markFinished(data.filename);
      removeTask(data.filename);
    }
  });

  ipcRenderer.on('music-download-complete', (_, data) => {
    markFinished(data.filename);

    if (data.success) {
      removeTask(data.filename);
      return;
    }

    const existingItem = downloadList.value.find((item) => item.filename === data.filename);
    if (existingItem) {
      Object.assign(existingItem, {
        status: 'error',
        error: data.error,
        progress: 0
      });
      setTimeout(() => removeTask(data.filename), 3000);
    }
  });

  ipcRenderer.on('music-download-queued', (_, data) => {
    if (!data.filename) return;
    // 同名文件重新入队时清掉「最近完成」标记：新任务不能被上次完成的去重逻辑滤掉
    recentlyFinished.delete(data.filename);
    upsertTask({
      filename: data.filename,
      progress: 0,
      loaded: 0,
      total: 0,
      path: '',
      status: 'queued',
      songInfo: data.songInfo
    });
  });

  // 挂起期间的事件收不到，恢复可见（以及页面重新挂载调用 sync）时和 Rust 队列核对。
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) {
      void syncDownloadTasks();
    }
  });

  void syncDownloadTasks();
  initialized = true;
};

export const useDownloadStatus = () => {
  const router = useRouter();
  initDownloadListeners();

  // 排队中的任务也算下载任务：角标要反映「还有多少首没下完」，而不只是正在下载的那几首。
  const downloadingCount = computed(
    () => downloadList.value.filter((item) => item.status !== 'error').length
  );

  const navigateToDownloads = () => {
    router.push('/downloads');
  };

  return {
    downloadList,
    downloadingCount,
    navigateToDownloads,
    syncDownloadTasks
  };
};
