//! 目录授权由原生选择框登记，独立于页面可修改的设置。
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::paths;

pub struct DirectoryGrants {
    roots: Mutex<Vec<PathBuf>>,
    file: PathBuf,
}

impl DirectoryGrants {
    /// 仅供音频设备测试创建内存授权，不访问用户持久化目录。
    #[cfg(test)]
    pub(crate) fn for_test(root: PathBuf) -> Self {
        Self {
            file: root.join("unused-test-grants.json"),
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
        Ok(Self {
            roots: Mutex::new(roots),
            file,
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
}

pub fn ensure(app: &AppHandle, path: &Path) -> Result<PathBuf, String> {
    let grants = app
        .try_state::<DirectoryGrants>()
        .ok_or("目录授权尚未初始化")?;
    paths::ensure_within_roots(path, &grants.roots())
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
    #[test]
    fn config_edits_cannot_expand_directory_grants() {
        let root = std::env::temp_dir().join(format!("auralis-grants-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let grants = DirectoryGrants {
            roots: Mutex::new(vec![root.clone()]),
            file: root.join("grants.json"),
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
        };
        grants.grant(&root).unwrap();
        let persisted: Vec<PathBuf> =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(paths::ensure_within_roots(&root.join("song.flac"), &persisted).is_ok());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
