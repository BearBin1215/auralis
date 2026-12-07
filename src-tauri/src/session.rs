//! 登录凭据仅供原生网易云服务使用；Windows 下用当前用户的 DPAPI 加密保存。
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

pub struct Session {
    cookie: Mutex<Option<String>>,
    file: PathBuf,
}
impl Session {
    pub fn load(app: &AppHandle) -> Result<Self, String> {
        let file = app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("session.dat");
        let cookie = if file.exists() {
            let bytes = unprotect(&std::fs::read(&file).map_err(|e| e.to_string())?)?;
            Some(String::from_utf8(bytes).map_err(|_| "凭据文件编码错误")?)
        } else {
            None
        };
        Ok(Self {
            cookie: Mutex::new(cookie),
            file,
        })
    }
    pub fn cookie(&self) -> Option<String> {
        self.cookie.lock().ok().and_then(|c| c.clone())
    }
    pub fn set(&self, cookie: Option<String>) -> Result<(), String> {
        let cookie = cookie.filter(|c| !c.trim().is_empty());
        let mut slot = self.cookie.lock().map_err(|_| "登录状态锁异常")?;
        if let Some(cookie) = &cookie {
            let bytes = protect(cookie.as_bytes())?;
            let temporary = self.file.with_extension("tmp");
            std::fs::write(&temporary, bytes).map_err(|e| e.to_string())?;
            std::fs::rename(temporary, &self.file).map_err(|e| e.to_string())?;
        } else if self.file.exists() {
            std::fs::remove_file(&self.file).map_err(|e| e.to_string())?;
        }
        *slot = cookie;
        Ok(())
    }
}

pub fn cookie(app: &AppHandle) -> Option<String> {
    app.try_state::<Session>().and_then(|s| s.cookie())
}

#[cfg(windows)]
fn crypt(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| "凭据过长")?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                windows::core::PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
        .map_err(|e| e.to_string())?;
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(result)
    }
}
fn protect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    crypt(bytes, true)
}
fn unprotect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    crypt(bytes, false)
}
#[cfg(not(windows))]
fn crypt(_bytes: &[u8], _encrypt: bool) -> Result<Vec<u8>, String> {
    Err("当前平台尚未提供凭据加密存储".into())
}

#[tauri::command]
pub async fn session_set(app: AppHandle, cookie: Option<String>) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let session = app.state::<Session>();
        session.set(cookie)?;
        let authenticated = session.cookie().is_some();
        crate::ipc_util::emit_all(&app, "session:changed", authenticated);
        Ok(authenticated)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
pub fn session_status(app: AppHandle) -> bool {
    cookie(&app).is_some()
}

#[tauri::command]
pub async fn session_validate(app: AppHandle, cookie: String) -> Result<serde_json::Value, String> {
    let client = ncm_api_rs::create_client(Some(cookie.clone()));
    let response = client
        .user_account(&ncm_api_rs::Query::new())
        .await
        .map_err(|_| "验证登录失败")?;
    if response
        .body
        .get("profile")
        .map_or(true, |profile| profile.is_null())
    {
        return Err("凭据无效".into());
    }
    let save_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || save_app.state::<Session>().set(Some(cookie)))
        .await
        .map_err(|_| "保存登录状态失败")??;
    crate::ipc_util::emit_all(&app, "session:changed", true);
    Ok(response.body)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn credential_encryption_round_trip() {
        let value = b"MUSIC_U=test-credential";
        let encrypted = protect(value).unwrap();
        assert!(!encrypted.windows(value.len()).any(|b| b == value));
        assert_eq!(unprotect(&encrypted).unwrap(), value);
    }
}
