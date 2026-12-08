import axios, { AxiosError, type AxiosResponse, InternalAxiosRequestConfig } from 'axios';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useSettingsStore } from '@/store/modules/settings';

import { useUserStore } from '@/store/modules/user';

import { isElectron, isMobile } from '.';

let setData: any = null;

// 扩展请求配置接口
interface CustomAxiosRequestConfig extends InternalAxiosRequestConfig {
  retryCount?: number;
  noRetry?: boolean;
}

// AURALIS-PATCH: 保留 Axios 业务接口，桌面请求直接调用原生服务，不再访问本机端口。
const request = axios.create({
  baseURL: isTauri() ? undefined : import.meta.env.VITE_API,
  timeout: 15000,
  withCredentials: false,
  ...(isTauri() ? { adapter: async (config) => {
    const params = config.params || {};
    const data = typeof config.data === 'string' ? JSON.parse(config.data) : config.data;
    const command = getCurrentWindow().label === 'lyric' ? 'lyric_ncm_request' : 'ncm_request';
    let result: { status: number; data: any };
    try {
      result = await invoke(command, { request: { path: config.url, method: config.method, params, data, timeoutMs: config.timeout } });
    } catch (error) { throw new AxiosError(String(error), 'ERR_NETWORK', config); }
    const response: AxiosResponse = { ...result, statusText: String(result.status), headers: {}, config };
    if (config.validateStatus && !config.validateStatus(result.status)) {
      throw new AxiosError('网易云 API 请求失败', 'ERR_BAD_RESPONSE', config, undefined, response);
    }
    return response;
  } } : {})
});

// 最大重试次数
const MAX_RETRIES = 1;
// 重试延迟（毫秒）
const RETRY_DELAY = 500;

// 请求拦截器
request.interceptors.request.use(
  (config: CustomAxiosRequestConfig) => {
    setData = useSettingsStore().setData;
    // 只在retryCount未定义时初始化为0
    if (config.retryCount === undefined) {
      config.retryCount = 0;
    }

    // 在请求发送之前做一些处理
    // 在get请求params中添加timestamp
    config.params = {
      ...config.params,
      timestamp: Date.now(),
      device: isElectron ? 'pc' : isMobile ? 'mobile' : 'web'
    };
    const token = isTauri() ? null : localStorage.getItem('token');
    if (token && config.method !== 'post') {
      config.params.cookie = config.params.cookie !== undefined ? config.params.cookie : token;
    } else if (token && config.method === 'post') {
      config.data = {
        ...config.data,
        cookie: token
      };
    }
    if (isElectron && !isTauri()) {
      const proxyConfig = setData?.proxyConfig;
      if (proxyConfig?.enable && ['http', 'https'].includes(proxyConfig?.protocol)) {
        config.params.proxy = `${proxyConfig.protocol}://${proxyConfig.host}:${proxyConfig.port}`;
      }
      if (setData.enableRealIP && setData.realIP) {
        config.params.realIP = setData.realIP;
      }
    }

    return config;
  },
  (error) => {
    // 当请求异常时做一些处理
    return Promise.reject(error);
  }
);

const NO_RETRY_URLS = ['暂时没有'];

// 响应拦截器
request.interceptors.response.use(
  (response) => {
    return response;
  },
  async (error) => {
    console.error('error', error);
    const config = error.config as CustomAxiosRequestConfig;

    // 如果没有配置，直接返回错误
    if (!config) {
      return Promise.reject(error);
    }

    // AURALIS-PATCH: Rust 版 API 把「未登录/登录失效」映射成 HTTP 401（响应体 code=301），
    // 与 Node 版的 301 一并按登出处理。
    if ([301, 401].includes(error.response?.status) && config.params?.noLogin !== true && config.url !== '/logout') {
      // 使用 store mutation 清除用户信息
      const userStore = useUserStore();
      userStore.handleLogout();
      console.log(`301 状态码，清除登录信息后重试第 ${config.retryCount} 次`);
      config.retryCount = 3;
    }

    // 检查是否还可以重试
    if (
      config.retryCount !== undefined &&
      config.retryCount < MAX_RETRIES &&
      !NO_RETRY_URLS.includes(config.url as string) &&
      !config.noRetry
    ) {
      config.retryCount++;
      console.error(`请求重试第 ${config.retryCount} 次`);

      // 延迟重试
      await new Promise((resolve) => setTimeout(resolve, RETRY_DELAY));

      // 重新发起请求
      return request(config);
    }

    console.error(`重试${MAX_RETRIES}次后仍然失败`);
    return Promise.reject(error);
  }
);

export default request;
