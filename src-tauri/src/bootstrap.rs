//! 启动期配置：读写 `%APPDATA%\com.auralis.app\config.json`，形状与上游 electron-store 一致
//! （`{ set: {...}, shortcuts: {...} }`），方便直接复用上游渲染层代码。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

pub const CONFIG_FILE: &str = "config.json";

/// 配置写盘的进程级串行锁，见 [`write_atomic`]。
static WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// 读取（不存在则创建）配置文件，并把默认值浅合并进来。
pub fn load(app: &AppHandle) -> Result<(Value, PathBuf), String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法获取应用数据目录: {e}"))?;
    fs::create_dir_all(&dir).map_err(|e| format!("创建应用数据目录失败: {e}"))?;

    let path = dir.join(CONFIG_FILE);
    // 默认值只有一份：渲染层与后端共用 src/shared/set.json。
    let set_defaults: Value = serde_json::from_str(include_str!("../../src/shared/set.json"))
        .map_err(|e| format!("内置默认配置解析失败: {e}"))?;
    let defaults = json!({ "set": set_defaults, "shortcuts": {} });

    let mut config = if path.exists() {
        match fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
        {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[config] 读取失败，改用默认配置: {e}");
                defaults.clone()
            }
        }
    } else {
        defaults.clone()
    };

    merge_defaults(&mut config, &defaults);
    fill_system_defaults(app, &mut config);

    if !path.exists() {
        write_atomic(&path, &config)?;
    }

    Ok((config, path))
}

/// 只补齐缺失的键，不覆盖用户已有的值。
fn merge_defaults(config: &mut Value, defaults: &Value) {
    if let (Value::Object(dst), Value::Object(def)) = (config, defaults) {
        for (k, v) in def {
            dst.entry(k.clone()).or_insert_with(|| v.clone());
            if let Some(cur) = dst.get_mut(k) {
                merge_defaults(cur, v);
            }
        }
    }
}

/// 与上游一致：下载目录默认系统下载目录，缓存目录默认应用数据目录下 cache。
fn fill_system_defaults(app: &AppHandle, config: &mut Value) {
    let downloads = app
        .path()
        .download_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let cache = app
        .path()
        .app_local_data_dir()
        .map(|p| p.join("cache").to_string_lossy().to_string())
        .unwrap_or_default();

    if let Some(set) = config.get_mut("set").and_then(Value::as_object_mut) {
        if set
            .get("downloadPath")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            set.insert("downloadPath".into(), json!(downloads));
        }
        if set
            .get("diskCacheDir")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            set.insert("diskCacheDir".into(), json!(cache));
        }
    }
}

/// 先写临时文件再替换，规避 Windows 上被占用导致的半截文件。
///
/// AURALIS-PATCH: 加一把进程级写锁 + 唯一临时文件名。配置的写者来自主线程、`auralis-ipc-send`
/// 线程、tokio worker 与窗口事件线程，之前共用固定的 `config.json.tmp`：两个写者同时
/// 写到一半时，一个 rename 可能把另一个的半截 JSON 提交成正式配置，下次启动解析失败
/// 就回退默认值（用户设置全丢）。
pub fn write_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let guard = WRITE_LOCK.get_or_init(|| Mutex::new(()));
    let _held = guard.lock().map_err(|_| "配置写锁异常".to_string())?;

    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), nanos));
    fs::write(&tmp, text).map_err(|e| format!("写入临时配置失败: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("替换配置文件失败: {e}")
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    /// 并发写同一路径：每个线程写不同内容，最终文件必须是某一次完整写入的合法 JSON。
    #[test]
    fn write_atomic_survives_concurrent_writers() {
        let dir =
            std::env::temp_dir().join(format!("auralis-bootstrap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("建临时目录失败");
        let path = dir.join("config.json");

        let handles: Vec<_> = (0..8u32)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for round in 0..10u32 {
                        let value = json!({ "set": { "writer": n, "round": round, "blob": "x".repeat(2000) } });
                        write_atomic(&path, &value).expect("写配置失败");
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("写线程 panic");
        }

        let text = fs::read_to_string(&path).expect("读配置失败");
        let parsed: Value = serde_json::from_str(&text).expect("并发写产生了非法 JSON");
        assert!(parsed
            .pointer("/set/writer")
            .and_then(Value::as_u64)
            .is_some());
        // 临时文件不应残留
        let left: Vec<_> = fs::read_dir(&dir)
            .expect("读目录失败")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "残留临时文件: {left:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
