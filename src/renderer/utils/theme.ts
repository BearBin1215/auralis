import { usePreferredDark } from '@vueuse/core';
import { watch } from 'vue';

export type ThemeType = 'dark' | 'light';

const preferredDark = usePreferredDark();

// 检测系统主题
export const getSystemTheme = (): ThemeType => (preferredDark.value ? 'dark' : 'light');

// 应用主题
export const applyTheme = (theme: ThemeType) => {
  // 使用 Tailwind 的暗色主题类
  document.documentElement.classList.toggle('dark', theme === 'dark');

  // 保存主题到本地存储
  localStorage.setItem('theme', theme);
};

// 获取当前主题
export const getCurrentTheme = (): ThemeType => {
  return (localStorage.getItem('theme') as ThemeType) || 'light';
};

// 监听系统主题变化
export const watchSystemTheme = (callback: (theme: ThemeType) => void) => {
  return watch(preferredDark, (dark) => {
    callback(dark ? 'dark' : 'light');
  });
};
