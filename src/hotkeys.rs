use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};

pub type Wakeup = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    StartStop,
    SaveClip,
    Screenshot,
    Bookmark,
}

pub struct HotkeyListener {
    pub rx: Receiver<HotkeyEvent>,
    #[cfg(windows)]
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

/// Parse a hotkey string like "Ctrl+Shift+R" into (Win32 modifiers, virtual key code).
pub fn parse_hotkey(spec: &str) -> Result<(u32, u32), String> {
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;
    const MOD_NOREPEAT: u32 = 0x4000;

    let mut mods = MOD_NOREPEAT;
    let mut key_part: Option<&str> = None;

    for raw in spec.split('+') {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "alt" => mods |= MOD_ALT,
            "win" | "super" => mods |= MOD_WIN,
            _ => {
                if key_part.is_some() {
                    return Err(format!("unexpected token '{part}' in hotkey '{spec}'"));
                }
                key_part = Some(part);
            }
        }
    }

    let key = key_part.ok_or_else(|| format!("missing key in hotkey '{spec}'"))?;
    let vk = parse_vk(key)?;
    Ok((mods, vk))
}

fn parse_vk(key: &str) -> Result<u32, String> {
    let upper = key.to_ascii_uppercase();
    if upper.len() == 1 {
        let ch = upper.chars().next().unwrap();
        if ch.is_ascii_alphanumeric() {
            return Ok(ch as u32);
        }
    }
    if let Some(num) = upper.strip_prefix('F') {
        if let Ok(n) = num.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Ok(0x70 + (n - 1)); // VK_F1 = 0x70
            }
        }
    }
    match upper.as_str() {
        "SPACE" => Ok(0x20),
        "ENTER" | "RETURN" => Ok(0x0D),
        "ESC" | "ESCAPE" => Ok(0x1B),
        "TAB" => Ok(0x09),
        "INSERT" => Ok(0x2D),
        "DELETE" | "DEL" => Ok(0x2E),
        "HOME" => Ok(0x24),
        "END" => Ok(0x23),
        "PAGEUP" => Ok(0x21),
        "PAGEDOWN" => Ok(0x22),
        _ => Err(format!("unsupported hotkey '{key}'")),
    }
}

#[cfg(windows)]
impl HotkeyListener {
    pub fn start(
        start_stop: &str,
        save_clip: &str,
        screenshot: &str,
        bookmark: &str,
    ) -> Result<Self, String> {
        Self::start_with_wakeup(start_stop, save_clip, screenshot, bookmark, None)
    }

    pub fn start_with_wakeup(
        start_stop: &str,
        save_clip: &str,
        screenshot: &str,
        bookmark: &str,
        wakeup: Option<Wakeup>,
    ) -> Result<Self, String> {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, WM_HOTKEY,
        };

        let (m1, k1) = parse_hotkey(start_stop)?;
        let (m2, k2) = parse_hotkey(save_clip)?;
        let hk3 = if screenshot.trim().is_empty() {
            None
        } else {
            Some(parse_hotkey(screenshot)?)
        };
        let hk4 = if bookmark.trim().is_empty() {
            None
        } else {
            Some(parse_hotkey(bookmark)?)
        };
        let (tx, rx) = mpsc::channel();
        let (tid_tx, tid_rx) = channel::<Result<u32, String>>();

        let handle = thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            let ok1 = RegisterHotKey(std::ptr::null_mut(), 1, m1, k1) != 0;
            let ok2 = RegisterHotKey(std::ptr::null_mut(), 2, m2, k2) != 0;
            let ok3 = match hk3 {
                Some((m3, k3)) => RegisterHotKey(std::ptr::null_mut(), 3, m3, k3) != 0,
                None => true,
            };
            let ok4 = match hk4 {
                Some((m4, k4)) => RegisterHotKey(std::ptr::null_mut(), 4, m4, k4) != 0,
                None => true,
            };
            if !ok1 || !ok2 || !ok3 || !ok4 {
                if ok1 {
                    UnregisterHotKey(std::ptr::null_mut(), 1);
                }
                if ok2 {
                    UnregisterHotKey(std::ptr::null_mut(), 2);
                }
                if ok3 && hk3.is_some() {
                    UnregisterHotKey(std::ptr::null_mut(), 3);
                }
                if ok4 && hk4.is_some() {
                    UnregisterHotKey(std::ptr::null_mut(), 4);
                }
                let _ = tid_tx.send(Err(
                    "failed to register global hotkey (already in use?)".into()
                ));
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            // Force message queue creation before exposing `tid` to Drop::PostThreadMessageW.
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let _ = tid_tx.send(Ok(tid));

            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_HOTKEY {
                    let ev = match msg.wParam {
                        1 => Some(HotkeyEvent::StartStop),
                        2 => Some(HotkeyEvent::SaveClip),
                        3 => Some(HotkeyEvent::Screenshot),
                        4 => Some(HotkeyEvent::Bookmark),
                        _ => None,
                    };
                    if let Some(ev) = ev {
                        if tx.send(ev).is_err() {
                            break;
                        }
                        if let Some(w) = &wakeup {
                            w();
                        }
                    }
                }
            }

            UnregisterHotKey(std::ptr::null_mut(), 1);
            UnregisterHotKey(std::ptr::null_mut(), 2);
            if hk3.is_some() {
                UnregisterHotKey(std::ptr::null_mut(), 3);
            }
            if hk4.is_some() {
                UnregisterHotKey(std::ptr::null_mut(), 4);
            }
        });

        let thread_id = tid_rx
            .recv()
            .map_err(|_| "hotkey thread exited unexpectedly".to_string())??;

        Ok(Self {
            rx,
            thread_id,
            handle: Some(handle),
        })
    }
}

#[cfg(windows)]
impl Drop for HotkeyListener {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        unsafe {
            PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(not(windows))]
impl HotkeyListener {
    pub fn start(
        _start_stop: &str,
        _save_clip: &str,
        _screenshot: &str,
        _bookmark: &str,
    ) -> Result<Self, String> {
        Self::start_with_wakeup(_start_stop, _save_clip, _screenshot, _bookmark, None)
    }

    pub fn start_with_wakeup(
        _start_stop: &str,
        _save_clip: &str,
        _screenshot: &str,
        _bookmark: &str,
        _wakeup: Option<Wakeup>,
    ) -> Result<Self, String> {
        let (_tx, rx) = mpsc::channel();
        Ok(Self { rx, handle: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ctrl_shift_r() {
        let (mods, vk) = parse_hotkey("Ctrl+Shift+R").unwrap();
        assert_eq!(mods, 0x4000 | 0x0002 | 0x0004);
        assert_eq!(vk, b'R' as u32);
    }

    #[test]
    fn parses_function_keys() {
        let (mods, vk) = parse_hotkey("Alt+F10").unwrap();
        assert_eq!(mods, 0x4000 | 0x0001);
        assert_eq!(vk, 0x79);
    }

    #[test]
    fn rejects_typo_or_multi_key_hotkey() {
        assert!(parse_hotkey("Ctrl+Shfit+R").is_err());
    }
}
