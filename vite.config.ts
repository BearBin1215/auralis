import vue from '@vitejs/plugin-vue';
import { resolve } from 'node:path';
import AutoImport from 'unplugin-auto-import/vite';
import { NaiveUiResolver } from 'unplugin-vue-components/resolvers';
import Components from 'unplugin-vue-components/vite';
import { defineConfig } from 'vite';

const RENDERER = resolve(import.meta.dirname, 'src/renderer');

export default defineConfig({
  base: './',
  root: RENDERER,
  publicDir: resolve(import.meta.dirname, 'public'),
  resolve: {
    alias: {
      '@': RENDERER,
      '@renderer': RENDERER,
      '@i18n': resolve(import.meta.dirname, 'src/i18n'),
      '@shared': resolve(import.meta.dirname, 'src/shared')
    }
  },
  plugins: [
    vue(),
    AutoImport({
      dts: resolve(RENDERER, 'auto-imports.d.ts'),
      imports: [
        'vue',
        {
          'naive-ui': ['useDialog', 'useMessage', 'useNotification', 'useLoadingBar']
        }
      ]
    }),
    Components({
      dts: resolve(RENDERER, 'components.d.ts'),
      resolvers: [NaiveUiResolver()]
    })
  ],
  clearScreen: false,
  server: {
    host: '127.0.0.1',
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**', '**/.upstream/**']
    }
  },
  envPrefix: ['VITE_', 'TAURI_ENV_*'],
  build: {
    target: 'chrome110',
    outDir: resolve(import.meta.dirname, 'dist'),
    emptyOutDir: true,
    sourcemap: false
  }
});