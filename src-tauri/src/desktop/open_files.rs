//! 资源管理器打开文件与默认播放器启动共用原生入口，不依赖页面处理参数。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::media::{local, paths, permissions::DirectoryGrants};

/// 忽略启动播放器的协议参数，只接受本地音频文件；相对路径按发送进程的工作目录解析。
fn audio_paths(args: impl IntoIterator<Item = OsString>, cwd: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for arg in args {
        let path = PathBuf::from(arg);
        let text = path.to_string_lossy();
        if text.starts_with('-') || paths::is_unc_path(&text) || text.contains("://") {
            continue;
        }
        let path = if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        };
        if local::is_supported_audio(&path) && path.is_file() && !files.contains(&path) {
            files.push(path);
        }
    }
    files
}

/// 首次启动在建窗前处理文件，防止页面用上次保存的歌曲覆盖外部打开请求。
pub fn startup(app: &AppHandle) {
    let cwd = std::env::current_dir().unwrap_or_default();
    open(app, audio_paths(std::env::args_os().skip(1), &cwd));
}

/// 已有实例的回调立即返回，文件解析与播放在工作线程完成。
pub fn another_instance(app: &AppHandle, args: Vec<String>, cwd: String) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let files = audio_paths(
            args.into_iter().skip(1).map(OsString::from),
            Path::new(&cwd),
        );
        open(&app, files);
        super::window::show_main_window(&app);
    });
}

fn open(app: &AppHandle, files: Vec<PathBuf>) {
    if files.is_empty() {
        return;
    }
    let generation = super::playback::invalidate();
    let grants = app.state::<DirectoryGrants>();
    let mut songs = Vec::new();
    for file in files {
        match grants.grant_opened_file(&file) {
            Ok(path) => songs.push(song(&path)),
            Err(error) => eprintln!("[open-files] 无法打开 {}: {error}", file.display()),
        }
    }
    if let Err(error) = super::queue::open_songs(app, songs, generation) {
        eprintln!("[open-files] 播放失败: {error}");
        let _ = rfd::MessageDialog::new()
            .set_title("Auralis")
            .set_description(format!("无法播放打开的音乐文件：{error}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
}

fn song(path: &Path) -> Value {
    let metadata = local::parse_one(path);
    let cover = metadata["cover"]
        .as_str()
        .unwrap_or("/images/default_cover.png");
    json!({
        "id": format!("local:{}", path.to_string_lossy().to_lowercase()),
        "name": metadata["title"],
        "ar": [{"id": 0, "name": metadata["artist"]}],
        "al": {"id": 0, "name": metadata["album"], "picUrl": cover},
        "song": {"artists": [{"name": metadata["artist"]}], "album": {"name": metadata["album"]}},
        "picUrl": cover,
        "dt": metadata["duration"],
        "duration": metadata["duration"],
        "source": "netease",
        "playMusicUrl": format!("local:///{}", urlencoding::encode(&path.to_string_lossy())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_relative_unicode_files_and_ignores_protocols_and_duplicates() {
        let root = std::env::temp_dir().join(format!("auralis-open-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("现场 %20 录音.WAV");
        std::fs::write(&file, b"audio").unwrap();
        let args = [
            "现场 %20 录音.WAV",
            "mswindowsmusic:",
            "--hidden",
            "missing.mp3",
            "现场 %20 录音.WAV",
        ];
        assert_eq!(
            audio_paths(args.map(OsString::from), &root),
            vec![file.clone()]
        );
        let track = song(&file);
        assert_eq!(track["name"], "现场 %20 录音");
        let crate::audio::source::SourceSpec::Local { path, .. } =
            crate::audio::source::classify_source(track["playMusicUrl"].as_str().unwrap()).unwrap()
        else {
            panic!("本地文件不能变成网络地址");
        };
        assert_eq!(path, file);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rejects_unc_directories_and_non_audio_files() {
        let root = std::env::temp_dir();
        assert!(audio_paths(
            [r"\\server\share\track.mp3", "https://host/track.mp3", "."].map(OsString::from),
            &root
        )
        .is_empty());
    }
}
