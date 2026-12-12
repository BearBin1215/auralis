import { spawn } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { browser } from '@wdio/globals';
import type { TauriCapabilities, TauriServiceGlobalOptions } from '@wdio/tauri-service';

import { prepareFixtures } from './fixtures.ts';

const projectRoot = fileURLToPath(new URL('../../', import.meta.url));
if (process.platform !== 'win32') throw new Error('本项目的原生 E2E 测试需要 Windows。');
const root = process.env.AURALIS_E2E_ROOT ||= mkdtempSync(join(tmpdir(), 'auralis-e2e-'));
const identifier = `com.auralis.app.e2e.${basename(root).replaceAll('-', '').toLowerCase()}`;
const appDataDir = join(process.env.APPDATA!, identifier);
const targetDir = join(projectRoot, 'src-tauri', 'target', 'e2e');
const binary = join(targetDir, 'debug', 'auralis.exe');
const resultsDir = join(projectRoot, 'test-results', basename(root));

process.env.AURALIS_E2E_EXE = binary;
process.env.AURALIS_E2E_APP_DATA = appDataDir;
const capabilities: TauriCapabilities[] = [{
  browserName: 'tauri',
  'tauri:options': { application: binary }
}];

export const config: WebdriverIO.Config = {
  tsConfigPath: fileURLToPath(new URL('../tsconfig.json', import.meta.url)),
  runner: 'local',
  specs: [['./application.e2e.ts', './playback.e2e.ts']],
  suites: { smoke: ['./application.e2e.ts'] },
  maxInstances: 1,
  capabilities,
  services: [[fileURLToPath(new URL('./service.ts', import.meta.url)), {
    driverProvider: 'embedded',
    captureBackendLogs: true,
    captureFrontendLogs: false,
    env: {
      AURALIS_DEBUG_IPC: '1',
      AURALIS_LYRIC_STATUS_FILE: join(root, 'lyric-status.json'),
      AURALIS_AUDIO_STATUS_FILE: join(root, 'audio-status.json'),
      WEBVIEW2_USER_DATA_FOLDER: join(root, 'webview')
    }
  } satisfies TauriServiceGlobalOptions]],
  framework: 'mocha',
  mochaOpts: { ui: 'bdd', timeout: 60000 },
  reporters: ['spec'],
  logLevel: 'warn',
  outputDir: resultsDir,
  waitforTimeout: 15000,
  waitforInterval: 100,
  connectionRetryCount: 0,
  connectionRetryTimeout: 20000,

  async onPrepare() {
    mkdirSync(resultsDir, { recursive: true });
    prepareFixtures(root, appDataDir);
    const override = JSON.parse(readFileSync(new URL('./tauri.conf.json', import.meta.url), 'utf8'));
    override.identifier = identifier;
    const overridePath = join(root, 'tauri.conf.json');
    writeFileSync(overridePath, JSON.stringify(override));
    console.log(`E2E 数据目录：${root}`);
    console.log(`E2E 日志目录：${resultsDir}`);
    await new Promise<void>((resolveBuild, reject) => {
      const child = spawn(process.execPath, [
        join(projectRoot, 'node_modules', '@tauri-apps', 'cli', 'tauri.js'),
        'build', '--debug', '--no-bundle', '--features', 'e2e', '--config', overridePath, '--', '--locked'
      ], {
        cwd: projectRoot,
        env: { ...process.env, CARGO_TARGET_DIR: targetDir },
        stdio: 'inherit',
        windowsHide: true
      });
      child.once('error', reject);
      child.once('exit', code => code === 0 ? resolveBuild() : reject(new Error(`E2E 构建失败，退出码：${code}`)));
    });
  },

  async afterTest(test, _context, { passed }) {
    if (!passed) {
      const name = test.title.replaceAll(/[^\p{L}\p{N}-]/gu, '_');
      await browser.saveScreenshot(resolve(resultsDir, `${name}.png`)).catch(() => {});
      for (const name of ['audio-status.json', 'lyric-status.json']) {
        try { writeFileSync(join(resultsDir, name), readFileSync(join(root, name))); } catch {}
      }
    }
  }
};
