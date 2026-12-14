# 测试

## 运行

在 Windows 上安装项目的 Node、pnpm、Rust MSVC 工具链和 WebView2 后执行：

```powershell
pnpm install --frozen-lockfile
pnpm build                       # 生成渲染层自动导入声明
pnpm typecheck                   # 渲染层与测试类型检查
pnpm test                        # 前端状态、本地播放与桥接单元测试
pnpm test:e2e                    # 真实应用 E2E，包含播放和后台生命周期
pnpm test:e2e --suite smoke      # 无音频设备时运行的应用与原生边界测试
```

完整 E2E 需要可用的 Windows 音频输出设备。测试音频为运行时生成的静音 WAV，无须音乐文件、账号或付费音源。音源请求使用本地 HTTP 夹具；测试不以远程音乐服务的响应作为断言依据。界面正常启动时仍可能发送在线内容请求。测试期间会显示应用和原生歌词窗口。

`pnpm test:e2e` 在 WebdriverIO 的 `onPrepare` 阶段调用 Tauri CLI，以 `--debug --no-bundle --features e2e` 构建真实应用，并通过 `--locked` 检查 Cargo 锁文件。测试使用正常打包的前端，无须另行启动 Vite 或手动连接调试端口。Rust 产物位于 `src-tauri/target/e2e/debug/auralis.exe`，后续运行复用 Cargo 编译缓存。同一工作目录应依次运行 E2E，避免并发覆盖测试程序。

## 官方方案与依赖

测试用例、配置与辅助模块使用 TypeScript。WebdriverIO 通过 `tsx` 加载 `tests/e2e/wdio.conf.ts`，单元测试通过 `node --import=tsx --test` 运行。`tsx` 负责转换和执行；`pnpm typecheck` 另以 `tests/tsconfig.json` 对测试目录执行严格类型检查，CI 使用同一命令。

采用 [Tauri 官方 WebDriver 文档](https://v2.tauri.app/develop/tests/webdriver/) 推荐的 WebdriverIO 与 `@wdio/tauri-service`，使用默认的内嵌 WebDriver 方案。服务负责启动应用、建立 WebDriver 会话与关闭应用，无须安装 `tauri-driver` 或匹配 EdgeDriver。服务配置见 [WebdriverIO 的 Tauri 文档](https://webdriver.io/docs/desktop-testing/tauri)。

`tauri-plugin-wdio-webdriver` 提供进程内的 WebDriver 服务，作为 Cargo 可选依赖，仅在 `e2e` feature 下注册。用例通过标准 WebDriver 脚本执行能力调用真实 Tauri API，无须引入用于 IPC mock 的 `tauri-plugin-wdio` 或前端插件。全局 Tauri API 与测试权限仅由 `tests/e2e/tauri.conf.json` 添加，普通构建不启用测试插件和权限，渲染层源码无测试分支。

当前固定 `tauri-plugin-wdio-webdriver = 2.0.0-next.1`：其稳定版依赖旧的 GTK/WebKit 系列，会导致 Cargo 将项目的 Tauri 2.13 降级。固定的预发布版与 Tauri 2.13 使用同一系列依赖，需要 Rust 1.92 或更新版本。项目使用 Rust stable，更新插件时应同时检查 Tauri 版本与锁文件变化。

## 数据隔离与生命周期

每次运行生成随机临时目录和 `com.auralis.app.e2e.<随机值>` 应用标识，配置、会话、授权记录、WebView profile、音乐文件和缓存均与正常应用分离。测试在启动前写入夹具目录授权，运行期间仍通过真实权限检查，越权读取和设置修改应被拒绝。随机标识也隔离单实例锁。

测试文件在同一个 worker 中依次运行，避免并发修改原生播放队列。销毁和挂起场景通过原生诊断文件观察后台播放与歌词，再次启动同一测试程序触发单实例唤起，验证界面恢复后采用原生状态。原生歌词窗口不创建额外 WebView。

WebdriverIO 服务关闭应用后删除本次运行的数据目录。诊断结果保存在 `test-results/auralis-e2e-<随机值>/`，包含服务日志、worker 日志，以及失败时的截图和音频、歌词状态快照。目录由 Git 忽略。

## 测试位置与覆盖

| 位置 | 内容 |
| --- | --- |
| `tests/unit/*.test.ts` | IPC 订阅生命周期、设置保存顺序、队列镜像、过期播放请求、倍速与状态恢复、本地曲库授权与播放队列 |
| `tests/e2e/application.e2e.ts` | 打包界面、导航与设置持久化、目录权限、自定义音源解析与失败请求 |
| `tests/e2e/playback.e2e.ts` | 播放按钮、暂停和恢复、连续切歌、定位、界面重载、原生歌词与缓存、销毁与挂起后台续播、迷你窗口恢复、定时暂停与 LX 解析 |
| `src-tauri` 中的 Rust 测试 | 原生调度、文件权限、DPAPI 加解密、窗口消息、歌词绘制与其他模块逻辑 |

单元测试重点覆盖异步乱序、失败重试与状态归属；E2E 重点覆盖真实界面与原生模块之间的交互。倍速使用非默认值验证恢复与进度插值，播放和暂停状态分别保留。歌词缓存通过后台切歌后实际加载歌词验证，LX 音源通过后台解析并播放验证。

桌面歌词输入回归使用隐藏窗口，覆盖拖动与缩放在位置轮询后继续保持、原始鼠标松键后停止、交换左右键的主按钮映射，以及临时 Raw Input 登记的恢复。登记恢复测试仅修改测试进程的鼠标登记，不捕获或移动系统鼠标。跨权限场景还需手动验证：以普通权限启动播放器，使管理员权限的 DSH 或 VS Code 保持前台，拖动和缩放歌词，并在歌词窗口外松开鼠标，确认窗口停止移动且前台焦点保持不变。

`scripts/test-windows-integrations.ps1` 检查 NSIS hooks 与注册表行为，`scripts/measure-memory.ps1` 测量进程内存，审计脚本检查上游调用与桥接覆盖；这些工具具有独立用途，继续保留。原有 CDP 应用回归脚本已由 E2E 替代，模拟边界的单元测试迁入 `tests/unit`。

发布工作流执行不需要音频设备的 `smoke` 套件，并在失败时上传诊断目录。播放、原生歌词与后台生命周期的完整套件应在具有音频设备的 Windows 桌面上执行。
