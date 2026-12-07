//! Electron 通道过渡期的窗口权限检查；应用命令同时由 Tauri ACL 限制。
pub fn check(label: &str, channel: &str, send: bool) -> Result<(), String> {
    if label == crate::MAIN_LABEL {
        return Ok(());
    }
    // 仅供本机 debug 回归脚本使用，发布构建不开放。
    if cfg!(debug_assertions)
        && crate::debug_ipc_enabled()
        && label == "lyric"
        && matches!(
            (channel, send),
            ("debug-dispatch", true) | ("debug-restart-output", false)
        )
    {
        return Ok(());
    }
    let allowed = label == "lyric"
        && if send {
            matches!(
                channel,
                "lyric-ready"
                    | "restore-window"
                    | "control-back"
                    | "close-lyric"
                    | "top-lyric"
                    | "lyric-lock-state"
                    | "lyric-lock-zone"
                    | "lyric-drag-start"
                    | "lyric-drag-move"
                    | "lyric-drag-end"
                    | "open-external"
            )
        } else {
            matches!(
                channel,
                "lyric:state"
                    | "lyric:is-open"
                    | "get-cached-lyric"
                    | "cache-lyric"
                    | "get-content-zoom"
                    | "get-system-fonts"
                    | "open-external"
                    | "get-store-value"
            )
        };
    if allowed {
        Ok(())
    } else {
        Err(format!("窗口 {label} 无权调用 {channel}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lyric_cannot_modify_application_state_or_files() {
        for channel in [
            "set-store-value",
            "scan-local-music",
            "select-directory",
            "delete-downloaded-music",
            "queue:sync",
            "restart",
        ] {
            assert!(check("lyric", channel, false).is_err());
            assert!(check("lyric", channel, true).is_err());
        }
        assert!(check("login", "get-store-value", false).is_err());
        assert!(check("lyric", "control-back", true).is_ok());
        assert!(check("main", "delete-downloaded-music", false).is_ok());
    }
}
