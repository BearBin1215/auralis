//! 拖动期间的后台鼠标松键通知与进程级 Raw Input 登记恢复。

use std::mem::size_of;
use windows::core::{Error, Result as WinResult, HRESULT};
use windows::Win32::Foundation::{
    GetLastError, ERROR_INSUFFICIENT_BUFFER, ERROR_RETRY, HWND, LPARAM,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRegisteredRawInputDevices, RegisterRawInputDevices, HRAWINPUT, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RAWMOUSE, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT,
    RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindow, RI_MOUSE_LEFT_BUTTON_UP, RI_MOUSE_RIGHT_BUTTON_UP,
};

const MOUSE_USAGE_PAGE: u16 = 1;
const MOUSE_USAGE: u16 = 2;
const REGISTRATION_RETRIES: usize = 4;

#[cfg(test)]
pub(super) static REGISTRATION_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 临时接收后台鼠标输入，并在释放时恢复原有鼠标登记。
pub(super) struct RawMouseCapture {
    registered: RAWINPUTDEVICE,
    previous: Option<RAWINPUTDEVICE>,
}

impl RawMouseCapture {
    /// `hwnd` 必须在当前进程中有效，且必须先释放此对象，再销毁窗口。
    pub(super) unsafe fn start(hwnd: HWND) -> WinResult<Self> {
        let previous = mouse_registration()?;
        let registered = RAWINPUTDEVICE {
            usUsagePage: MOUSE_USAGE_PAGE,
            usUsage: MOUSE_USAGE,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        // 同一进程的同类设备只能登记一个接收窗口，不能直接覆盖后永久注销。
        RegisterRawInputDevices(&[registered], size_of::<RAWINPUTDEVICE>() as u32)?;
        Ok(Self {
            registered,
            previous,
        })
    }
}

impl Drop for RawMouseCapture {
    fn drop(&mut self) {
        unsafe {
            let result = (|| -> WinResult<()> {
                // 若其他组件已重新登记，保留它的新设置。
                if mouse_registration()? == Some(self.registered) {
                    restore_mouse_registration(self.previous)?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("[lyric] 恢复鼠标 Raw Input 登记失败: {error}");
            }
        }
    }
}

unsafe fn mouse_registration() -> WinResult<Option<RAWINPUTDEVICE>> {
    for _ in 0..REGISTRATION_RETRIES {
        let mut count = 0;
        let status =
            GetRegisteredRawInputDevices(None, &mut count, size_of::<RAWINPUTDEVICE>() as u32);
        if status == u32::MAX {
            let error = GetLastError();
            if error != ERROR_INSUFFICIENT_BUFFER {
                return Err(Error::from_hresult(HRESULT::from_win32(error.0)));
            }
        }
        if count == 0 {
            return Ok(None);
        }
        let mut devices = vec![RAWINPUTDEVICE::default(); count as usize];
        let copied = GetRegisteredRawInputDevices(
            Some(devices.as_mut_ptr()),
            &mut count,
            size_of::<RAWINPUTDEVICE>() as u32,
        );
        if copied == u32::MAX {
            let error = GetLastError();
            if error == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            return Err(Error::from_hresult(HRESULT::from_win32(error.0)));
        }
        devices.truncate(copied as usize);
        return Ok(devices.into_iter().find(|device| {
            device.usUsagePage == MOUSE_USAGE_PAGE && device.usUsage == MOUSE_USAGE
        }));
    }
    Err(Error::from_hresult(HRESULT::from_win32(ERROR_RETRY.0)))
}

unsafe fn restore_mouse_registration(previous: Option<RAWINPUTDEVICE>) -> WinResult<()> {
    let previous = previous.filter(|device| {
        device.hwndTarget.is_invalid() || IsWindow(Some(device.hwndTarget)).as_bool()
    });
    let device = previous.unwrap_or(RAWINPUTDEVICE {
        usUsagePage: MOUSE_USAGE_PAGE,
        usUsage: MOUSE_USAGE,
        dwFlags: RIDEV_REMOVE,
        hwndTarget: HWND::default(),
    });
    RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32)
}

/// 读取当前 `WM_INPUT` 的鼠标按钮变化；无效句柄、读取失败或其他设备返回 `None`。
/// 调用者仍须按 `WM_INPUT` 的要求调用 `DefWindowProcW` 完成系统清理。
pub(super) unsafe fn button_flags(lparam: LPARAM) -> Option<u16> {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let copied = GetRawInputData(
        HRAWINPUT(lparam.0 as *mut _),
        RID_INPUT,
        Some((&mut raw as *mut RAWINPUT).cast()),
        &mut size,
        size_of::<RAWINPUTHEADER>() as u32,
    );
    let mouse_size = (size_of::<RAWINPUTHEADER>() + size_of::<RAWMOUSE>()) as u32;
    if copied == u32::MAX
        || copied < mouse_size
        || raw.header.dwType != RIM_TYPEMOUSE.0
        || raw.header.dwSize < mouse_size
        || raw.header.dwSize > copied
    {
        return None;
    }
    Some(raw.data.mouse.Anonymous.Anonymous.usButtonFlags)
}

/// Raw Input 使用物理按钮编号，交换左右键时主按钮对应物理右键。
pub(super) fn primary_button_up(flags: u16, swapped: bool) -> bool {
    let release = if swapped {
        RI_MOUSE_RIGHT_BUTTON_UP
    } else {
        RI_MOUSE_LEFT_BUTTON_UP
    };
    flags & release as u16 != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };

