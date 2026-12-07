/**
 * 收藏镜像（AMP-PATCH）
 *
 * 界面被后台策略销毁/挂起后，托盘的「收藏」和全局快捷键由 Rust 处理；Rust 需要知道
 * 「当前哪些歌已收藏」才能翻转，也要把后台翻过的结果在界面重建时合并回本地列表
 * （否则 localStorage 里的旧列表会把后台那次收藏覆盖掉）。
 *
 * 双向约定：
 * - 渲染层 → Rust：`favorite:sync`，带完整 id 列表与登录 cookie；
 * - Rust → 渲染层：`favorite:take-changes`，取走后台期间的变更并清空。
 */
import { watch } from 'vue';

import { useFavoriteStore } from '@/store/modules/favorite';
import { useUserStore } from '@/store/modules/user';
import { isElectron } from '@/utils';

interface FavoriteChange {
  id: string | number;
  favorite: boolean;
}

let started = false;
let paused = false;
export const pauseFavoriteMirror = (value: boolean) => {
  paused = value;
  if (!value && started) syncFavorites();
};

/** 把当前收藏列表与登录态同步给 Rust。 */
const syncFavorites = () => {
  if (paused) return;
  const electron = (window as any).electron;
  if (!electron?.ipcRenderer) return;
  const store = useFavoriteStore();
  const payload: Record<string, unknown> = { ids: [...store.favoriteList] };
  const cookie = localStorage.getItem('token') || '';
  if (cookie) payload.cookie = cookie;
  try {
    electron.ipcRenderer.send('favorite:sync', payload);
  } catch (error) {
    console.warn('[favoriteMirror] 同步收藏失败:', error);
  }
};

/** 启动镜像；收藏列表任何变化都重新同步（登录后 token 变化时由列表刷新带上）。 */
export const initFavoriteMirror = () => {
  if (!isElectron || started) return;
  started = true;
  const store = useFavoriteStore();
  const userStore = useUserStore();
  // 登录/退出后 cookie 变了也要重发一次，否则后台收藏会带着旧登录态调接口。
  watch([() => store.favoriteList, () => userStore.user?.userId], syncFavorites, {
    deep: true,
    immediate: true
  });
};

/**
 * 合并后台期间的收藏变更。
 *
 * 直接改本地列表而不调 `addToFavorite`：Rust 已经把 `/like` 调过了，这里再调一次
 * 只会重复请求；改完由上面的 watch 重新同步给 Rust。
 */
export const applyBackgroundFavorites = async (pending?: FavoriteChange[]) => {
  if (!isElectron) return;
  const electron = (window as any).electron;
  if (!electron?.ipcRenderer) return;

  try {
    const changes = (pending ?? await electron.ipcRenderer.invoke('favorite:take-changes')) as
      | FavoriteChange[]
      | null;
    if (!Array.isArray(changes) || changes.length === 0) return;

    const store = useFavoriteStore();
    for (const change of changes) {
      const id = Number(change.id);
      if (!Number.isFinite(id)) continue;
      if (change.favorite) {
        if (!store.favoriteList.includes(id)) {
          store.favoriteList.push(id);
        }
      } else {
        store.favoriteList = store.favoriteList.filter((item) => item !== id);
      }
    }
    console.log('[favoriteMirror] 已合并后台收藏变更:', changes.length);
  } catch (error) {
    console.warn('[favoriteMirror] 合并后台收藏变更失败:', error);
  }
};
