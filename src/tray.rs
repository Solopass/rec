use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

const EMBEDDED_ICO: &[u8] = include_bytes!("../assets/rec.ico");
const ICO_DIB_OFFSET: usize = 22;
const ICO_PIXELS_OFFSET: usize = 40;
const ICO_DIM: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrayIconState {
    pub recording: bool,
    pub replay: bool,
    pub streaming: bool,
    pub mic_muted: bool,
    pub mic_configured: bool,
    pub ptt_owns_mute: bool,
}

impl TrayIconState {
    pub fn to_bits(self) -> u8 {
        (self.recording as u8)
            | ((self.replay as u8) << 1)
            | ((self.streaming as u8) << 2)
            | ((self.mic_muted as u8) << 3)
            | ((self.mic_configured as u8) << 4)
            | ((self.ptt_owns_mute as u8) << 5)
    }

    pub fn from_bits(bits: u8) -> Self {
        Self {
            recording: (bits & 1) != 0,
            replay: (bits & 2) != 0,
            streaming: (bits & 4) != 0,
            mic_muted: (bits & 8) != 0,
            mic_configured: (bits & 16) != 0,
            ptt_owns_mute: (bits & 32) != 0,
        }
    }

    pub fn tooltip_text(self) -> &'static str {
        match (self.recording, self.replay, self.streaming, self.mic_muted) {
            (true, _, _, false) => "rec — Recording",
            (true, _, _, true) => "rec — Recording (Mic Muted)",
            (false, _, true, false) => "rec — Streaming",
            (false, _, true, true) => "rec — Streaming (Mic Muted)",
            (false, true, _, false) => "rec — Replay Buffer",
            (false, true, _, true) => "rec — Replay Buffer (Mic Muted)",
            (false, false, false, true) => "rec — Idle (Mic Muted)",
            (false, false, false, false) => "rec — AMD RX 9070 XT Recorder",
        }
    }
}

fn blend_dib_pixel(dib: &mut [u8], x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if !(0..ICO_DIM as i32).contains(&x) || !(0..ICO_DIM as i32).contains(&y) || a == 0 {
        return;
    }
    let dib_row = ICO_DIM - 1 - (y as usize);
    let idx = ICO_PIXELS_OFFSET + (dib_row * ICO_DIM + (x as usize)) * 4;
    if idx + 3 >= dib.len() {
        return;
    }
    let sa = a as f32 / 255.0;
    let da = dib[idx + 3] as f32 / 255.0;
    let oa = sa + da * (1.0 - sa);
    if oa <= 0.0 {
        return;
    }
    dib[idx] = ((b as f32 * sa + dib[idx] as f32 * da * (1.0 - sa)) / oa)
        .round()
        .clamp(0.0, 255.0) as u8;
    dib[idx + 1] = ((g as f32 * sa + dib[idx + 1] as f32 * da * (1.0 - sa)) / oa)
        .round()
        .clamp(0.0, 255.0) as u8;
    dib[idx + 2] = ((r as f32 * sa + dib[idx + 2] as f32 * da * (1.0 - sa)) / oa)
        .round()
        .clamp(0.0, 255.0) as u8;
    let out_alpha = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
    dib[idx + 3] = out_alpha;
    if out_alpha > 0 {
        let mask_offset = ICO_PIXELS_OFFSET + ICO_DIM * ICO_DIM * 4;
        let mask_idx = mask_offset + dib_row * (ICO_DIM / 8) + (x as usize / 8);
        if mask_idx < dib.len() {
            dib[mask_idx] &= !(0x80u8 >> (x as usize % 8));
        }
    }
}

fn draw_badge_disc(dib: &mut [u8], cx: f32, cy: f32, radius: f32, fill: [u8; 3], border: [u8; 3]) {
    let outer = radius + 1.3;
    let x0 = (cx - outer).floor() as i32;
    let x1 = (cx + outer).ceil() as i32;
    let y0 = (cy - outer).floor() as i32;
    let y1 = (cy + outer).ceil() as i32;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            if d <= outer + 0.5 {
                let aa = (outer + 0.5 - d).clamp(0.0, 1.0);
                let [r, g, b] = if d <= radius { fill } else { border };
                blend_dib_pixel(dib, x, y, r, g, b, (aa * 255.0) as u8);
            }
        }
    }
}

