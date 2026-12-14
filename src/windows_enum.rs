#[derive(Debug, Clone)]
pub struct WindowEntry {
    pub exe: String,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct MonitorEntry {
    pub index: u32,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
    pub name: String,
}

impl MonitorEntry {
    pub fn label(&self) -> String {
        let prim = if self.is_primary { " (Primary)" } else { "" };
        format!(
            "{}: {}x{}{prim} — {}",
            self.index, self.width, self.height, self.name
        )
    }
}

impl WindowEntry {
    /// Regex matching this executable name exactly in `gfxcapture`.
    pub fn exe_regex(&self) -> String {
        let mut escaped = String::with_capacity(self.exe.len() + 8);
        for ch in self.exe.chars() {
            if matches!(
                ch,
                '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
            ) {
                escaped.push('\\');
            }
            escaped.push(ch);
        }
        format!("(?i)^{escaped}$")
    }
}

/// Enumerate visible top-level windows on Windows for the `gfxcapture` picker.
#[cfg(windows)]
pub fn list_visible_windows() -> Vec<WindowEntry> {
    use std::path::Path;
    use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, RECT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
    };

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) != 0 {
                return 1;
            }
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &mut rect) == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return 1;
            }
            let mut title_buf = vec![0u16; (len + 1) as usize];
            let read = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
            if read <= 0 {
                return 1;
            }
            let title = String::from_utf16_lossy(&title_buf[..read as usize]);

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return 1;
            }

            let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if proc_handle.is_null() {
                return 1;
            }

            let mut path_buf = vec![0u16; 512];
            let mut size = path_buf.len() as u32;
            let ok = QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut size);
            CloseHandle(proc_handle);
            if ok == 0 || size == 0 {
                return 1;
            }

            let full = String::from_utf16_lossy(&path_buf[..size as usize]);
            let exe = Path::new(&full)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            if exe.is_empty() {
                return 1;
            }

            let list = &mut *(lparam as *mut Vec<WindowEntry>);
            list.push(WindowEntry { exe, title });
            1
        }
    }

    let mut out: Vec<WindowEntry> = Vec::new();
    unsafe {
        let ptr = &mut out as *mut Vec<WindowEntry> as LPARAM;
        EnumWindows(Some(enum_proc), ptr);
    }
    out.sort_by(|a, b| a.exe.to_lowercase().cmp(&b.exe.to_lowercase()));
    out
}

#[cfg(not(windows))]
pub fn list_visible_windows() -> Vec<WindowEntry> {
    Vec::new()
}

/// Enumerate connected display monitors on Windows in `vsrc_amf`/`gfxcapture` index order.
#[cfg(windows)]
pub fn list_monitors() -> Vec<MonitorEntry> {
    use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
    };

    const MONITORINFOF_PRIMARY: u32 = 1;

    unsafe extern "system" fn mon_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        unsafe {
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmon, &mut info as *mut _ as *mut _) != 0 {
                let list = &mut *(lparam as *mut Vec<MonitorEntry>);
                let r = info.monitorInfo.rcMonitor;
                let end = info
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.szDevice.len());
                let name = String::from_utf16_lossy(&info.szDevice[..end]);
                list.push(MonitorEntry {
                    index: list.len() as u32,
                    width: r.right - r.left,
                    height: r.bottom - r.top,
                    is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
                    name,
                });
            }
            1
        }
    }

    let mut out: Vec<MonitorEntry> = Vec::new();
    unsafe {
        let ptr = &mut out as *mut Vec<MonitorEntry> as LPARAM;
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(mon_proc), ptr);
    }
    out
}

#[cfg(not(windows))]
pub fn list_monitors() -> Vec<MonitorEntry> {
    Vec::new()
}

/// Return a sanitized lowercase executable stem for the current foreground window,
/// ignoring `rec` and `explorer`.
#[cfg(windows)]
pub fn foreground_app_slug() -> Option<String> {
    use std::path::Path;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return None;
        }
        let mut path_buf = vec![0u16; 512];
        let mut size = path_buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut size);
        CloseHandle(proc_handle);
        if ok == 0 || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&path_buf[..size as usize]);
        let stem = Path::new(&full)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        sanitize_app_slug(stem)
    }
}

#[cfg(not(windows))]
pub fn foreground_app_slug() -> Option<String> {
    None
}

fn sanitize_app_slug(stem: &str) -> Option<String> {
    let lower = stem.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "rec" || lower == "explorer" {
        return None;
    }
    let clean: String = lower
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim_matches(['_', '-']);
    if trimmed.is_empty() || !trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_regex_metacharacters_in_exe_name() {
        let w = WindowEntry {
            exe: "Notepad++.exe".into(),
            title: "untitled".into(),
        };
        assert_eq!(w.exe_regex(), r"(?i)^Notepad\+\+\.exe$");
    }

    #[test]
    fn sanitize_app_slug_rejects_non_ascii_only_names() {
        assert_eq!(sanitize_app_slug("日本語"), None);
        assert_eq!(sanitize_app_slug("---"), None);
        assert_eq!(
            sanitize_app_slug("  Baldur's Gate 3  "),
            Some("baldur_s_gate_3".into())
        );
    }
}
