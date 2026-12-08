import './platform/bridge';
import './index.css';
import '@/assets/css/mobile.css';
import 'animate.css';
import 'remixicon/fonts/remixicon.css';

import { migrateSession } from './platform/session';

await migrateSession().catch((error) => console.error('迁移登录状态失败，原凭据保留以便重试:', error));

// AURALIS-PATCH: 路由和 store 的依赖在模块加载时读取 window.electron，等兼容层安装后再加载它们。
await import('./mountApp');
