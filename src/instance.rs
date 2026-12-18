#[cfg(windows)]
pub struct SingleInstance {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstance {
    /// Acquire a named mutex. Returns `Ok(None)` if another instance is already running
    /// (and signals its tray window to show itself).
    pub fn acquire(mutex_name: &str, tray_class: &str) -> Result<Option<Self>, String> {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_APP,
        };

        const WM_SHOW_EXISTING: u32 = WM_APP + 2;

        let wide_mutex: Vec<u16> = mutex_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, wide_mutex.as_ptr());
            if handle.is_null() {
                return Err("CreateMutexW failed".into());
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                if !tray_class.is_empty() {
                    let wide_class: Vec<u16> = tray_class
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let hwnd = FindWindowW(wide_class.as_ptr(), std::ptr::null());
                    if !hwnd.is_null() {
                        let mut pid: u32 = 0;
                        GetWindowThreadProcessId(hwnd, &mut pid);
                        if pid != 0 {
                            AllowSetForegroundWindow(pid);
                        }
                        PostMessageW(hwnd, WM_SHOW_EXISTING, 0, 0);
                    }
                }
                return Ok(None);
            }
            Ok(Some(Self { handle }))
        }
    }
}

#[cfg(windows)]
impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(not(windows))]
pub struct SingleInstance;

#[cfg(not(windows))]
impl SingleInstance {
    pub fn acquire(_mutex_name: &str, _tray_class: &str) -> Result<Option<Self>, String> {
        Ok(Some(Self))
    }
}

/// Register or remove `rec` in HKCU\Software\Microsoft\Windows\CurrentVersion\Run.
#[cfg(windows)]
pub fn set_run_at_startup(enabled: bool, config_path: &std::path::Path) -> Result<(), String> {
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    };

    let cmd_str = if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
        let exe_abs = std::fs::canonicalize(&exe).unwrap_or(exe);
        let exe_clean = crate::config::clean_windows_path_string(&exe_abs);

        let cfg_abs = std::fs::canonicalize(config_path).unwrap_or_else(|_| {
            std::env::current_dir()
                .map(|cwd| cwd.join(config_path))
                .unwrap_or_else(|_| config_path.to_path_buf())
        });
        let cfg_clean = crate::config::clean_windows_path_string(&cfg_abs);
        Some(format!(
            "\"{exe_clean}\" --config \"{cfg_clean}\" gui --minimized"
        ))
    } else {
        None
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "rec\0".encode_utf16().collect();

    unsafe {
        let mut hkey = std::ptr::null_mut();
        let status = if enabled {
            let mut disposition = 0u32;
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut hkey,
                &mut disposition,
            )
        } else {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if !enabled && status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if status != 0 {
            return Err(format!(
                "{} failed (win32 {status})",
                if enabled {
                    "RegCreateKeyExW"
                } else {
                    "RegOpenKeyExW"
                }
            ));
        }

        let res = if let Some(cmd) = cmd_str {
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_len = (wide.len() * 2) as u32;
            let st = RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                wide.as_ptr() as *const u8,
                byte_len,
            );
            if st != 0 {
                Err(format!("RegSetValueExW failed (win32 {st})"))
            } else {
                Ok(())
            }
        } else {
            let st = RegDeleteValueW(hkey, value_name.as_ptr());
            // ERROR_FILE_NOT_FOUND (2) is fine when already absent.
            if st != 0 && st != 2 {
                Err(format!("RegDeleteValueW failed (win32 {st})"))
            } else {
                Ok(())
            }
        };

        RegCloseKey(hkey);
        res
    }
}

#[cfg(not(windows))]
pub fn set_run_at_startup(_enabled: bool, _config_path: &std::path::Path) -> Result<(), String> {
    Err("Run at startup is only supported on Windows".into())
}
