//! 原生选择框登记目录授权，系统打开入口登记精确文件授权，均独立于页面设置。
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::paths;

pub struct DirectoryGrants {
    roots: Mutex<Vec<PathBuf>>,
    file: PathBuf,
    opened_files: Mutex<Vec<PathBuf>>,
    opened_files_path: PathBuf,
}

impl DirectoryGrants {
    /// 仅供音频设备测试创建内存授权，不访问用户持久化目录。
    #[cfg(test)]
    pub(crate) fn for_test(root: PathBuf) -> Self {
        Self {
            file: root.join("unused-test-grants.json"),
            opened_files_path: root.join("unused-test-opened-files.json"),
            opened_files: Mutex::new(Vec::new()),
            roots: Mutex::new(vec![root]),
        }
    }

    pub fn load(app: &AppHandle, config: &Value) -> Result<Self, String> {
        let file = app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("directory-grants.json");
        let roots = if file.exists() {
            serde_json::from_str::<Vec<PathBuf>>(
                &std::fs::read_to_string(&file).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("目录授权文件损坏: {e}"))?
        } else {
            // 首次升级保留已经配置的目录；后续启动不再从普通配置扩大授权。
            let mut roots = paths::configured_roots(app, config);
            roots.push(paths::system_download_dir(app));
            roots.push(paths::default_cache_root(app));
            crate::bootstrap::write_atomic(&file, &json!(roots))?;
            roots
        };
        let opened_files_path = file.with_file_name("opened-files.json");
        let opened_files = if opened_files_path.exists() {
            serde_json::from_str::<Vec<PathBuf>>(
                &std::fs::read_to_string(&opened_files_path).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("文件授权记录损坏: {e}"))?
        } else {
            Vec::new()
        };
        Ok(Self {
            roots: Mutex::new(roots),
            file,
            opened_files: Mutex::new(opened_files),
            opened_files_path,
        })
    }

