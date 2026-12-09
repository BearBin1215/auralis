//! IPC 命令的窗口边界检查；应用命令同时由 Tauri ACL 限制。
pub fn check(label: &str, channel: &str, send: bool) -> Result<(), String> {
    if label == crate::MAIN_LABEL {
        return Ok(());
    }
    let direction = if send { "发送" } else { "调用" };
    Err(format!("窗口 {label} 无权{direction} {channel}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn non_main_windows_cannot_call_ipc() {
        for channel in ["set-store-value", "scan-local-music", "queue:sync"] {
            assert!(check("login", channel, false).is_err());
            assert!(check("login", channel, true).is_err());
        }
        assert!(check("main", "delete-downloaded-music", false).is_ok());
    }
}
