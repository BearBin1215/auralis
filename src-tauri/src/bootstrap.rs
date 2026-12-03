//! 启动期配置：读写 `%APPDATA%\com.amp.tauri\config.json`，形状与上游 electron-store 一致
//! （`{ set: {...}, shortcuts: {...} }`），方便直接复用上游渲染层代码。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

pub const CONFIG_FILE: &str = "config.json";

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
pub fn write_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("写入临时配置失败: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("替换配置文件失败: {e}")
    })
}
