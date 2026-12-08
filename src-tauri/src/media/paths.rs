//! 下载目录、缓存目录与路径小工具。
//!
//! 目录解析规则与上游 `fileManager.ts` / `cache.ts` 保持一致：
//! 优先用配置里的 `set.downloadPath` / `set.diskCacheDir`，没配或为空时退回系统目录，
//! 这样用户换过目录之后行为不变，没换过时也符合直觉。
//!
//! 文件名清洗单独放在这里，下载落盘与「另存歌词」两条链路共用同一套规则。

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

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
    let selected = match super::config_str(config, "downloadPath") {
        Some(dir) => PathBuf::from(dir),
        None => system_download_dir(app),
    };
    if app
        .try_state::<super::permissions::DirectoryGrants>()
        .is_some()
        && super::permissions::ensure(app, &selected).is_err()
    {
        system_download_dir(app)
    } else {
        selected
    }
}

/// 系统下载目录。真的拿不到时退到临时目录，保证下载功能不会整体不可用。
pub fn system_download_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .download_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("auralis-downloads"))
}

/// 磁盘缓存根目录：配置优先，否则应用本地数据目录下的 `cache`。
pub fn cache_root_dir(app: &AppHandle, config: &Value) -> PathBuf {
    let selected = match super::config_str(config, "diskCacheDir") {
        Some(dir) => PathBuf::from(dir),
        None => default_cache_root(app),
    };
    if app
        .try_state::<super::permissions::DirectoryGrants>()
        .is_some()
        && super::permissions::ensure(app, &selected).is_err()
    {
        default_cache_root(app)
    } else {
        selected
    }
}

/// 未配置时的缓存根目录，与 `bootstrap.rs` 填的默认值保持一致。
pub fn default_cache_root(app: &AppHandle) -> PathBuf {
    app.path()
        .app_local_data_dir()
        .map(|dir| dir.join("cache"))
        .unwrap_or_else(|_| std::env::temp_dir().join("auralis-cache"))
}

/// 建目录，失败时把路径带上，便于日志定位。
pub fn ensure_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("创建目录失败 {}: {err}", dir.display()))
}

// ------------------------------------------------------------------ 路径安全校验

/// 允许作为下载文件扩展名的白名单（小写、不带点）。
///
/// 渲染层传来的 `type` 只当提示：只有这里列出的扩展名才会拼进文件名，
/// 其余一律回退 [`DEFAULT_AUDIO_EXTENSION`]，不让任意字符串进路径。
pub const AUDIO_EXTENSIONS: [(&str, &str); 8] = [
    ("mp3", ".mp3"),
    ("flac", ".flac"),
    ("wav", ".wav"),
    ("m4a", ".m4a"),
    ("ogg", ".ogg"),
    ("aac", ".aac"),
    ("ape", ".ape"),
    ("wma", ".wma"),
];

/// 白名单没命中时的兜底扩展名。选「回退」而不是「拒绝下载」的理由见
/// `download.rs` 的 `detect_extension`：真实容器已经由文件头 / Content-Type 判断过。
pub const DEFAULT_AUDIO_EXTENSION: &str = ".mp3";

/// 把候选字符串当扩展名查白名单，命中返回带点的静态字符串。
///
/// 大小写与前置点都不敏感（`MP3`、`.flac` 都认）；路径片段（`../evil`）不会命中。
pub fn audio_extension(candidate: &str) -> Option<&'static str> {
    let normalized = candidate
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    for (name, extension) in AUDIO_EXTENSIONS {
        if name == normalized.as_str() {
            return Some(extension);
        }
    }
    None
}

/// 判断字符串路径是不是 UNC / 设备路径。
///
/// Windows 的 `\\server\share`、`\\?\C:\...`、`\\.\...` 以及 `//server/share`
/// 都算。这类路径不归本地盘符管，前缀比较不可靠，统一拒绝。
pub fn is_unc_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2
        && (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
}

/// 词法归一：消掉 `.` 与 `..`，不碰磁盘。
///
/// `..` 越过根目录（`C:\..`、`/..`）直接报错：后面所有前缀比较都建立在
/// 「路径已经不含 `..`」这个前提上，这里放过去就没法保证比较结果。
fn lexically_normalized(path: &Path) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // `pop()` 对 `C:\` / `/` 返回 false，正好用来拦住越过根的 `..`。
                if !out.pop() {
                    return Err(format!("路径里的 .. 越过了根目录: {}", path.display()));
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Ok(out)
}

