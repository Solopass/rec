#[derive(Debug, Clone)]
pub struct WindowEntry {
    pub exe: String,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct MonitorEntry {
    pub index: u32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
    pub is_hdr_active: bool,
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

/// Query the full executable path for `pid`, growing the buffer on `ERROR_INSUFFICIENT_BUFFER`.
#[cfg(windows)]
fn query_process_image_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    if pid == 0 {
        return None;
    }

    unsafe {
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return None;
        }

        let mut buf_len = 512usize;
        let result = loop {
            let mut path_buf = vec![0u16; buf_len];
            let mut size = path_buf.len() as u32;
            let ok = QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut size);
            if ok != 0 {
                let len = size as usize;
                if len > 0 && len <= path_buf.len() {
                    break Some(String::from_utf16_lossy(&path_buf[..len]));
                }
                break None;
            }
            if GetLastError() == ERROR_INSUFFICIENT_BUFFER && buf_len < 32_768 {
                buf_len = (buf_len * 2).min(32_768);
                continue;
            }
            break None;
        };

        CloseHandle(proc_handle);
        result
    }
}

/// Enumerate visible top-level windows on Windows for the `gfxcapture` picker.
#[cfg(windows)]
pub fn list_visible_windows() -> Vec<WindowEntry> {
    use std::path::Path;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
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
            let Some(full) = query_process_image_path(pid) else {
                return 1;
            };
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
    out.sort_by_key(|a| a.exe.to_lowercase());
    out
}

#[cfg(not(windows))]
pub fn list_visible_windows() -> Vec<WindowEntry> {
    Vec::new()
}

/// Enumerate connected display monitors on Windows in DXGI adapter/output index order
/// (matching `vsrc_amf` / `gfxcapture`), falling back to GDI `EnumDisplayMonitors`.
#[cfg(windows)]
pub fn list_monitors() -> Vec<MonitorEntry> {
    let dxgi = list_monitors_dxgi();
    if !dxgi.is_empty() {
        return dxgi;
    }
    list_monitors_gdi()
}

#[cfg(windows)]
fn list_monitors_dxgi() -> Vec<MonitorEntry> {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1, IDXGIOutput6,
    };
    use windows::core::Interface;

    let mut out = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return out;
    };

    let mut adapter_idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_idx) } {
        adapter_idx += 1;
        if let Ok(desc1) = unsafe { adapter.GetDesc1() }
            && (desc1.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0
        {
            continue;
        }
        let mut output_idx = 0u32;
        while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
            output_idx += 1;
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let r = desc.DesktopCoordinates;
            let end = desc
                .DeviceName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.DeviceName.len());
            let name = String::from_utf16_lossy(&desc.DeviceName[..end]);
            let is_hdr_active = output
                .cast::<IDXGIOutput6>()
                .ok()
                .and_then(|out6| unsafe { out6.GetDesc1() }.ok())
                .is_some_and(|d1| d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
            out.push(MonitorEntry {
                index: out.len() as u32,
                left: r.left,
                top: r.top,
                width: r.right - r.left,
                height: r.bottom - r.top,
                is_primary: r.left == 0 && r.top == 0,
                is_hdr_active,
                name,
            });
        }
    }
    out
}

#[cfg(windows)]
fn list_monitors_gdi() -> Vec<MonitorEntry> {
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
                    left: r.left,
                    top: r.top,
                    width: r.right - r.left,
                    height: r.bottom - r.top,
                    is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
                    is_hdr_active: false,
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

/// Return whether HDR is currently active on `monitor_index`, falling back to
/// the primary monitor or index 0 if `monitor_index` is not present.
pub fn monitor_hdr_active(monitors: &[MonitorEntry], monitor_index: u32) -> bool {
    monitors
        .iter()
        .find(|m| m.index == monitor_index)
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first())
        .is_some_and(|m| m.is_hdr_active)
}

/// Return the PID of the current foreground window on Windows, if any.
#[cfg(windows)]
pub fn foreground_window_pid() -> Option<u32> {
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
        (pid != 0).then_some(pid)
    }
}

#[cfg(not(windows))]
pub fn foreground_window_pid() -> Option<u32> {
    None
}

/// Return a sanitized lowercase executable stem for the current foreground window,
/// ignoring `rec` and `explorer`.
#[cfg(windows)]
pub fn foreground_app_slug() -> Option<String> {
    use std::path::Path;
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
        let full = query_process_image_path(pid)?;
        let stem = Path::new(&full)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        sanitize_app_slug(stem)
    }
}

pub fn foreground_process_pid() -> Option<u32> {
    foreground_window_pid()
}

/// Return the executable filename (e.g. `"cs2.exe"`) for the current foreground window,
/// ignoring `rec` and `explorer`.
#[cfg(windows)]
pub fn foreground_process_exe() -> Option<String> {
    use std::path::Path;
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
        let full = query_process_image_path(pid)?;
        let file = Path::new(&full).file_name()?.to_str()?.trim();
        let lower = file.to_ascii_lowercase();
        if file.is_empty() || lower == "rec.exe" || lower == "explorer.exe" {
            None
        } else {
            Some(file.to_string())
        }
    }
}

#[cfg(not(windows))]
pub fn foreground_process_exe() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn foreground_app_slug() -> Option<String> {
    None
}

fn is_windows_reserved_name(s: &str) -> bool {
    matches!(s, "con" | "prn" | "aux" | "nul")
        || (s.len() == 4
            && (s.starts_with("com") || s.starts_with("lpt"))
            && matches!(s.as_bytes()[3], b'1'..=b'9'))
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
    if trimmed.is_empty()
        || !trimmed.chars().any(|c| c.is_ascii_alphanumeric())
        || is_windows_reserved_name(trimmed)
    {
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

    #[test]
    fn sanitize_app_slug_rejects_windows_reserved_names() {
        assert_eq!(sanitize_app_slug("aux"), None);
        assert_eq!(sanitize_app_slug("CON"), None);
        assert_eq!(sanitize_app_slug("nul"), None);
        assert_eq!(sanitize_app_slug("prn"), None);
        assert_eq!(sanitize_app_slug("com1"), None);
        assert_eq!(sanitize_app_slug("LPT9"), None);
    }

    fn make_mon(index: u32, is_primary: bool, is_hdr_active: bool) -> MonitorEntry {
        MonitorEntry {
            index,
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            is_primary,
            is_hdr_active,
            name: format!("\\\\.\\DISPLAY{}", index + 1),
        }
    }

    #[test]
    fn monitor_hdr_active_matches_requested_index() {
        let monitors = vec![make_mon(0, true, false), make_mon(1, false, true)];
        assert!(!monitor_hdr_active(&monitors, 0));
        assert!(monitor_hdr_active(&monitors, 1));
    }

    #[test]
    fn monitor_hdr_active_falls_back_to_primary_then_first_then_false() {
        assert!(!monitor_hdr_active(&[], 0));

        let non_primary_hdr = vec![make_mon(0, false, false), make_mon(1, true, true)];
        assert!(monitor_hdr_active(&non_primary_hdr, 99));

        let no_primary = vec![make_mon(0, false, true), make_mon(1, false, false)];
        assert!(monitor_hdr_active(&no_primary, 99));
    }
}
