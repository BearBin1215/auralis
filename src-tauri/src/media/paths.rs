//! 下载目录、缓存目录与路径小工具。
//!
//! 目录解析规则与上游 `fileManager.ts` / `cache.ts` 保持一致：
//! 优先用配置里的 `set.downloadPath` / `set.diskCacheDir`，没配或为空时退回系统目录，
//! 这样用户换过目录之后行为不变，没换过时也符合直觉。
//!
//! 文件名清洗单独放在这里，下载落盘与「另存歌词」两条链路共用同一套规则。

use std::path::{Path, PathBuf};

use serde_json::Value;
use tauri::{AppHandle, Manager};

/// 上游默认的文件名格式。
pub const DEFAULT_NAME_FORMAT: &str = "{songName} - {artistName}";

/// 文件名主体最多保留的字符数。
///
/// Windows 的单段路径上限是 255 个字符，而整条路径还要算上目录；
/// 歌名 + 歌手 + 专辑拼接后偶尔会超长，直接在源头截断比让 CreateFile 失败好。
const MAX_NAME_CHARS: usize = 120;

/// 下载目录：配置优先，否则系统下载目录。
pub fn download_dir(app: &AppHandle, config: &Value) -> PathBuf {
    match super::config_str(config, "downloadPath") {
        Some(dir) => PathBuf::from(dir),
        None => system_download_dir(app),
    }
}

/// 系统下载目录。真的拿不到时退到临时目录，保证下载功能不会整体不可用。
pub fn system_download_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .download_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("amp-downloads"))
}

/// 磁盘缓存根目录：配置优先，否则应用本地数据目录下的 `cache`。
pub fn cache_root_dir(app: &AppHandle, config: &Value) -> PathBuf {
    match super::config_str(config, "diskCacheDir") {
        Some(dir) => PathBuf::from(dir),
        None => default_cache_root(app),
    }
}

/// 未配置时的缓存根目录，与 `bootstrap.rs` 填的默认值保持一致。
pub fn default_cache_root(app: &AppHandle) -> PathBuf {
    app.path()
        .app_local_data_dir()
        .map(|dir| dir.join("cache"))
        .unwrap_or_else(|_| std::env::temp_dir().join("amp-cache"))
}

/// 建目录，失败时把路径带上，便于日志定位。
pub fn ensure_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("创建目录失败 {}: {err}", dir.display()))
}

/// 清洗文件名里的 Windows 非法字符。
///
/// 规则照抄上游 `sanitizeFilename`：`< > : " / \ | ? *` 换成下划线、连续空白压成一个空格、
/// 去掉首尾空白。另外补了两条上游没管但 Windows 会出问题的：
/// - 结尾的点和空格会被系统静默丢弃，这里主动去掉；
/// - `CON`/`NUL`/`COM1` 这类设备名不能当文件名，前面加下划线绕开。
pub fn sanitize_filename(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            // 控制字符在 Windows 文件名里同样非法。
            ch if (ch as u32) < 0x20 => '_',
            ch => ch,
        })
        .collect();

    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_end_matches(['.', ' ']).trim();

    let mut result = if trimmed.is_empty() {
        "未命名".to_string()
    } else {
        trimmed.to_string()
    };

    let stem = result.split('.').next().unwrap_or("").to_ascii_uppercase();
    if is_reserved_device_name(&stem) {
        result = format!("_{result}");
    }

    if result.chars().count() > MAX_NAME_CHARS {
        result = result.chars().take(MAX_NAME_CHARS).collect();
        result = result.trim_end_matches(['.', ' ']).to_string();
    }

    result
}

/// Windows 保留设备名。
fn is_reserved_device_name(stem: &str) -> bool {
    const FIXED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    if FIXED.contains(&stem) {
        return true;
    }
    let Some(rest) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
    else {
        return false;
    };
    rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit() && rest != "0"
}

/// 按配置里的格式拼下载用的文件名主体（不含扩展名）。
pub fn format_download_name(
    format: &str,
    song_name: &str,
    artist_name: &str,
    album_name: &str,
) -> String {
    let filled = format
        .replace("{songName}", song_name)
        .replace("{artistName}", artist_name)
        .replace("{albumName}", album_name);
    sanitize_filename(&filled)
}

/// 用系统文件管理器打开路径：目录直接进去，文件则在所在目录里选中。
#[cfg(windows)]
pub fn open_path(path: &Path) {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    /// 不弹控制台窗口。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut command = Command::new("explorer.exe");
    if path.is_dir() {
        command.arg(path);
    } else {
        // explorer 的 /select 需要目标文件存在，否则窗口会退到「我的文档」。
        command.arg("/select,").arg(path);
    }
    command.creation_flags(CREATE_NO_WINDOW);

    if let Err(err) = command.spawn() {
        eprintln!("[media] 打开路径失败 {}: {err}", path.display());
    }
}

#[cfg(not(windows))]
pub fn open_path(path: &Path) {
    eprintln!("[media] 当前平台未实现打开目录: {}", path.display());
}

/// 弹原生文件夹选择框，返回值形状与 Electron 的 `dialog.showOpenDialog` 对齐，
/// 渲染层（`fileOperation.ts`、下载设置、本地曲库）都按 `{ canceled, filePaths }` 取结果。
pub fn select_directory() -> Value {
    match rfd::FileDialog::new().set_title("选择目录").pick_folder() {
        Some(path) => serde_json::json!({
            "canceled": false,
            "filePaths": [path.to_string_lossy()],
        }),
        None => serde_json::json!({ "canceled": true, "filePaths": [] }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_replaces_windows_illegal_chars() {
        assert_eq!(sanitize_filename("A/B:C*D?E\"F<G>H|I"), "A_B_C_D_E_F_G_H_I");
    }

    #[test]
    fn sanitize_collapses_spaces_and_strips_trailing_dots() {
        assert_eq!(sanitize_filename("  周杰伦   -   晴天 . "), "周杰伦 - 晴天");
    }

    #[test]
    fn sanitize_prefixes_reserved_device_names() {
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("nul.mp3"), "_nul.mp3");
        // 只是同前缀的正常名字不能被误伤。
        assert_eq!(sanitize_filename("CONCERT"), "CONCERT");
        assert_eq!(sanitize_filename("COM10"), "COM10");
    }

    #[test]
    fn sanitize_falls_back_when_everything_stripped() {
        assert_eq!(sanitize_filename("   "), "未命名");
        assert_eq!(sanitize_filename("..."), "未命名");
    }

    #[test]
    fn sanitize_caps_name_length() {
        let long = "长".repeat(200);
        assert_eq!(sanitize_filename(&long).chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn download_name_follows_format() {
        assert_eq!(
            format_download_name(DEFAULT_NAME_FORMAT, "晴天", "周杰伦", "叶惠美"),
            "晴天 - 周杰伦"
        );
        assert_eq!(
            format_download_name(
                "{albumName}_{artistName}_{songName}",
                "晴天",
                "周杰伦",
                "叶惠美"
            ),
            "叶惠美_周杰伦_晴天"
        );
    }
}
