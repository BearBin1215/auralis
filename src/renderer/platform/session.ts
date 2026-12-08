// AURALIS-PATCH: 页面只保留登录标记；Cookie 由原生服务加密保存和使用。
import { invoke, isTauri } from '@tauri-apps/api/core';

export const hasSession = (): boolean => isTauri()
  ? !!(window as any).__AURALIS_BOOTSTRAP__?.authenticated
  : !!localStorage.getItem('token');

export async function refreshSession(): Promise<boolean> {
  if (!isTauri()) return hasSession();
  const authenticated = await invoke<boolean>('session_status');
  (window as any).__AURALIS_BOOTSTRAP__.authenticated = authenticated;
  return authenticated;
}

export async function saveSession(cookie: string | null): Promise<void> {
  if (isTauri()) {
    const authenticated = await invoke<boolean>('session_set', { cookie });
    (window as any).__AURALIS_BOOTSTRAP__.authenticated = authenticated;
    localStorage.removeItem('token');
  } else if (cookie) localStorage.setItem('token', cookie);
  else localStorage.removeItem('token');
}

export async function migrateSession(): Promise<void> {
  if (!isTauri() || window.location.hash.includes('/lyric')) return;
  const legacy = localStorage.getItem('token');
  if (legacy) { await saveSession(legacy); }
}

// AURALIS-PATCH: 先验证新凭据，失败时保留原登录态。
export async function validateSession(cookie: string): Promise<any> {
  if (isTauri()) {
    const user = await invoke('session_validate', { cookie });
    await refreshSession();
    localStorage.removeItem('token');
    return user;
  }
  const previous = localStorage.getItem('token');
  localStorage.setItem('token', cookie);
  try {
    const { getUserDetail } = await import('@/api/login');
    const { data } = await getUserDetail();
    if (!data?.profile) throw new Error('凭据无效');
    return data;
  } catch (error) {
    if (previous) localStorage.setItem('token', previous);
    else localStorage.removeItem('token');
    throw error;
  }
}
