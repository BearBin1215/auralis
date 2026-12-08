/**
 * 落雪音乐 (LX Music) 音源脚本执行器
 *
 * 核心职责：
 * 1. 解析脚本元信息
 * 2. 桌面端在原生 QuickJS、浏览器预览在 Worker 中隔离执行用户脚本
 * 3. 模拟 globalThis.lx API
 * 4. 验证脚本初始化并读取支持的音源
 */

import { invoke, isTauri } from '@tauri-apps/api/core';
import type {
  LxInitedData,
  LxScriptInfo,
  LxSourceConfig,
  LxSourceKey
} from '@/types/lxMusic';

type WorkerInitializeMessage = {
  type: 'initialize';
  script: string;
  scriptInfo: LxScriptInfo;
};

type WorkerHttpResponseMessage = {
  type: 'http-response';
  requestId: string;
  response: any;
  body: any;
  error?: string;
};

type RunnerToWorkerMessage =
  | WorkerInitializeMessage
  | WorkerHttpResponseMessage;

type WorkerInitializedMessage = {
  type: 'initialized';
  data: LxInitedData;
};

type WorkerScriptErrorMessage = {
  type: 'script-error';
  message: string;
};

type WorkerHttpRequestMessage = {
  type: 'http-request';
  requestId: string;
  url: string;
  options: any;
};

type WorkerLogMessage = {
  type: 'log';
  level: 'log' | 'warn' | 'error' | 'info';
  args: any[];
};

type WorkerToRunnerMessage =
  | WorkerInitializedMessage
  | WorkerScriptErrorMessage
  | WorkerHttpRequestMessage
  | WorkerLogMessage;

/**
 * 解析脚本头部注释中的元信息
 */
