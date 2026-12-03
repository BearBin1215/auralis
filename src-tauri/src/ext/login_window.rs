//! 网易云音乐登录窗口（M7）。
//!
//! 上游 `loginWindow.ts` 的做法：开一个独立 BrowserWindow 加载
//! `https://music.163.com/#/login/`（独立 session），页面加载完每 500 ms 轮询
//! session 里的 `MUSIC_U` cookie，拿到就拼成 `MUSIC_U=xxx;` 通过 `send-cookies`
//! 事件发给主窗口，然后销毁登录窗口。
//! 渲染层 `CookieLogin.vue` 监听 `send-cookies`，把收到的字符串当 token 存进
//! localStorage，再用它调用户信息接口。
//!
//! Tauri 这边用 label = `login` 的 WebviewWindow + `WebviewWindow::cookies()` 轮询，
//! 不需要往页面注入脚本读 document.cookie。
//! 安全约束：cookie 值只通过事件交给渲染层，不写日志、不落盘；日志里最多出现长度。

use std::time::{Duration, Instant};

use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::ipc_util;
use crate::AppState;

/// 登录窗口 label；重复打开时靠它找现存窗口。
pub const LOGIN_LABEL: &str = "login";
/// 上游使用的登录地址。
const LOGIN_URL: &str = "https://music.163.com/#/login/";
/// 轮询间隔，与上游一致。
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 最长等待登录时间，超时就关掉窗口，避免后台留一个没人管的轮询线程。
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// 打开登录窗口（`open-login` 通道）。
pub fn open(app: &AppHandle) -> bool {
    if let Some(existing) = app.get_webview_window(LOGIN_LABEL) {
        if existing.is_minimized().unwrap_or(false) {
            let _ = existing.unminimize();
        }
        let _ = existing.show();
        let _ = existing.set_focus();
        return true;
    }

    let language = app
        .try_state::<AppState>()
        .map(|state| {
            state
                .config_copy()
                .pointer("/set/language")
                .and_then(Value::as_str)
                .unwrap_or("zh-CN")
                .to_string()
        })
        .unwrap_or_else(|| "zh-CN".to_string());
    let title = if language.starts_with("zh") {
        "网易云音乐登录"
    } else {
        "NetEase Cloud Music Login"
    };

    let url = match LOGIN_URL.parse::<tauri::Url>() {
        Ok(url) => url,
        Err(err) => {
            eprintln!("[login] 登录地址解析失败: {err}");
            return false;
        }
    };

    let builder = WebviewWindowBuilder::new(app, LOGIN_LABEL, WebviewUrl::External(url))
        .title(title)
        .inner_size(1280.0, 800.0)
        .resizable(true)
        .center();

    let window = match builder.build() {
        Ok(window) => window,
        Err(err) => {
            eprintln!("[login] 创建登录窗口失败: {err}");
            return false;
        }
    };

    println!("[login] 登录窗口已打开");
    let _ = window.set_focus();

    // 轮询放到独立线程：cookies() 需要等主线程事件循环，不能在主线程上自己等自己。
    let poll_app = app.clone();
    if let Err(err) = std::thread::Builder::new()
        .name("login-cookie".into())
        .spawn(move || poll_cookie(poll_app))
    {
        eprintln!("[login] 登录轮询线程启动失败: {err}");
        return false;
    }
    true
}

/// 轮询登录窗口的 cookie，拿到 MUSIC_U 就通知主窗口。
fn poll_cookie(app: AppHandle) {
    let started = Instant::now();
    let mut logged_read_error = false;
    loop {
        std::thread::sleep(POLL_INTERVAL);

        let Some(window) = app.get_webview_window(LOGIN_LABEL) else {
            println!("[login] 登录窗口已关闭，停止轮询");
            return;
        };

        if started.elapsed() > LOGIN_TIMEOUT {
            println!("[login] 等待登录超时，关闭登录窗口");
            let _ = window.destroy();
            return;
        }

        let value = match read_music_u(&window) {
            Ok(value) => value,
            Err(err) => {
                // 页面还没开始导航时 cookie 接口会报错，只提示一次，别刷屏。
                if !logged_read_error {
                    eprintln!("[login] 读取 cookie 失败: {err}");
                    logged_read_error = true;
                }
                continue;
            }
        };
        let Some(value) = value else {
            continue;
        };

        // 与上游一致：只把 MUSIC_U 拼成 cookie 串；值本身不进日志。
        let cookie = format!("MUSIC_U={value};");
        println!(
            "[login] 已获取 MUSIC_U（长度 {}），通知渲染层",
            cookie.len()
        );
        ipc_util::emit_to(
            &app,
            ipc_util::main_label(),
            "send-cookies",
            Value::String(cookie),
        );

        // 关掉登录窗口：上游用 destroy，不用 close（避免页面 beforeunload 拦一下）。
        let _ = window.destroy();
        return;
    }
}

/// 从 WebView 的 cookie 仓库里取 MUSIC_U。
fn read_music_u(window: &WebviewWindow) -> Result<Option<String>, String> {
    let cookies = window.cookies().map_err(|err| err.to_string())?;
    Ok(cookies
        .into_iter()
        .find(|cookie| cookie.name() == "MUSIC_U")
        .map(|cookie| cookie.value().to_string())
        .filter(|value| !value.is_empty()))
}
