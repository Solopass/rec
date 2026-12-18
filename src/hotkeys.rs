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
    ToggleReplay,
}

pub struct HotkeyListener {
    pub rx: Receiver<HotkeyEvent>,
    pub warnings: Vec<String>,
    #[cfg(windows)]
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

/// Format a canonical hotkey spec string (e.g. `"Ctrl+Shift+R"`).
pub fn format_hotkey(ctrl: bool, shift: bool, alt: bool, win: bool, key_name: &str) -> String {
    let mut parts = Vec::with_capacity(5);
    if ctrl {
        parts.push("Ctrl");
    }
    if shift {
        parts.push("Shift");
    }
    if alt {
        parts.push("Alt");
    }
    if win {
        parts.push("Win");
    }
    parts.push(key_name);
    parts.join("+")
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
            return Err(format!("empty token in hotkey '{spec}'"));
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
    if let Some(num) = upper.strip_prefix('F')
        && let Ok(n) = num.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return Ok(0x70 + (n - 1)); // VK_F1 = 0x70
    }
    if let Some(num) = upper.strip_prefix("NUMPAD")
        && let Ok(n) = num.parse::<u32>()
        && n <= 9
    {
        return Ok(0x60 + n); // VK_NUMPAD0 = 0x60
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

/// Parse a single hold-key / mouse-button spec for Push-to-Talk or Push-to-Mute.
/// Supports all `parse_vk` keys plus `Mouse3`/`Mouse4`/`Mouse5`, `CapsLock`, and left/right modifiers.
pub fn parse_hold_key(spec: &str) -> Result<u32, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("empty key".into());
    }
    if trimmed.contains('+') {
        return Err(format!(
            "hold key '{spec}' must be a single key or mouse button (no '+')"
        ));
    }
    match trimmed.to_ascii_uppercase().as_str() {
        "MOUSE3" | "MIDDLEMOUSE" | "MBUTTON" => Ok(0x04),
        "MOUSE4" | "XBUTTON1" => Ok(0x05),
        "MOUSE5" | "XBUTTON2" => Ok(0x06),
        "CAPSLOCK" | "CAPS" | "CAPITAL" => Ok(0x14),
        "SHIFT" => Ok(0x10),
        "LEFTSHIFT" | "LSHIFT" => Ok(0xA0),
        "RIGHTSHIFT" | "RSHIFT" => Ok(0xA1),
        "CTRL" | "CONTROL" => Ok(0x11),
        "LEFTCTRL" | "LCTRL" => Ok(0xA2),
        "RIGHTCTRL" | "RCTRL" => Ok(0xA3),
        "ALT" => Ok(0x12),
        "LEFTALT" | "LALT" => Ok(0xA4),
        "RIGHTALT" | "RALT" => Ok(0xA5),
        _ => parse_vk(trimmed),
    }
}

/// Non-blocking check of whether virtual key `vk` is currently held down.
#[cfg(windows)]
pub fn is_vk_pressed(vk: u32) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    if vk == 0 {
        return false;
    }
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
pub fn is_vk_pressed(_vk: u32) -> bool {
    false
}

/// Pure state-machine tracker for Push-to-Talk and Push-to-Mute with release delay.
#[derive(Debug, Default)]
pub struct PttTracker {
    was_pressed: bool,
    release_deadline: Option<std::time::Instant>,
    last_mode: Option<crate::config::MicKeyMode>,
}

impl PttTracker {
    pub fn reset(&mut self) {
        self.was_pressed = false;
        self.release_deadline = None;
        self.last_mode = None;
    }

    /// Evaluate one polling step and return `Some(muted)` when PTT/PTM owns mic mute state,
    /// or `None` when in `Toggle` mode.
    pub fn evaluate(
        &mut self,
        mode: crate::config::MicKeyMode,
        pressed: bool,
        release_delay: std::time::Duration,
        now: std::time::Instant,
    ) -> Option<bool> {
        use crate::config::MicKeyMode;
        if mode == MicKeyMode::Toggle {
            self.reset();
            return None;
        }
        if self.last_mode != Some(mode) {
            self.reset();
            self.last_mode = Some(mode);
        }
        let active_muted = match mode {
            MicKeyMode::PushToTalk => false,
            MicKeyMode::PushToMute => true,
            MicKeyMode::Toggle => unreachable!(),
        };
        let idle_muted = !active_muted;

        let hold_active = if pressed {
            self.was_pressed = true;
            self.release_deadline = None;
            true
        } else if self.was_pressed {
            self.was_pressed = false;
            if release_delay.is_zero() {
                self.release_deadline = None;
                false
            } else {
                let capped = release_delay.min(std::time::Duration::from_secs(60));
                self.release_deadline = now.checked_add(capped);
                self.release_deadline.is_some()
            }
        } else if let Some(deadline) = self.release_deadline {
            if now >= deadline {
                self.release_deadline = None;
                false
            } else {
                true
            }
        } else {
            false
        };

        Some(if hold_active {
            active_muted
        } else {
            idle_muted
        })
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
        Self::start_with_wakeup(
            start_stop, save_clip, screenshot, bookmark, mute_mic, "", None,
        )
    }

