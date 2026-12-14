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
    MuteMic,
}

pub struct HotkeyListener {
    pub rx: Receiver<HotkeyEvent>,
    pub warnings: Vec<String>,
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
    if let Some(num) = upper.strip_prefix("NUMPAD") {
        if let Ok(n) = num.parse::<u32>() {
            if n <= 9 {
                return Ok(0x60 + n); // VK_NUMPAD0 = 0x60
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
        "PRINTSCREEN" | "PRTSC" | "SNAPSHOT" => Ok(0x2C),
        "PAUSE" => Ok(0x13),
        "UP" => Ok(0x26),
        "DOWN" => Ok(0x28),
        "LEFT" => Ok(0x25),
        "RIGHT" => Ok(0x27),
        "BACKTICK" | "GRAVE" | "`" => Ok(0xC0),
        "MINUS" | "-" => Ok(0xBD),
        "EQUALS" | "=" => Ok(0xBB),
        "[" => Ok(0xDB),
        "]" => Ok(0xDD),
        ";" => Ok(0xBA),
        "'" => Ok(0xDE),
        "," => Ok(0xBC),
        "." => Ok(0xBE),
        "/" => Ok(0xBF),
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
        mute_mic: &str,
    ) -> Result<Self, String> {
        Self::start_with_wakeup(start_stop, save_clip, screenshot, bookmark, mute_mic, None)
    }

    pub fn start_with_wakeup(
        start_stop: &str,
        save_clip: &str,
        screenshot: &str,
        bookmark: &str,
        mute_mic: &str,
        wakeup: Option<Wakeup>,
    ) -> Result<Self, String> {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, WM_HOTKEY,
        };

        let specs = [
            (1i32, "start_stop", start_stop),
            (2i32, "save_clip", save_clip),
            (3i32, "screenshot", screenshot),
            (4i32, "bookmark", bookmark),
            (5i32, "mute_mic", mute_mic),
        ];

        let mut warnings = Vec::new();
        let mut parsed: Vec<(i32, String, u32, u32)> = Vec::new();
        for (id, label, spec) in specs {
            if spec.trim().is_empty() {
                continue;
            }
            match parse_hotkey(spec) {
                Ok((m, k)) => parsed.push((id, format!("{label} ({spec})"), m, k)),
                Err(e) => warnings.push(format!("invalid {label} hotkey: {e}")),
            }
        }

        let (tx, rx) = mpsc::channel();
        let (tid_tx, tid_rx) = channel::<Result<(u32, Vec<String>), String>>();

        let handle = thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            let mut active_ids = Vec::new();
            let mut reg_warnings = Vec::new();
            for (id, desc, m, k) in parsed {
                if RegisterHotKey(std::ptr::null_mut(), id, m, k) != 0 {
                    active_ids.push(id);
                } else {
                    reg_warnings.push(format!("hotkey {desc} already in use"));
                }
            }

            let mut msg: MSG = std::mem::zeroed();
            // Force message queue creation before exposing `tid` to Drop::PostThreadMessageW.
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let _ = tid_tx.send(Ok((tid, reg_warnings)));

            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_HOTKEY {
                    let ev = match msg.wParam {
                        1 => Some(HotkeyEvent::StartStop),
                        2 => Some(HotkeyEvent::SaveClip),
                        3 => Some(HotkeyEvent::Screenshot),
                        4 => Some(HotkeyEvent::Bookmark),
                        5 => Some(HotkeyEvent::MuteMic),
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

            for id in active_ids {
                UnregisterHotKey(std::ptr::null_mut(), id);
            }
        });

        let (thread_id, reg_warnings) = tid_rx
            .recv()
            .map_err(|_| "hotkey thread exited unexpectedly".to_string())??;
        warnings.extend(reg_warnings);

        Ok(Self {
            rx,
            warnings,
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
        _mute_mic: &str,
    ) -> Result<Self, String> {
        Self::start_with_wakeup(
            _start_stop,
            _save_clip,
            _screenshot,
            _bookmark,
            _mute_mic,
            None,
        )
    }

    pub fn start_with_wakeup(
        _start_stop: &str,
        _save_clip: &str,
        _screenshot: &str,
        _bookmark: &str,
        _mute_mic: &str,
        _wakeup: Option<Wakeup>,
    ) -> Result<Self, String> {
        let (_tx, rx) = mpsc::channel();
        Ok(Self {
            rx,
            warnings: Vec::new(),
            handle: None,
        })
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

    #[test]
    fn parses_printscreen_and_numpad() {
        let (m1, vk1) = parse_hotkey("Ctrl+PrintScreen").unwrap();
        assert_eq!(m1, 0x4000 | 0x0002);
        assert_eq!(vk1, 0x2C);

        let (m2, vk2) = parse_hotkey("Alt+Numpad1").unwrap();
        assert_eq!(m2, 0x4000 | 0x0001);
        assert_eq!(vk2, 0x61);
    }
}
