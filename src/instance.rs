#[cfg(windows)]
pub struct SingleInstance {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstance {
    /// Acquire a named mutex. Returns `Ok(None)` if another instance is already running
    /// (and signals its tray window to show itself).
    pub fn acquire(mutex_name: &str, tray_class: &str) -> Result<Option<Self>, String> {
        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError,
        };
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowW, PostMessageW, WM_APP,
        };

        const WM_SHOW_EXISTING: u32 = WM_APP + 2;

        let wide_mutex: Vec<u16> = mutex_name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, wide_mutex.as_ptr());
            if handle.is_null() {
                return Err("CreateMutexW failed".into());
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                let wide_class: Vec<u16> = tray_class
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let hwnd = FindWindowW(wide_class.as_ptr(), std::ptr::null());
                if !hwnd.is_null() {
                    PostMessageW(hwnd, WM_SHOW_EXISTING, 0, 0);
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
