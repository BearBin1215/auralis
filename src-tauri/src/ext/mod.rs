//! 扩展能力：落雪音源 HTTP 代理、自定义音源插件导入、网易云登录窗口、
//! 自动更新、远程控制配置与系统级开关（M7）。
//!
//! 通道处理入口固定在 [`handle_send`] / [`handle_invoke`]，由 `main.rs` 的兜底分支调用。
//! 子模块按功能拆分：
//!   - `http_proxy`：脚本 HTTP 请求；`lx_runtime`：无页面权限的原生脚本执行器；
//!   - `plugins`：`import-custom-api-plugin` / `import-lx-music-script` /
//!     `import-music-source-plugin` / `fetch-music-source-plugin`；
//!   - `login_window`：`open-login` + `send-cookies`；
//!   - `update`：`app-update:*` 与 `app-update:state` 事件；
//!   - `remote`：局域网远程控制 HTTP 服务（手机浏览器控制播放，见模块头注释）；
//!   - `system`：`change-language` / `show-notification` / `update-gpu-acceleration` /
//!     `update-remote-control-config` / `restart` / `get-remote-control-config`。
//!
//! 「外挂音源解析」（`unblock-music`）不在本模块：它由另一个功能域负责。

pub mod http_proxy;
mod login_window;
mod lx_crypto;
pub mod lx_runtime;
mod plugins;
pub mod remote;
pub mod system;
mod update;

use serde_json::Value;
use tauri::AppHandle;

use crate::AppState;

/// 启动时初始化（更新检查状态、当前版本号、按配置决定是否拉起远程控制服务等）。
pub fn init(app: &AppHandle) {
    update::init(app);
    // 远程控制服务：启用时在启动阶段就监听端口；用户改配置后由 system.rs 重新 apply。
    remote::init(app);
}

/// 处理 `ipcRenderer.send` 类通道；返回 `true` 表示已处理。
pub fn handle_send(app: &AppHandle, state: &AppState, channel: &str, args: &Value) -> bool {
    // 登录窗口要建新窗口，必须留在主线程上发起，所以放在这里直接调用。
    if channel == "open-login" {
        login_window::open(app);
        return true;
    }
    system::handle_send(app, state, channel, args)
}

/// 处理 `ipcRenderer.invoke` 类通道；返回 `Some` 表示已处理。
pub fn handle_invoke(
    app: &AppHandle,
    state: &AppState,
    channel: &str,
    args: &Value,
) -> Option<Value> {
    // shim 里 `window.api.restart()` 走的是 invoke（不是 send），两条路都要接。
    if channel == "restart" {
        system::restart(app, state);
    }

    let value = match channel {
        // 音源插件 / 脚本导入。
        "import-custom-api-plugin" => plugins::handle_import_custom_api(app, state),
        "import-lx-music-script" => plugins::handle_import_lx_script(app, state),
        "import-music-source-plugin" => plugins::handle_import_music_source_plugin(app, state),
        "fetch-music-source-plugin" => plugins::handle_fetch_music_source_plugin(state, args),

        // 自动更新。注意 main.rs 里 `app-update:get-state` 有硬编码分支，
        // 这里的分支目前走不到，保留是为了 lead 删掉硬编码后立刻可用。
        "app-update:check" => update::handle_check(app, state, args),
        "app-update:download" => update::handle_download(app, state),
        "app-update:quit-and-install" => update::handle_quit_and_install(app),
        "app-update:open-release-page" => update::handle_open_release_page(),
        "app-update:get-state" => update::handle_get_state(),

        // 远程控制配置。main.rs 里同样是硬编码返回 null，先按上游语义实现。
        "get-remote-control-config" => system::remote_control_config(state),

        _ => return None,
    };
    Some(value)
}