/// 解析成「真实绝对路径」：存在的部分交给 `canonicalize`（顺带解开软链），
/// 末尾还不存在的部分按原样接回去。
///
/// 这么做有两个原因：
/// - `check-file-exists` 要能查「文件不存在」，不能只走 `canonicalize`（不存在就失败）；
/// - 软链在 `canonicalize` 时就被解开，`下载目录\link -> C:\Windows` 会被判到目录之外。
fn resolve_existing_ancestor(path: &Path) -> Result<PathBuf, String> {
    let mut missing: Vec<OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match std::fs::canonicalize(&current) {
            Ok(canonical) => {
                let mut resolved = canonical;
                for part in missing.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(_) => {
                let Some(name) = current.file_name().map(|name| name.to_os_string()) else {
                    return Err(format!("路径无法解析: {}", path.display()));
                };
                missing.push(name);
                if !current.pop() {
                    return Err(format!("路径无法解析: {}", path.display()));
                }
            }
        }
    }
}

/// 校验路径形状并返回规范化路径：拒绝空串、UNC、相对路径与盘符相对路径。
///
/// 这是所有文件类 IPC 的第一道闸；只在「形状合法」时才继续做根目录比较。
pub fn canonical_for_check(path: &Path) -> Result<PathBuf, String> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("路径为空".to_string());
    }
    if is_unc_path(&raw) {
        return Err(format!("拒绝 UNC 路径: {raw}"));
    }
    // Windows 下 `is_absolute()` 为假同时覆盖 `a\b` 与 `C:foo`（盘符相对路径）。
    if !path.is_absolute() {
        return Err(format!("拒绝相对路径: {raw}"));
    }
    let normalized = lexically_normalized(path)?;
    resolve_existing_ancestor(&normalized)
}

/// 比较用的字符串形式：统一分隔符；Windows 路径大小写不敏感，统一转小写。
fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

/// 候选路径是否等于根目录，或落在根目录之下。
///
/// 按路径分段比较（补一个分隔符再比前缀），避免 `C:\music2` 被 `C:\music` 误判为内部。
pub fn path_is_within(root: &Path, candidate: &Path) -> bool {
    let root_text = comparable(root);
    let candidate_text = comparable(candidate);
    if candidate_text == root_text {
        return true;
    }
    let mut prefix = root_text;
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    candidate_text.starts_with(&prefix)
}

/// 根目录自身也走同一套形状检查；配置里写了非法值（UNC / 相对路径）就当这个根不存在。
fn resolve_root(root: &Path) -> Option<PathBuf> {
    canonical_for_check(root).ok()
}

/// 仅用于首次升级迁移：收集旧配置中的下载、缓存和曲库目录。
/// 后续权限校验读取独立的 DirectoryGrants，不再信任页面可修改的配置。
pub fn configured_roots(app: &AppHandle, config: &Value) -> Vec<PathBuf> {
    let mut roots = vec![download_dir(app, config), cache_root_dir(app, config)];
    if let Ok(dir) = app.path().app_data_dir() {
        roots.push(dir);
    }
    if let Ok(dir) = app.path().app_local_data_dir() {
        roots.push(dir);
    }
    // 本地曲库：用户在选择目录扫描时登记过的路径（`set.localMusicDirs`）。
    // 没有它，`check-file-exists` 会对曲库目录外的文件一律返回 false，
    // 渲染层会把整个本地曲库当失效清空。
    if let Some(dirs) = config
        .pointer("/set/localMusicDirs")
        .and_then(Value::as_array)
    {
        for dir in dirs {
            if let Some(dir) = dir.as_str().filter(|dir| !dir.trim().is_empty()) {
                roots.push(PathBuf::from(dir));
            }
        }
    }

    // 同一目录可能出现两次（比如下载目录就配在应用数据目录下），去重只省性能。
    let mut seen: Vec<String> = Vec::new();
    roots.retain(|root| {
        let key = comparable(root);
        if key.is_empty() || seen.contains(&key) {
            return false;
        }
        seen.push(key);
        true
    });
    roots
}