fn draw_badge_slash(dib: &mut [u8], cx: f32, cy: f32, half_len: f32, color: [u8; 3]) {
    let steps = 16;
    for i in -steps..=steps {
        let t = i as f32 / steps as f32;
        let px = cx + t * half_len;
        let py = cy - t * half_len;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let gx = (px + dx as f32 * 0.5).floor() as i32;
                let gy = (py + dy as f32 * 0.5).floor() as i32;
                let dist = ((gx as f32 + 0.5 - px).powi(2) + (gy as f32 + 0.5 - py).powi(2)).sqrt();
                if dist <= 0.95 {
                    let alpha = ((1.0 - dist / 0.95) * 255.0).round() as u8;
                    blend_dib_pixel(dib, gx, gy, color[0], color[1], color[2], alpha);
                }
            }
        }
    }
}

/// Apply recording/streaming/replay and mic-muted badge overlays to an uncompressed 32x32 DIB.
pub(crate) fn apply_tray_overlays(dib: &mut [u8], state: TrayIconState) {
    if state.recording {
        draw_badge_disc(dib, 24.5, 24.5, 4.6, [255, 59, 48], [18, 18, 22]);
    } else if state.streaming {
        draw_badge_disc(dib, 24.5, 24.5, 4.4, [168, 85, 247], [18, 18, 22]);
    } else if state.replay {
        draw_badge_disc(dib, 24.5, 24.5, 4.4, [56, 189, 248], [18, 18, 22]);
    }
    if state.mic_muted {
        draw_badge_disc(dib, 24.5, 7.5, 4.8, [245, 158, 11], [18, 18, 22]);
        draw_badge_slash(dib, 24.5, 7.5, 2.9, [18, 18, 22]);
    }
}

/// Build the 32x32 BMP-DIB icon payload for the embedded `.ico` with live status overlays.
pub(crate) fn build_tray_icon_dib(state: TrayIconState) -> Vec<u8> {
    let mut dib = EMBEDDED_ICO[ICO_DIB_OFFSET..].to_vec();
    apply_tray_overlays(&mut dib, state);
    dib
}

pub type Wakeup = Arc<dyn Fn() + Send + Sync>;