    pub fn grant(&self, directory: &Path) -> Result<(), String> {
        let directory = paths::canonical_for_check(directory)?;
        // canonicalize 在 Windows 上返回扩展盘符前缀；持久化普通盘符路径，
        // 避免下一次校验把程序自己保存的路径当作设备路径拒绝。
        let directory = directory.to_string_lossy();
        let directory = PathBuf::from(directory.strip_prefix(r"\\?\").unwrap_or(&directory));
        if !directory.is_dir() {
            return Err("授权目标必须是目录".into());
        }
        let mut roots = self.roots.lock().map_err(|_| "目录授权锁异常")?;
        if !roots.contains(&directory) {
            let mut next = roots.clone();
            next.push(directory);
            crate::bootstrap::write_atomic(&self.file, &json!(next))?;
            *roots = next;
        }
        Ok(())
    }

    pub fn roots(&self) -> Vec<PathBuf> {
        self.roots
            .lock()
            .map(|roots| roots.clone())
            .unwrap_or_default()
    }

    /// 旧曲库缓存不代表目录授权；仅在原生选择框确认后恢复访问。
    fn request_audio_directory(
        &self,
        path: &Path,
        select_directory: impl FnOnce(&Path) -> Option<PathBuf>,
    ) -> Result<bool, String> {
        let resolved = paths::canonical_for_check(path)?;
        let resolved = resolved.to_string_lossy();
        let path = Path::new(resolved.strip_prefix(r"\\?\").unwrap_or(&resolved));
        if !path.is_file() || !super::local::is_supported_audio(path) {
            return Err("只能播放存在的本地音频文件".into());
        }
        let parent = path.parent().ok_or("无法确定音乐所在文件夹")?;
        let Some(directory) = select_directory(parent) else {
            return Ok(false);
        };
        paths::ensure_within_roots(path, std::slice::from_ref(&directory))
            .map_err(|_| "所选文件夹不包含当前歌曲，请选择歌曲所在文件夹".to_string())?;
        self.grant(&directory)?;
        Ok(true)
    }

    /// 仅供原生启动参数入口授权单个音频文件，不授权其父目录。
    pub fn grant_opened_file(&self, path: &Path) -> Result<PathBuf, String> {
        let resolved = paths::canonical_for_check(path)?;
        if !resolved.is_file() || !super::local::is_supported_audio(&resolved) {
            return Err("只能打开支持的音频文件".into());
        }
        let text = resolved.to_string_lossy();
        let resolved = PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text));
        let mut files = self.opened_files.lock().map_err(|_| "文件授权锁异常")?;
        if !files.iter().any(|file| same_file(file, &resolved)) {
            let mut next = files.clone();
            next.push(resolved.clone());
            crate::bootstrap::write_atomic(&self.opened_files_path, &json!(next))?;
            *files = next;
        }
        Ok(resolved)
    }

    fn ensure(&self, path: &Path) -> Result<PathBuf, String> {
        let resolved = paths::canonical_for_check(path)?;
        if self
            .opened_files
            .lock()
            .map_err(|_| "文件授权锁异常")?
            .iter()
            .any(|file| same_file(file, &resolved))
        {
            return Ok(resolved);
        }
        paths::ensure_within_roots(path, &self.roots())
    }
}

fn same_file(left: &Path, right: &Path) -> bool {
    let left = left.to_string_lossy();
    let right = right.to_string_lossy();
    let left = Path::new(left.strip_prefix(r"\\?\").unwrap_or(&left));
    let right = Path::new(right.strip_prefix(r"\\?\").unwrap_or(&right));
    paths::path_is_within(left, right) && paths::path_is_within(right, left)
}

pub fn ensure(app: &AppHandle, path: &Path) -> Result<PathBuf, String> {
    let grants = app
        .try_state::<DirectoryGrants>()
        .ok_or("目录授权尚未初始化")?;
    grants.ensure(path)
}

/// 仅由前台点播调用；探测、预加载和后台切歌仍直接校验已有授权。
pub fn request_playback_access(app: &AppHandle, url: &str) -> Result<bool, String> {
    use crate::audio::source::{classify_source, pick_local_file, SourceSpec};

    let SourceSpec::Local { path, raw } = classify_source(url)? else {
        return Err("只能为本地音频恢复访问权限".into());
    };
    let path = pick_local_file(&path, &raw)?;
    if super::file_operation_target(app, &path.to_string_lossy()).is_ok() {
        return Ok(true);
    }
    app.state::<DirectoryGrants>()
        .request_audio_directory(&path, |parent| {
            rfd::FileDialog::new()
                .set_title("选择歌曲所在文件夹，恢复本地音乐播放权限")
                .set_directory(parent)
                .pick_folder()
        })
}

pub fn validate_settings(app: &AppHandle, patch: &Value) -> Result<(), String> {
    if patch.get("localMusicDirs").is_some() {
        return Err("曲库授权只能由原生目录选择更新".into());
    }
    for key in ["downloadPath", "diskCacheDir"] {
        if let Some(value) = patch.get(key) {
            let path = value.as_str().ok_or("目录必须是字符串")?;
            if !path.is_empty() {
                ensure(app, Path::new(path))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playback_fixture(name: &str) -> (PathBuf, PathBuf, DirectoryGrants) {
        let root =
            std::env::temp_dir().join(format!("auralis-access-{name}-{}", std::process::id()));
        let library = root.join("library");
        std::fs::create_dir_all(library.join("downloads")).unwrap();
        let song = library.join("歌曲 %20.WAV");
        std::fs::write(&song, b"audio").unwrap();
        let grants = DirectoryGrants {
            roots: Mutex::new(vec![library.join("downloads")]),
            file: root.join("grants.json"),
            opened_files: Mutex::new(Vec::new()),
            opened_files_path: root.join("opened-files.json"),
        };
        (root, song, grants)
    }

    #[test]
    fn cached_library_requires_selection_and_persists_the_selected_directory() {
        let (root, song, grants) = playback_fixture("restore");
        assert!(grants.ensure(&song).is_err());
        assert!(grants
            .request_audio_directory(&song, |parent| {
                assert_eq!(parent, song.parent().unwrap());
                Some(parent.to_path_buf())
            })
            .unwrap());

        *grants.roots.lock().unwrap() =
            serde_json::from_slice(&std::fs::read(&grants.file).unwrap()).unwrap();
        let next = song.with_file_name("next.flac");
        std::fs::write(&next, b"audio").unwrap();
        assert!(grants.ensure(&next).is_ok());
        assert!(grants.ensure(&root.join("outside.wav")).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelling_library_selection_does_not_grant_access() {
        let (root, song, grants) = playback_fixture("cancel");
        assert!(!grants.request_audio_directory(&song, |_| None).unwrap());
        assert!(grants.ensure(&song).is_err());
        assert!(!grants.file.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unrelated_selection_is_rejected_without_persisting_a_grant() {
        let (root, song, grants) = playback_fixture("unrelated");
        let unrelated = root.join("other");
        std::fs::create_dir(&unrelated).unwrap();
        assert!(grants
            .request_audio_directory(&song, |_| Some(unrelated.clone()))
            .is_err());
        assert!(grants.ensure(&unrelated).is_err());
        assert!(!grants.file.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_or_invalid_audio_never_opens_a_selection_dialog() {
        let (root, song, grants) = playback_fixture("invalid");
        let text_file = song.with_extension("txt");
        std::fs::write(&text_file, b"text").unwrap();
        for path in [&text_file, &song.with_file_name("missing.wav"), &root] {
            assert!(grants
                .request_audio_directory(path, |_| panic!("无效文件不应请求授权"))
                .is_err());
        }
        assert!(!grants.file.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn config_edits_cannot_expand_directory_grants() {
        let root = std::env::temp_dir().join(format!("auralis-grants-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let grants = DirectoryGrants {
            roots: Mutex::new(vec![root.clone()]),
            file: root.join("grants.json"),
            opened_files: Mutex::new(Vec::new()),
            opened_files_path: root.join("opened-files.json"),
        };
        let mut config = json!({"set": {"downloadPath": root}});
        config["set"]["downloadPath"] = json!(std::env::temp_dir());
        assert!(paths::ensure_within_roots(&std::env::temp_dir(), &grants.roots()).is_err());
        assert!(paths::ensure_within_roots(&root.join("song.flac"), &grants.roots()).is_ok());
        std::fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn selected_directory_remains_usable_after_persistence() {
        let root = std::env::temp_dir().join(format!("auralis-selected-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("grants.json");
        let grants = DirectoryGrants {
            roots: Mutex::new(vec![]),
            file: file.clone(),
            opened_files: Mutex::new(Vec::new()),
            opened_files_path: root.join("opened-files.json"),
        };
        grants.grant(&root).unwrap();
        let persisted: Vec<PathBuf> =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(paths::ensure_within_roots(&root.join("song.flac"), &persisted).is_ok());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn opened_file_grant_is_persistent_and_does_not_allow_siblings_or_parent() {
        let root =
            std::env::temp_dir().join(format!("auralis-opened-grants-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("歌曲 100%.WAV");
        let neighbor = root.join("neighbor.wav");
        std::fs::write(&file, b"audio").unwrap();
        std::fs::write(&neighbor, b"audio").unwrap();
        let grants = DirectoryGrants {
            roots: Mutex::new(Vec::new()),
            file: root.join("grants.json"),
            opened_files: Mutex::new(Vec::new()),
            opened_files_path: root.join("opened-files.json"),
        };
        let opened = grants.grant_opened_file(&file).unwrap();
        assert!(grants.ensure(&file).is_ok());
        assert!(grants.ensure(&opened).is_ok());
        assert!(grants.ensure(&neighbor).is_err());
        assert!(grants.ensure(&root).is_err());
        assert!(grants.grant_opened_file(&root).is_err());
        let saved: Vec<PathBuf> =
            serde_json::from_slice(&std::fs::read(&grants.opened_files_path).unwrap()).unwrap();
        *grants.opened_files.lock().unwrap() = saved;
        assert!(grants.ensure(&file).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }
}
