import './platform/bridge';
import './index.css';
import '@/assets/css/mobile.css';
import 'animate.css';
import 'remixicon/fonts/remixicon.css';

import { createApp } from 'vue';

import i18n from '@/../i18n/renderer';
import router from '@/router';
import pinia from '@/store';

import { migrateSession } from './platform/session';
import directives from './directive';

await migrateSession().catch((error) => console.error('迁移登录状态失败，原凭据保留以便重试:', error));
const { default: App } = await import('./App.vue');
const app = createApp(App);

Object.keys(directives).forEach((key: string) => {
  app.directive(key, directives[key as keyof typeof directives]);
});

app.use(pinia);
app.use(router);
app.use(i18n as any);
app.mount('#app');