#[cfg(windows)]
pub fn find_window_by_title(title: &str) -> Option<isize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

    if title.is_empty() {
        return None;
    }

    let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let my_pid = std::process::id();
    let mut cur = std::ptr::null_mut();
    unsafe {
        loop {
            cur = FindWindowExW(
                std::ptr::null_mut(),
                cur,
                std::ptr::null(),
                wide_title.as_ptr(),
            );
            if cur.is_null() {
                return None;
            }
            let mut win_pid: u32 = 0;
            GetWindowThreadProcessId(cur, &mut win_pid);
            if win_pid == my_pid {
                return Some(cur as isize);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn find_window_by_title(_title: &str) -> Option<isize> {
    None
}

#[cfg(windows)]
pub fn restore_native_window(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindowAsync,
    };
    if hwnd != 0 {
        unsafe {
            let cmd = if IsIconic(hwnd as _) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            ShowWindowAsync(hwnd as _, cmd);
            SetForegroundWindow(hwnd as _);
        }
    }
}

#[cfg(not(windows))]
pub fn restore_native_window(_hwnd: isize) {}

#[cfg(windows)]
pub fn is_window_minimized(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;
    hwnd != 0 && unsafe { IsIconic(hwnd as _) != 0 }
}

#[cfg(not(windows))]
pub fn is_window_minimized(_hwnd: isize) -> bool {
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueKind {
    Start,
    Stop,
    Clip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    ToggleRecord,
    ToggleReplay,
    SaveClip,
    ToggleMicMute,
    Exit,
}

/// Play a subtle, non-blocking audio cue on Windows.
pub fn play_cue(enabled: bool, kind: CueKind) {
    if !enabled {
        return;
    }
    #[cfg(windows)]
    {
        thread::spawn(move || unsafe {
            use windows_sys::Win32::System::Diagnostics::Debug::Beep;
            match kind {
                CueKind::Start => {
                    Beep(880, 55);
                }
                CueKind::Stop => {
                    Beep(587, 65);
                }
                CueKind::Clip => {
                    Beep(1046, 45);
                    Beep(1318, 60);
                }
            }
        });
    }
}

pub struct TrayHandle {
    pub rx: Receiver<TrayEvent>,
    #[cfg(windows)]
    hwnd: isize,
    #[cfg(windows)]
    alive: Arc<AtomicBool>,
    #[cfg(windows)]
    last_state_bits: AtomicU8,
    #[cfg(windows)]
    toasts: Arc<Mutex<VecDeque<(String, String)>>>,
    handle: Option<JoinHandle<()>>,
}

#[cfg(windows)]
const WM_UPDATE_TRAY_STATE: u32 = 0x8000 + 3; // WM_APP + 3
#[cfg(windows)]
const WM_SHOW_TOAST: u32 = 0x8000 + 4; // WM_APP + 4

#[cfg(windows)]
unsafe fn create_tray_icon(
    state: TrayIconState,
) -> (windows_sys::Win32::UI::WindowsAndMessaging::HICON, bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, IDI_APPLICATION, LR_DEFAULTCOLOR, LoadIconW,
    };
    let dib = build_tray_icon_dib(state);
    let h = unsafe {
        CreateIconFromResourceEx(
            dib.as_ptr(),
            dib.len() as u32,
            1,
            0x0003_0000,
            ICO_DIM as i32,
            ICO_DIM as i32,
            LR_DEFAULTCOLOR,
        )
    };
    if !h.is_null() {
        (h, true)
    } else {
        (
            unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) },
            false,
        )
    }
}

#[cfg(windows)]
struct TrayState {
    tx: mpsc::Sender<TrayEvent>,
    wakeup: Option<Wakeup>,
    main_hwnd: Arc<AtomicIsize>,
    wm_taskbar_created: u32,
    owns_icon: bool,
    icon_state: TrayIconState,
    nid: windows_sys::Win32::UI::Shell::NOTIFYICONDATAW,
    toasts: Arc<Mutex<VecDeque<(String, String)>>>,
}

#[cfg(windows)]
fn send_tray_event(state: &TrayState, ev: TrayEvent) {
    let _ = state.tx.send(ev);
    if let Some(w) = &state.wakeup {
        w();
    }
}