export const parseScriptInfo = (script: string): LxScriptInfo => {
  const info: LxScriptInfo = {
    name: '未知音源',
    rawScript: script
  };

  const headerMatch = script.match(/^\/\*+[\s\S]*?\*\//);
  if (!headerMatch) {
    console.warn('[parseScriptInfo] 未找到脚本头部注释块');
    return info;
  }

  const header = headerMatch[0];

  const nameMatch = header.match(/@name\s+(.+?)(?:\r?\n|\*\/)/);
  if (nameMatch) {
    info.name = nameMatch[1].trim().replace(/^\*\s*/, '');
  } else {
    console.warn('[parseScriptInfo] 未找到 @name 标签');
  }

  const descMatch = header.match(/@description\s+(.+?)(?:\r?\n|\*\/)/);
  if (descMatch) {
    info.description = descMatch[1].trim().replace(/^\*\s*/, '');
  }

  const versionMatch = header.match(/@version\s+(.+?)(?:\r?\n|\*\/)/);
  if (versionMatch) {
    info.version = versionMatch[1].trim().replace(/^\*\s*/, '');
  }

  const authorMatch = header.match(/@author\s+(.+?)(?:\r?\n|\*\/)/);
  if (authorMatch) {
    info.author = authorMatch[1].trim().replace(/^\*\s*/, '');
  }

  const homepageMatch = header.match(/@homepage\s+(.+?)(?:\r?\n|\*\/)/);
  if (homepageMatch) {
    info.homepage = homepageMatch[1].trim().replace(/^\*\s*/, '');
  }

  return info;
};

/**
 * 落雪音源脚本执行器
 * AURALIS-PATCH: 桌面端调用原生运行时，浏览器预览使用 Worker。
 */
export class LxMusicSourceRunner {
  private script: string;
  private scriptInfo: LxScriptInfo;
  private sources: Partial<Record<LxSourceKey, LxSourceConfig>> = {};
  private initPromise: Promise<LxInitedData> | null = null;

  private worker: Worker | null = null;
  private pendingHttpCancels = new Map<string, () => void>();

  private initResolver: ((data: LxInitedData) => void) | null = null;
  private initRejecter: ((error: Error) => void) | null = null;
  private initTimeoutId: number | null = null;

  constructor(script: string) {
    this.script = script;
    this.scriptInfo = parseScriptInfo(script);
  }

  /**
   * 获取支持的音源列表
   */
  getSources(): Partial<Record<LxSourceKey, LxSourceConfig>> {
    return this.sources;
  }

  private ensureWorker(): Worker {
    if (this.worker) {
      return this.worker;
    }

    const worker = new Worker(new URL('./workers/lxScriptSandbox.worker.ts', import.meta.url), {
      type: 'module'
    });

    worker.onmessage = (event: MessageEvent<WorkerToRunnerMessage>) => {
      this.handleWorkerMessage(event.data);
    };
    worker.onerror = (event) => {
      const message = event.message || '脚本 Worker 运行错误';
      console.error('[LxMusicRunner] Worker error:', message);
      this.rejectInitialization(new Error(message));
    };

    this.worker = worker;
    return worker;
  }

  private clearInitState() {
    this.initResolver = null;
    this.initRejecter = null;
    if (this.initTimeoutId) {
      clearTimeout(this.initTimeoutId);
      this.initTimeoutId = null;
    }
  }

  private rejectInitialization(error: Error) {
    if (this.initRejecter) {
      this.initRejecter(error);
    }
    this.clearInitState();
    this.initPromise = null;
  }

  private resolveInitialization(data: LxInitedData) {
    if (this.initResolver) {
      this.initResolver(data);
    }
    this.clearInitState();
  }

  private postToWorker(message: RunnerToWorkerMessage) {
    const worker = this.ensureWorker();
    worker.postMessage(message);
  }

  private handleWorkerMessage(message: WorkerToRunnerMessage) {
    switch (message.type) {
      case 'initialized':
        this.sources = message.data.sources;
        console.log('[LxMusicRunner] 初始化成功:', message.data.sources);
        this.resolveInitialization(message.data);
        break;

      case 'script-error':
        console.error('[LxMusicRunner] 脚本初始化失败:', message.message);
        this.rejectInitialization(new Error(message.message));
        break;

      case 'http-request':
        this.handleWorkerHttpRequest(message);
        break;

      case 'log':
        if (message.level === 'error') {
          console.error('[LxScript]', ...message.args);
        } else if (message.level === 'warn') {
          console.warn('[LxScript]', ...message.args);
        } else if (message.level === 'info') {
          console.info('[LxScript]', ...message.args);
        } else {
          console.log('[LxScript]', ...message.args);
        }
        break;

      default:
        break;
    }
  }

  private handleWorkerHttpRequest(message: WorkerHttpRequestMessage) {
    const cancel = this.handleHttpRequest(
      message.url,
      message.options,
      (error: Error | null, response: any, body: any) => {
        this.pendingHttpCancels.delete(message.requestId);

        this.postToWorker({
          type: 'http-response',
          requestId: message.requestId,
          response,
          body,
          error: error?.message
        });
      }
    );

    this.pendingHttpCancels.set(message.requestId, cancel);
  }

  /**
   * 初始化执行器
   */
  async initialize(): Promise<LxInitedData> {
    if (isTauri()) {
      if (this.initPromise) return this.initPromise;
      this.initPromise = invoke<LxInitedData>('lx_execute', { script: this.script, payload: null }).then((data) => {
        this.sources = data.sources;
        return data;
      }).catch((error) => { this.initPromise = null; throw error; });
      return this.initPromise;
    }
    if (this.initPromise) return this.initPromise;
    this.initPromise = new Promise<LxInitedData>((resolve, reject) => {
      this.initResolver = resolve;
      this.initRejecter = reject;
      this.initTimeoutId = window.setTimeout(() => {
        this.rejectInitialization(new Error('脚本初始化超时'));
      }, 10000);
    });

    this.postToWorker({
      type: 'initialize',
      script: this.script,
      scriptInfo: this.scriptInfo
    });

    return this.initPromise;
  }

  /**
   * 浏览器预览的 Worker 使用 fetch；桌面脚本在原生运行时发起请求。
   */
  private handleHttpRequest(
    url: string,
    options: any,
    callback: (err: Error | null, resp: any, body: any) => void
  ): () => void {

    const timeout = options.timeout || 30000;
    const controller = new AbortController();
    const fetchOptions: RequestInit = {
      method: options.method || 'GET',
      headers: {
        'User-Agent': 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36',
        ...options.headers
      },
      signal: controller.signal,
      mode: 'cors',
      credentials: 'omit'
    };

    if (options.body) {
      fetchOptions.body = options.body;
    } else if (options.form) {
      fetchOptions.body = new URLSearchParams(options.form);
      fetchOptions.headers = {
        ...fetchOptions.headers,
        'Content-Type': 'application/x-www-form-urlencoded'
      };
    } else if (options.formData) {
      const formData = new FormData();
      for (const [key, value] of Object.entries(options.formData)) {
        formData.append(key, value as string);
      }
      fetchOptions.body = formData;
    }

    const timeoutId = window.setTimeout(() => {
      controller.abort();
    }, timeout);

    fetch(url, fetchOptions)
      .then(async (response) => {
        clearTimeout(timeoutId);
        const rawBody = await response.text();

        let parsedBody: any = rawBody;
        const contentType = response.headers.get('content-type') || '';
        if (
          contentType.includes('application/json') ||
          rawBody.startsWith('{') ||
          rawBody.startsWith('[')
        ) {
          try {
            parsedBody = JSON.parse(rawBody);
          } catch {
            // keep raw text
          }
        }

        callback(
          null,
          {
            statusCode: response.status,
            headers: Object.fromEntries(response.headers.entries()),
            body: parsedBody
          },
          parsedBody
        );
      })
      .catch((error) => {
        clearTimeout(timeoutId);
        callback(error, null, null);
      });

    return () => controller.abort();
  }

  /**
   * 销毁执行器
   */
  dispose() {
    this.pendingHttpCancels.forEach((cancel) => {
      try {
        cancel();
      } catch {
        // ignore
      }
    });
    this.pendingHttpCancels.clear();

    this.clearInitState();

    if (this.worker) {
      this.worker.terminate();
      this.worker = null;
    }

    this.initPromise = null;
    this.sources = {};
  }
}

// 全局单例
let runnerInstance: LxMusicSourceRunner | null = null;

/**
 * 设置落雪音源执行器实例
 */
export const setLxMusicRunner = (runner: LxMusicSourceRunner | null): void => {
  if (runnerInstance && runnerInstance !== runner) {
    runnerInstance.dispose();
  }
  runnerInstance = runner;
};

/**
 * 初始化落雪音源执行器（从脚本内容）
 */
export const initLxMusicRunner = async (script: string): Promise<LxMusicSourceRunner> => {
  if (runnerInstance) {
    runnerInstance.dispose();
  }

  const runner = new LxMusicSourceRunner(script);
  await runner.initialize();

  runnerInstance = runner;
  return runner;
};
