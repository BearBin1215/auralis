# NOTICE — 归属与第三方组件声明

本文件说明 Auralis 的代码来源、许可状态，以及随安装包分发的第三方组件与其许可证。安装包会把 `LICENSE`、`LICENSE.upstream` 与本文件三份一起装到应用目录，供最终用户查阅。

## 1. 代码来源与归属

| 部分 | 来源 | 许可 |
| --- | --- | --- |
| 界面与业务逻辑（`src/renderer/**`、`src/i18n/**`、`src/shared/**`、上游图片/图标字体等静态资源） | [algerkong/AlgerMusicPlayer](https://github.com/algerkong/AlgerMusicPlayer) v5.1.0（commit `59f7114`），原样导入后按 `docs/patches.md` 打补丁 | MIT，全文见 [`LICENSE.upstream`](LICENSE.upstream) |
| Rust 后端（`src-tauri/src/**`）、Tauri 配置、构建脚本、本文件 | 本项目重写 / 新增 | 见第 2 节 |

上游的 Electron 主进程（`src/main/**`）与 preload（`src/preload/**`）没有导入，由 Rust + Tauri 后端替代。上游 README、文档图片、`android/` 等未随本项目分发。

应用图标（`branding/logo.svg`、`src-tauri/icons/**`）为本项目自行提供的几何图形标记（由项目所有者提供），不再使用上游仓库的 `build/icon.png`；界面里其余上游图片/图标字体等静态资源仍按上游 MIT 许可使用。

## 2. 本项目自身的许可状态

- `README.md`「许可」节声明：上游代码 MIT，本项目新增部分同样按 MIT 发布。
- 根目录已补 `LICENSE`（MIT，版权人写 `Auralis contributors`），只覆盖本项目新增的 Rust 后端、Tauri 配置与脚本；上游渲染层仍以 `LICENSE.upstream` 为准。
- 上游 MIT 许可要求保留版权与许可声明，因此无论本项目自身选择什么许可，`LICENSE.upstream` 都必须随代码与安装包一起分发。

## 3. 随应用分发的第三方组件

版本以 `src-tauri/Cargo.lock` 与 `pnpm-lock.yaml` 为准，下表只列主要组件与许可证名称。

### 3.1 Rust 后端

| 组件 | 用途 | 许可证 |
| --- | --- | --- |
| Tauri 2.13（`tauri`、`tauri-build`）、`tauri-plugin-single-instance` | 桌面外壳、窗口/托盘/快捷键、NSIS 打包、单实例 | Apache-2.0 OR MIT |
| rodio 0.21 | 音频输出 | MIT OR Apache-2.0 |
| symphonia 0.5 | 音频解码（mp3/flac/m4a 等） | MPL-2.0 |
| cpal 0.16 | 系统音频设备枚举与输出 | Apache-2.0 |
| ncm-api-rs 0.1 | 进程内网易云 API | WTFPL |
| lofty 0.22 | 音频标签与内嵌封面读取 | MIT OR Apache-2.0 |
| reqwest 0.12 | HTTP 客户端 | MIT OR Apache-2.0 |
| tokio 1.54 | 异步运行时 | MIT |
| axum 0.8、tower 0.5、tower-http 0.6 | 进程内 API 路由与其依赖 | MIT |
| rquickjs 0.8 / QuickJS | 原生 LX 脚本运行时 | MIT |
| md-5、aes、cbc、ecb、cfb-mode、ctr、ofb、rsa、flate2 | LX 加密、解密与压缩兼容 | MIT OR Apache-2.0 |
| serde 1、serde_json 1 | 序列化 | MIT OR Apache-2.0 |
| `windows`、`windows-core`、`windows-future` | Win32 / SMTC / WebView2 绑定 | MIT OR Apache-2.0 |
| `webview2-com` | WebView2 COM 接口绑定 | MIT |
| rfd 0.15 | 原生文件夹选择框 | MIT |
| walkdir 2.5 | 曲库目录遍历 | Unlicense/MIT |
| base64、sha1、sha2、rand | 编码、哈希签名、随机数 | MIT OR Apache-2.0 |
| urlencoding、winreg | URL 编码、注册表读写 | MIT |

其中 symphonia 为 MPL-2.0：本项目未修改其源码，按 MPL-2.0 要求保留其许可证声明即可，不要求本项目整体改用 MPL。

### 3.2 前端渲染层

| 组件 | 用途 | 许可证 |
| --- | --- | --- |
| Vue 3.5、vue-router 4、pinia 3、pinia-plugin-persistedstate 4、@vueuse/core 11、vue-i18n 11 | 界面框架与状态管理 | MIT |
| naive-ui 2.43 | 组件库 | MIT |
| axios、lodash、marked、tinycolor2、crypto-js、jsencrypt、pinyin-match、animate.css | 网络、工具函数、Markdown、颜色、加密、搜索匹配、动画 | MIT |
| remixicon 4.7 | 图标字体 | Apache-2.0 |
| @tauri-apps/api 2 | 前端调用 Tauri 命令 | Apache-2.0 OR MIT |

Vite、TypeScript、Sass、Tailwind、vue-tsc 等只参与构建，不会打包进安装包，不计入分发清单。

### 3.3 打包与运行时依赖

- NSIS：Tauri 用它生成 Windows 安装包。NSIS 自身按 zlib/libpng 许可分发，构建工具不随应用分发。
- WebView2 运行时：由微软分发，安装器在系统缺少时引导安装，本项目不打包其二进制。

## 4. 字体与图标

- 界面图标来自 `remixicon`（Apache-2.0）与上游渲染层自带的 iconfont 字体，随上游 MIT 代码一并导入。
- 应用图标、托盘图标、安装器图标均由本项目自有图标生成：源图 `branding/logo.svg`（由项目所有者提供），用 `pnpm tauri icon branding/logo.svg` 生成 `src-tauri/icons/**`，不再使用上游 `build/icon.png`；图标版权归本项目，按本项目 `LICENSE`（MIT）分发。
- 歌词、封面等用户内容版权归各自权利人，本项目只做本地展示与缓存，不主张任何权利。

## 5. 第三方服务

播放、搜索、歌词、音源等能力依赖网易云音乐等外部服务与用户自行导入的音源脚本；本项目不内置任何音乐内容，也不对第三方服务的可用性与合法性作担保。