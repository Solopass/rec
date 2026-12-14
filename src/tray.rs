use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};

pub type Wakeup = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueKind {
    Start,
    Stop,
    Clip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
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
    handle: Option<JoinHandle<()>>,
}

#[cfg(windows)]
impl TrayHandle {
    pub fn start_with_wakeup(wakeup: Option<Wakeup>) -> Result<Self, String> {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
        use windows_sys::Win32::UI::Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
            Shell_NotifyIconW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
            DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION, IsWindow,
            LoadIconW, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
            SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage,
            WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
        };

        const WM_TRAY: u32 = WM_APP + 1;
        const WM_SHOW_EXISTING: u32 = WM_APP + 2;
        const CMD_SHOW: usize = 1001;
        const CMD_EXIT: usize = 1002;

        let (tx, rx) = mpsc::channel();
        let (hwnd_tx, hwnd_rx) = channel::<Result<isize, String>>();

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
                        let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        ) as *const mpsc::Sender<TrayEvent>;
                        if !tx_ptr.is_null() {
                            let state = &*(tx_ptr as *const (mpsc::Sender<TrayEvent>, Option<Wakeup>));
                            if ev == WM_LBUTTONUP {
                                let _ = state.0.send(TrayEvent::ShowWindow);
                                if let Some(w) = &state.1 {
                                    w();
                                }
                            } else if ev == WM_RBUTTONUP {
                                let menu = CreatePopupMenu();
                                let show_txt: Vec<u16> = "Show rec\0".encode_utf16().collect();
                                let exit_txt: Vec<u16> = "Exit\0".encode_utf16().collect();
                                AppendMenuW(menu, MF_STRING, CMD_SHOW, show_txt.as_ptr());
                                AppendMenuW(menu, MF_STRING, CMD_EXIT, exit_txt.as_ptr());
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
                        return 0;
                    }
                    if msg == WM_SHOW_EXISTING {
                        let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        ) as *const (mpsc::Sender<TrayEvent>, Option<Wakeup>);
                        if !tx_ptr.is_null() {
                            let state = &*(tx_ptr);
                            let _ = state.0.send(TrayEvent::ShowWindow);
                            if let Some(w) = &state.1 {
                                w();
                            }
                        }
                        return 0;
                    }
                    if msg == WM_COMMAND {
                        let tx_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        ) as *const mpsc::Sender<TrayEvent>;
                        if !tx_ptr.is_null() {
                            let state = &*(tx_ptr as *const (mpsc::Sender<TrayEvent>, Option<Wakeup>));
                            match wparam & 0xFFFF {
                                CMD_SHOW => {
                                    let _ = state.0.send(TrayEvent::ShowWindow);
                                    if let Some(w) = &state.1 {
                                        w();
                                    }
                                }
                                CMD_EXIT => {
                                    let _ = state.0.send(TrayEvent::Exit);
                                    if let Some(w) = &state.1 {
                                        w();
                                    }
                                }
                                _ => {}
                            }
                        }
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

            let tx_box = Box::new((tx, wakeup));
            let tx_raw = Box::into_raw(tx_box);
            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                tx_raw as isize,
            );

            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
            copy_utf16_z(&mut nid.szTip, "rec — AMD RX 9070 XT Recorder");
            Shell_NotifyIconW(NIM_ADD, &nid);

            let _ = hwnd_tx.send(Ok(hwnd as isize));

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            Shell_NotifyIconW(NIM_DELETE, &nid);
            if IsWindow(hwnd) != 0 {
                DestroyWindow(hwnd);
            }
            drop(Box::from_raw(tx_raw));
        });

        let hwnd = hwnd_rx
            .recv()
            .map_err(|_| "tray thread exited unexpectedly".to_string())??;

        Ok(Self {
            rx,
            hwnd,
            handle: Some(handle),
        })
    }

    /// Show a Windows tray balloon/toast notification when `enabled` is true.
    pub fn show_toast(&self, enabled: bool, title: &str, body: &str) {
        if !enabled {
            return;
        }
        use windows_sys::Win32::UI::Shell::{
            NIF_INFO, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
        };
        unsafe {
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd as _;
            nid.uID = 1;
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO;

            copy_utf16_z(&mut nid.szInfoTitle, title);
            copy_utf16_z(&mut nid.szInfo, body);

            Shell_NotifyIconW(NIM_MODIFY, &nid);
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
    dst[len] = 0;
}

#[cfg(windows)]
impl Drop for TrayHandle {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        unsafe {
            PostMessageW(self.hwnd as _, WM_CLOSE, 0, 0);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(not(windows))]
impl TrayHandle {
    pub fn start_with_wakeup(_wakeup: Option<Wakeup>) -> Result<Self, String> {
        let (_tx, rx) = mpsc::channel();
        Ok(Self { rx, handle: None })
    }

    pub fn show_toast(&self, _enabled: bool, _title: &str, _body: &str) {}
}