#[cfg(windows)]
impl TrayHandle {
    pub fn start_with_wakeup(
        wakeup: Option<Wakeup>,
        main_hwnd: Arc<AtomicIsize>,
    ) -> Result<Self, String> {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
        use windows_sys::Win32::UI::Shell::{
            NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NOTIFYICONDATAW, Shell_NotifyIconW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
            DestroyMenu, DestroyWindow, DispatchMessageW, EndMenu, GetCursorPos, GetMessageW,
            IsWindow, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
            RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TPM_BOTTOMALIGN,
            TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND,
            WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
        };

        const WM_TRAY: u32 = WM_APP + 1;
        const WM_SHOW_EXISTING: u32 = WM_APP + 2;
        const CMD_SHOW: usize = 1001;
        const CMD_EXIT: usize = 1002;
        const CMD_TOGGLE_RECORD: usize = 1003;
        const CMD_TOGGLE_REPLAY: usize = 1004;
        const CMD_SAVE_CLIP: usize = 1005;
        const CMD_TOGGLE_MIC_MUTE: usize = 1006;

        let (tx, rx) = mpsc::channel();
        let (hwnd_tx, hwnd_rx) = channel::<Result<isize, String>>();
        let alive = Arc::new(AtomicBool::new(true));
        let alive_t = Arc::clone(&alive);
        let toasts: Arc<Mutex<VecDeque<(String, String)>>> = Arc::new(Mutex::new(VecDeque::new()));
        let toasts_t = Arc::clone(&toasts);

        let handle = thread::spawn(move || unsafe {
            let class_name: Vec<u16> = "RecTrayClass\0".encode_utf16().collect();

            unsafe extern "system" fn wnd_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                unsafe {
                    if msg == WM_TRAY {
                        let ev = lparam as u32;
                        let state_ptr =
                            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                                hwnd,
                                windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                            ) as *const TrayState;
                        if !state_ptr.is_null() {
                            if ev == WM_LBUTTONUP {
                                let state = &*state_ptr;
                                restore_native_window(state.main_hwnd.load(Ordering::Relaxed));
                                let _ = state.tx.send(TrayEvent::ShowWindow);
                                if let Some(w) = &state.wakeup {
                                    w();
                                }
                            } else if ev == WM_RBUTTONUP {
                                let s = {
                                    let state = &*state_ptr;
                                    state.icon_state
                                };
                                let menu = CreatePopupMenu();
                                if !menu.is_null() {
                                    let append_item = |id: usize, label: &str, enabled: bool| {
                                        let mut wide: Vec<u16> = label.encode_utf16().collect();
                                        wide.push(0);
                                        let flags = if enabled {
                                            MF_STRING
                                        } else {
                                            MF_STRING | MF_GRAYED
                                        };
                                        AppendMenuW(menu, flags, id, wide.as_ptr());
                                    };
                                    append_item(CMD_SHOW, "Show rec", true);
                                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                                    append_item(
                                        CMD_TOGGLE_RECORD,
                                        if s.recording {
                                            "Stop Recording"
                                        } else {
                                            "Start Recording"
                                        },
                                        !s.replay && !s.streaming,
                                    );
                                    append_item(
                                        CMD_TOGGLE_REPLAY,
                                        if s.replay {
                                            "Stop Replay"
                                        } else {
                                            "Start Replay"
                                        },
                                        !s.recording && !s.streaming,
                                    );
                                    append_item(
                                        CMD_SAVE_CLIP,
                                        "Save Clip",
                                        s.recording || s.replay,
                                    );
                                    append_item(
                                        CMD_TOGGLE_MIC_MUTE,
                                        if s.mic_muted {
                                            "Unmute Mic"
                                        } else {
                                            "Mute Mic"
                                        },
                                        s.mic_configured && !s.ptt_owns_mute,
                                    );
                                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                                    append_item(CMD_EXIT, "Exit", true);
                                    let mut pt = POINT { x: 0, y: 0 };
                                    GetCursorPos(&mut pt);
                                    SetForegroundWindow(hwnd);
                                    TrackPopupMenu(
                                        menu,
                                        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                                        pt.x,
                                        pt.y,
                                        0,
                                        hwnd,
                                        std::ptr::null(),
                                    );
                                    PostMessageW(hwnd, WM_NULL, 0, 0);
                                    DestroyMenu(menu);
                                }
                            }
                        }
                        return 0;
                    }
                    if msg == WM_SHOW_EXISTING {
                        let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        ) as *const TrayState;
                        if !tx_ptr.is_null() {
                            let state = &*(tx_ptr);
                            restore_native_window(state.main_hwnd.load(Ordering::Relaxed));
                            let _ = state.tx.send(TrayEvent::ShowWindow);
                            if let Some(w) = &state.wakeup {
                                w();
                            }
                        }
                        return 0;
                    }
                    if msg == WM_COMMAND {
                        let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        ) as *const TrayState;
                        if !tx_ptr.is_null() {
                            let state = &*(tx_ptr);
                            match wparam & 0xFFFF {
                                CMD_SHOW => {
                                    restore_native_window(state.main_hwnd.load(Ordering::Relaxed));
                                    send_tray_event(state, TrayEvent::ShowWindow);
                                }
                                CMD_TOGGLE_RECORD => {
                                    send_tray_event(state, TrayEvent::ToggleRecord);
                                }
                                CMD_TOGGLE_REPLAY => {
                                    send_tray_event(state, TrayEvent::ToggleReplay);
                                }
                                CMD_SAVE_CLIP => {
                                    send_tray_event(state, TrayEvent::SaveClip);
                                }
                                CMD_TOGGLE_MIC_MUTE => {
                                    send_tray_event(state, TrayEvent::ToggleMicMute);
                                }
                                CMD_EXIT => {
                                    restore_native_window(state.main_hwnd.load(Ordering::Relaxed));
                                    send_tray_event(state, TrayEvent::Exit);
                                }
                                _ => {}
                            }
                        }
                        return 0;
                    }
                    if msg == WM_UPDATE_TRAY_STATE {
                        let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        ) as *mut TrayState;
                        if !tx_ptr.is_null() {
                            let state = &mut *tx_ptr;
                            let next = TrayIconState::from_bits(wparam as u8);
                            state.icon_state = next;
                            let (new_icon, new_owns) = create_tray_icon(next);
                            let old_icon = state.nid.hIcon;
                            let old_owns = state.owns_icon;
                            state.nid.hIcon = new_icon;
                            state.owns_icon = new_owns;
                            state.nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                            copy_utf16_z(&mut state.nid.szTip, next.tooltip_text());
                            Shell_NotifyIconW(NIM_MODIFY, &state.nid);
                            if old_owns && !old_icon.is_null() {
                                DestroyIcon(old_icon);
                            }
                        }
                        return 0;
                    }
                    let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                        hwnd,
                        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    ) as *const TrayState;
                    if !tx_ptr.is_null() {
                        let state = &*(tx_ptr);
                        if state.wm_taskbar_created != 0 && msg == state.wm_taskbar_created {
                            Shell_NotifyIconW(NIM_ADD, &state.nid);
                            return 0;
                        }
                    }
                    if msg == WM_SHOW_TOAST {
                        let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        ) as *const TrayState;
                        if !tx_ptr.is_null() {
                            let state = &*tx_ptr;
                            let pending = state
                                .toasts
                                .lock()
                                .map(|mut q| std::mem::take(&mut *q))
                                .unwrap_or_default();
                            for (title, body) in pending {
                                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                                nid.hWnd = hwnd;
                                nid.uID = 1;
                                nid.uFlags = NIF_INFO;
                                nid.dwInfoFlags = NIIF_INFO;
                                copy_utf16_z(&mut nid.szInfoTitle, &title);
                                copy_utf16_z(&mut nid.szInfo, &body);
                                Shell_NotifyIconW(NIM_MODIFY, &nid);
                            }
                        }
                        return 0;
                    }
                    if msg == WM_CLOSE {
                        EndMenu();
                        PostQuitMessage(0);
                        return 0;
                    }
                    if msg == WM_DESTROY {
                        PostQuitMessage(0);
                        return 0;
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }

            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: std::ptr::null_mut(),
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if hwnd.is_null() {
                let _ = hwnd_tx.send(Err("CreateWindowExW failed for tray".into()));
                return;
            }

            let taskbar_msg: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
            let wm_taskbar_created = RegisterWindowMessageW(taskbar_msg.as_ptr());

            let (initial_icon, owns_icon) = create_tray_icon(TrayIconState::default());
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = initial_icon;
            copy_utf16_z(&mut nid.szTip, TrayIconState::default().tooltip_text());

            let tx_box = Box::new(TrayState {
                tx,
                wakeup,
                main_hwnd,
                wm_taskbar_created,
                owns_icon,
                icon_state: TrayIconState::default(),
                nid,
                toasts: toasts_t,
            });
            let tx_raw = Box::into_raw(tx_box);
            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                tx_raw as isize,
            );

            if Shell_NotifyIconW(NIM_ADD, &(*tx_raw).nid) == 0 {
                alive_t.store(false, Ordering::Release);
                windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    hwnd,
                    windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    0,
                );
                if IsWindow(hwnd) != 0 {
                    DestroyWindow(hwnd);
                }
                let boxed = Box::from_raw(tx_raw);
                if boxed.owns_icon && !boxed.nid.hIcon.is_null() {
                    DestroyIcon(boxed.nid.hIcon);
                }
                drop(boxed);
                let _ = hwnd_tx.send(Err("Shell_NotifyIconW(NIM_ADD) failed".into()));
                return;
            }

            let _ = hwnd_tx.send(Ok(hwnd as isize));

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            alive_t.store(false, Ordering::Release);
            Shell_NotifyIconW(NIM_DELETE, &(*tx_raw).nid);
            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                0,
            );
            if IsWindow(hwnd) != 0 {
                DestroyWindow(hwnd);
            }
            let boxed = Box::from_raw(tx_raw);
            if boxed.owns_icon && !boxed.nid.hIcon.is_null() {
                DestroyIcon(boxed.nid.hIcon);
            }
            drop(boxed);
        });

        let hwnd = hwnd_rx
            .recv()
            .map_err(|_| "tray thread exited unexpectedly".to_string())??;

        Ok(Self {
            rx,
            hwnd,
            alive,
            last_state_bits: AtomicU8::new(0),
            toasts,
            handle: Some(handle),
        })
    }

    pub fn set_state(&self, state: TrayIconState) {
        let bits = state.to_bits();
        if self.last_state_bits.swap(bits, Ordering::Relaxed) != bits
            && self.alive.load(Ordering::Acquire)
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
            unsafe {
                PostMessageW(self.hwnd as _, WM_UPDATE_TRAY_STATE, bits as usize, 0);
            }
        }
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.alive.load(Ordering::Acquire).then_some(self.hwnd)
    }

    /// Show a Windows tray balloon/toast notification when `enabled` is true.
    pub fn show_toast(&self, enabled: bool, title: &str, body: &str) {
        if !enabled || !self.alive.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut q) = self.toasts.lock() {
            while q.len() >= 8 {
                q.pop_front();
            }
            q.push_back((title.to_string(), body.to_string()));
        }
        use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
        unsafe {
            PostMessageW(self.hwnd as _, WM_SHOW_TOAST, 0, 0);
        }
    }
}