    pub fn start_with_wakeup(
        start_stop: &str,
        save_clip: &str,
        screenshot: &str,
        bookmark: &str,
        mute_mic: &str,
        toggle_replay: &str,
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
            (6i32, "toggle_replay", toggle_replay),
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
                        6 => Some(HotkeyEvent::ToggleReplay),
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
            "",
            None,
        )
    }

    pub fn start_with_wakeup(
        _start_stop: &str,
        _save_clip: &str,
        _screenshot: &str,
        _bookmark: &str,
        _mute_mic: &str,
        _toggle_replay: &str,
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
        assert!(parse_hotkey("Ctrl++R").is_err());
        assert!(parse_hotkey("+F9").is_err());
        assert!(parse_hotkey("Ctrl+").is_err());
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

    #[test]
    fn parses_hold_keys_and_evaluates_ptt_and_ptm_with_release_delay() {
        use crate::config::MicKeyMode;
        use std::time::{Duration, Instant};

        assert_eq!(parse_hold_key("Mouse4").unwrap(), 0x05);
        assert_eq!(parse_hold_key("Mouse5").unwrap(), 0x06);
        assert_eq!(parse_hold_key("CapsLock").unwrap(), 0x14);
        assert_eq!(parse_hold_key("LeftAlt").unwrap(), 0xA4);
        assert_eq!(parse_hold_key("V").unwrap(), b'V' as u32);
        assert!(parse_hold_key("").is_err());
        assert!(parse_hold_key("Ctrl+V").is_err());

        let mut tracker = PttTracker::default();
        let t0 = Instant::now();
        let delay = Duration::from_millis(250);

        // Toggle mode yields None.
        assert_eq!(tracker.evaluate(MicKeyMode::Toggle, true, delay, t0), None);

        // Push-to-Talk: idle -> muted, pressed -> unmuted, released -> unmuted until delay expires.
        assert_eq!(
            tracker.evaluate(MicKeyMode::PushToTalk, false, delay, t0),
            Some(true)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToTalk,
                true,
                delay,
                t0 + Duration::from_millis(50)
            ),
            Some(false)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToTalk,
                false,
                delay,
                t0 + Duration::from_millis(100)
            ),
            Some(false)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToTalk,
                false,
                delay,
                t0 + Duration::from_millis(349)
            ),
            Some(false)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToTalk,
                false,
                delay,
                t0 + Duration::from_millis(350)
            ),
            Some(true)
        );

        // Push-to-Mute: idle -> unmuted, pressed -> muted, released -> muted until delay expires.
        tracker.reset();
        assert_eq!(
            tracker.evaluate(MicKeyMode::PushToMute, false, delay, t0),
            Some(false)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToMute,
                true,
                delay,
                t0 + Duration::from_millis(10)
            ),
            Some(true)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToMute,
                false,
                delay,
                t0 + Duration::from_millis(20)
            ),
            Some(true)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToMute,
                false,
                delay,
                t0 + Duration::from_millis(270)
            ),
            Some(false)
        );
    }

    #[test]
    fn ptt_tracker_resets_when_switching_between_ptt_and_ptm() {
        use crate::config::MicKeyMode;
        use std::time::{Duration, Instant};

        let mut tracker = PttTracker::default();
        let t0 = Instant::now();
        let delay = Duration::from_millis(250);

        // Hold & release in PushToTalk -> sets release_deadline to t0 + 260ms.
        assert_eq!(
            tracker.evaluate(MicKeyMode::PushToTalk, true, delay, t0),
            Some(false)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToTalk,
                false,
                delay,
                t0 + Duration::from_millis(10)
            ),
            Some(false)
        );

        // Switching directly to PushToMute before deadline must reset state (idle unmuted),
        // then hold & release in PTM -> switching back to PTT must also reset (idle muted).
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToMute,
                false,
                delay,
                t0 + Duration::from_millis(20)
            ),
            Some(false)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToMute,
                true,
                delay,
                t0 + Duration::from_millis(30)
            ),
            Some(true)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToMute,
                false,
                delay,
                t0 + Duration::from_millis(40)
            ),
            Some(true)
        );
        assert_eq!(
            tracker.evaluate(
                MicKeyMode::PushToTalk,
                false,
                delay,
                t0 + Duration::from_millis(50)
            ),
            Some(true)
        );
    }
}