    #[test]
    fn primary_release_respects_physical_button_mapping() {
        for (flags, swapped, expected) in [
            (0, false, false),
            (RI_MOUSE_LEFT_BUTTON_UP, false, true),
            (RI_MOUSE_RIGHT_BUTTON_UP, false, false),
            (RI_MOUSE_LEFT_BUTTON_UP, true, false),
            (RI_MOUSE_RIGHT_BUTTON_UP, true, true),
            (
                RI_MOUSE_LEFT_BUTTON_UP | RI_MOUSE_RIGHT_BUTTON_UP,
                true,
                true,
            ),
            (1, false, false),
        ] {
            assert_eq!(primary_button_up(flags as u16, swapped), expected);
        }
    }

    #[test]
    fn capture_restores_previous_registration_without_overwriting_a_new_owner() {
        let _registration_lock = REGISTRATION_TEST_LOCK.lock().unwrap();
        struct Cleanup {
            original: Option<RAWINPUTDEVICE>,
            windows: Vec<HWND>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                unsafe {
                    let _ = restore_mouse_registration(self.original);
                    for hwnd in &self.windows {
                        let _ = DestroyWindow(*hwnd);
                    }
                }
            }
        }

        unsafe {
            let original = mouse_registration().unwrap();
            let mut cleanup = Cleanup {
                original,
                windows: Vec::new(),
            };
            for _ in 0..3 {
                cleanup.windows.push(
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        w!("Auralis Raw Input registration test"),
                        WS_POPUP,
                        0,
                        0,
                        1,
                        1,
                        None,
                        None,
                        None,
                        None,
                    )
                    .unwrap(),
                );
            }
            let prior = RAWINPUTDEVICE {
                usUsagePage: MOUSE_USAGE_PAGE,
                usUsage: MOUSE_USAGE,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: cleanup.windows[0],
            };
            RegisterRawInputDevices(&[prior], size_of::<RAWINPUTDEVICE>() as u32).unwrap();
            let capture = RawMouseCapture::start(cleanup.windows[1]).unwrap();
            assert_eq!(mouse_registration().unwrap(), Some(capture.registered));
            drop(capture);
            assert_eq!(mouse_registration().unwrap(), Some(prior));

            let capture = RawMouseCapture::start(cleanup.windows[1]).unwrap();
            let later = RAWINPUTDEVICE {
                hwndTarget: cleanup.windows[2],
                ..prior
            };
            RegisterRawInputDevices(&[later], size_of::<RAWINPUTDEVICE>() as u32).unwrap();
            drop(capture);
            assert_eq!(mouse_registration().unwrap(), Some(later));
        }
    }
}