#[cfg(windows)]
fn copy_utf16_z<const N: usize>(dst: &mut [u16; N], s: &str) {
    if N == 0 {
        return;
    }
    let max_chars = N - 1;
    let mut len = 0;
    for unit in s.encode_utf16().take(max_chars) {
        dst[len] = unit;
        len += 1;
    }
    if len > 0 && (0xD800..=0xDBFF).contains(&dst[len - 1]) {
        len -= 1;
    }
    dst[len] = 0;
}

#[cfg(windows)]
impl Drop for TrayHandle {
    fn drop(&mut self) {
        if self.alive.load(Ordering::Acquire) {
            use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
            unsafe {
                PostMessageW(self.hwnd as _, WM_CLOSE, 0, 0);
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(not(windows))]
impl TrayHandle {
    pub fn start_with_wakeup(
        _wakeup: Option<Wakeup>,
        _main_hwnd: Arc<AtomicIsize>,
    ) -> Result<Self, String> {
        let (_tx, rx) = mpsc::channel();
        Ok(Self { rx, handle: None })
    }

    pub fn show_toast(&self, _enabled: bool, _title: &str, _body: &str) {}

    pub fn hwnd(&self) -> Option<isize> {
        None
    }

    pub fn set_state(&self, _state: TrayIconState) {}
}

/// Copy a file path onto the Windows clipboard as `CF_HDROP` so it can be pasted
/// directly into Discord, Explorer, etc. with Ctrl+V.
#[cfg(windows)]
pub fn copy_file_to_clipboard(
    path: &std::path::Path,
    owner_hwnd: Option<isize>,
) -> Result<(), String> {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows_sys::Win32::UI::Shell::DROPFILES;

    const CF_HDROP: u32 = 15;

    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let clean = crate::config::clean_windows_path_string(&abs).replace('/', "\\");
    let mut wide: Vec<u16> = clean.encode_utf16().collect();
    wide.push(0);
    wide.push(0);

    let header_bytes = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_bytes + wide.len() * 2;
    let hwnd = owner_hwnd.unwrap_or(0) as windows_sys::Win32::Foundation::HWND;

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(hwnd) != 0 {
                opened = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if !opened {
            return Err("OpenClipboard failed".into());
        }
        if EmptyClipboard() == 0 {
            CloseClipboard();
            return Err("EmptyClipboard failed".into());
        }
        let hmem = GlobalAlloc(GHND, total_bytes);
        if hmem.is_null() {
            CloseClipboard();
            return Err("GlobalAlloc failed".into());
        }
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("GlobalLock failed".into());
        }

        let df = DROPFILES {
            pFiles: header_bytes as u32,
            pt: windows_sys::Win32::Foundation::POINT { x: 0, y: 0 },
            fNC: 0,
            fWide: 1,
        };
        std::ptr::write(ptr as *mut DROPFILES, df);
        std::ptr::copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            ptr.add(header_bytes),
            wide.len() * 2,
        );
        GlobalUnlock(hmem);

        if SetClipboardData(CF_HDROP, hmem).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("SetClipboardData(CF_HDROP) failed".into());
        }
        CloseClipboard();
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn copy_file_to_clipboard(
    _path: &std::path::Path,
    _owner_hwnd: Option<isize>,
) -> Result<(), String> {
    Err("Clipboard file copy is only supported on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_ico_and_live_badge_overlays_produce_valid_dibs() {
        assert_eq!(&EMBEDDED_ICO[..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(EMBEDDED_ICO.len(), 22 + 40 + 4096 + 128);

        let base = build_tray_icon_dib(TrayIconState::default());
        let rec = build_tray_icon_dib(TrayIconState {
            recording: true,
            ..Default::default()
        });
        let rec_muted = build_tray_icon_dib(TrayIconState {
            recording: true,
            mic_muted: true,
            ..Default::default()
        });
        assert_eq!(base.len(), 40 + 4096 + 128);
        assert_ne!(base, rec);
        assert_ne!(rec, rec_muted);

        // Bottom-right (24, 24) -> dib_row = 7, col = 24 has bright red channel in recording state.
        let rec_idx = 40 + (7 * 32 + 24) * 4;
        assert!(rec[rec_idx + 2] > 200 && rec[rec_idx] < 100);

        // Top-right (23, 6) -> dib_row = 25, col = 23 is amber inside badge, while center (24, 7) has dark slash.
        let mute_idx = 40 + (25 * 32 + 23) * 4;
        assert!(rec_muted[mute_idx + 2] > 180 && rec_muted[mute_idx + 1] > 100);
        let slash_idx = 40 + (24 * 32 + 24) * 4;
        assert!(rec_muted[slash_idx + 2] < 80);

        let bits = TrayIconState {
            recording: true,
            replay: false,
            streaming: false,
            mic_muted: true,
            mic_configured: true,
            ptt_owns_mute: true,
        };
        assert_eq!(TrayIconState::from_bits(bits.to_bits()), bits);

        // Verify AND-mask bits are cleared wherever a badge pixel was drawn even when starting all 0xFF.
        let mut dib = EMBEDDED_ICO[22..].to_vec();
        let mask_offset = ICO_PIXELS_OFFSET + ICO_DIM * ICO_DIM * 4;
        dib[mask_offset..].fill(0xFF);
        apply_tray_overlays(
            &mut dib,
            TrayIconState {
                recording: true,
                ..Default::default()
            },
        );
        // Bottom-right red badge center (x = 24, y = 24 -> dib_row = 7): bit 0 (0x80) must now be 0.
        let mask_byte = dib[mask_offset + 7 * 4 + (24 / 8)];
        assert_eq!(mask_byte & 0x80u8, 0);
    }
}