/// 核心校验：路径规范化之后必须落在任一允许的根目录内，返回规范化后的路径。
///
/// 顺序是刻意的：先拒形状不对的（空串 / UNC / 相对 / 盘符相对），再词法消 `..`，
/// 再 `canonicalize` 已存在的部分（防软链跳出），最后按路径分段比较前缀。
/// 任何一步失败都返回 `Err`，调用方据此拒绝操作，不能 panic。
pub fn ensure_within_roots(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let resolved = canonical_for_check(path)?;
    for root in roots {
        let Some(root) = resolve_root(root) else {
            continue;
        };
        if path_is_within(&root, &resolved) {
            return Ok(resolved);
        }
    }
    Err(format!("路径不在允许的目录内: {}", path.display()))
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
pub fn select_directory(app: &AppHandle) -> Value {
    match rfd::FileDialog::new().set_title("选择目录").pick_folder() {
        Some(path) => match app
            .state::<super::permissions::DirectoryGrants>()
            .grant(&path)
        {
            Ok(()) => {
                serde_json::json!({ "canceled": false, "filePaths": [path.to_string_lossy()] })
            }
            Err(error) => serde_json::json!({ "canceled": true, "filePaths": [], "error": error }),
        },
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

    // ---------- 路径安全校验 ----------

    /// 测试用临时根目录；名字不同，避免并行测试互相踩。
    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("auralis-paths-test-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn unc_paths_are_recognized() {
        assert!(is_unc_path(r"\\server\share\a.mp3"));
        assert!(is_unc_path(r"\\?\C:\music\a.mp3"));
        assert!(is_unc_path(r"\\.\pipe\auralis"));
        assert!(is_unc_path("//server/share/a.mp3"));
        assert!(!is_unc_path(r"C:\music\a.mp3"));
        assert!(!is_unc_path("/tmp/a.mp3"));
        assert!(!is_unc_path(r"C:\music\\a.mp3"));
        assert!(!is_unc_path(""));
    }

    #[test]
    fn ensure_within_roots_accepts_nested_and_missing_files() {
        let root = temp_root("inside");
        let dir = root.join("sub");
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("a.mp3");
        std::fs::write(&existing, b"x").unwrap();

        // 已存在的文件：校验通过且返回的路径真的指向它。
        let resolved = ensure_within_roots(&existing, std::slice::from_ref(&root)).unwrap();
        assert!(resolved.exists());
        // 还不存在的文件同样允许（check-file-exists 要能查「不存在」）。
        assert!(ensure_within_roots(&dir.join("not-yet.mp3"), std::slice::from_ref(&root)).is_ok());
        // 根目录本身也允许。
        assert!(ensure_within_roots(&root, std::slice::from_ref(&root)).is_ok());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_within_roots_rejects_parent_traversal() {
        let root = temp_root("traversal");
        let outside = temp_root("traversal-outside");
        std::fs::write(outside.join("secret.txt"), b"x").unwrap();

        // `..` 穿越到根目录之外。
        let escaped = root
            .join("..")
            .join(outside.file_name().unwrap())
            .join("secret.txt");
        assert!(ensure_within_roots(&escaped, std::slice::from_ref(&root)).is_err());
        // 绝对路径指向根目录之外。
        let direct = outside.join("secret.txt");
        assert!(ensure_within_roots(&direct, std::slice::from_ref(&root)).is_err());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn ensure_within_roots_rejects_unc_and_relative_paths() {
        let root = temp_root("shape");
        let roots = std::slice::from_ref(&root);

        assert!(ensure_within_roots(Path::new(r"\\server\share\a.mp3"), roots).is_err());
        assert!(ensure_within_roots(Path::new("relative/a.mp3"), roots).is_err());
        // 盘符相对路径（Windows 上不是绝对路径）同样拒绝。
        assert!(ensure_within_roots(Path::new("C:music/a.mp3"), roots).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sibling_prefix_is_not_within_root() {
        let root = temp_root("prefix");
        let sibling = temp_root("prefix2");

        assert!(path_is_within(&root, &root));
        assert!(path_is_within(&root, &root.join("x.mp3")));
        // `...-prefix2` 不能被 `...-prefix` 误判成内部。
        assert!(!path_is_within(&root, &sibling));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&sibling);
    }

    #[test]
    fn windows_comparison_is_case_insensitive() {
        if !cfg!(windows) {
            return;
        }
        assert!(path_is_within(
            Path::new(r"C:\Music"),
            Path::new(r"c:\music\a.mp3")
        ));
        assert!(!path_is_within(
            Path::new(r"C:\Music"),
            Path::new(r"C:\Music2\a.mp3")
        ));
    }

    #[test]
    fn audio_extension_only_accepts_whitelist() {
        for (name, expected) in AUDIO_EXTENSIONS.iter() {
            assert_eq!(audio_extension(name), Some(*expected));
        }
        assert_eq!(audio_extension(".MP3"), Some(".mp3"));
        assert_eq!(audio_extension("  flac  "), Some(".flac"));

        // 非音频、路径片段、空串一律不认，由调用方回退。
        assert_eq!(audio_extension("exe"), None);
        assert_eq!(audio_extension("mp3.exe"), None);
        assert_eq!(audio_extension("../../evil"), None);
        assert_eq!(audio_extension(""), None);
    }
}
