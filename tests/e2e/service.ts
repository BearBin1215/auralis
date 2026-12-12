import { rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { launcher as TauriLauncher } from '@wdio/tauri-service';

export { default } from '@wdio/tauri-service';

export class launcher extends TauriLauncher {
  override async onComplete(...args: Parameters<TauriLauncher['onComplete']>) {
    try {
      await super.onComplete(...args);
    } finally {
      // WebView2 退出后再删除本次运行生成的数据目录。
      const root = resolve(process.env.AURALIS_E2E_ROOT!);
      if (dirname(root) !== resolve(tmpdir()) || !/^auralis-e2e-[a-z0-9]+$/i.test(basename(root))) {
        throw new Error(`拒绝清理非 E2E 临时目录：${root}`);
      }
      const identifier = `com.auralis.app.e2e.${basename(root).replaceAll('-', '').toLowerCase()}`;
      for (const directory of new Set([root, join(process.env.APPDATA!, identifier), join(process.env.LOCALAPPDATA!, identifier)])) {
        rmSync(directory, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
      }
    }
  }
}
