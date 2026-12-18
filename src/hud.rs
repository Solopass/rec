use crate::config::HudCorner;
use crate::gui::ActiveKind;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Default for MonitorRect {
    fn default() -> Self {
        Self {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HudSnapshot {
    pub kind: ActiveKind,
    pub mic_muted: bool,
    pub mic_configured: bool,
    pub elapsed_label: String,
    pub flash: Option<(String, Instant)>,
    pub visible: bool,
    pub show_when_idle: bool,
    pub corner: HudCorner,
    pub opacity: f32,
    pub dpi_scale: f32,
    pub monitor_rect: MonitorRect,
}

impl Default for HudSnapshot {
    fn default() -> Self {
        Self {
            kind: ActiveKind::Idle,
            mic_muted: false,
            mic_configured: false,
            elapsed_label: String::new(),
            flash: None,
            visible: false,
            show_when_idle: false,
            corner: HudCorner::TopRight,
            opacity: 0.85,
            dpi_scale: 1.0,
            monitor_rect: MonitorRect::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudMetrics {
    pub font_height: i32,
    pub height: i32,
    pub min_width: i32,
    pub pad_left: i32,
    pub pad_right: i32,
    pub max_text_width: i32,
    pub radius: f32,
    pub dot_cx: f32,
    pub dot_r: f32,
    pub margin: i32,
}

pub fn hud_metrics_for_scale(scale: f32) -> HudMetrics {
    let s = if scale.is_finite() {
        scale.clamp(1.0, 3.0)
    } else {
        1.0
    };
    let px = |base: f32| (base * s).round() as i32;
    HudMetrics {
        font_height: -px(16.0),
        height: px(34.0),
        min_width: px(96.0),
        pad_left: px(32.0),
        pad_right: px(14.0),
        max_text_width: px(560.0),
        radius: 12.0 * s,
        dot_cx: 17.0 * s,
        dot_r: 5.0 * s,
        margin: px(18.0),
    }
}

/// Compute top-left screen coordinates `(x, y)` for a HUD pill inside `mon`.
pub fn compute_hud_window_pos(
    mon: MonitorRect,
    corner: HudCorner,
    width: i32,
    height: i32,
    margin: i32,
) -> (i32, i32) {
    let w = width.max(1);
    let h = height.max(1);
    let right_x = mon.left + (mon.width - w - margin).max(margin);
    let bottom_y = mon.top + (mon.height - h - margin).max(margin);
    let left_x = mon.left + margin;
    let top_y = mon.top + margin;
    match corner {
        HudCorner::TopLeft => (left_x, top_y),
        HudCorner::TopRight => (right_x, top_y),
        HudCorner::BottomLeft => (left_x, bottom_y),
        HudCorner::BottomRight => (right_x, bottom_y),
    }
}

/// Build the HUD pill text and accent RGB dot color from the current snapshot.
pub fn format_hud_text(snap: &HudSnapshot, now: Instant) -> (String, [u8; 3]) {
    let (status, dot) = match snap.kind {
        ActiveKind::Recording => (
            if snap.elapsed_label.is_empty() {
                "REC".to_string()
            } else {
                format!("REC  {}", snap.elapsed_label)
            },
            [255, 68, 58],
        ),
        ActiveKind::Replay => ("BUF".to_string(), [56, 189, 248]),
        ActiveKind::Streaming => (
            if snap.elapsed_label.is_empty() {
                "LIVE".to_string()
            } else {
                format!("LIVE  {}", snap.elapsed_label)
            },
            [168, 85, 247],
        ),
        ActiveKind::Idle => ("IDLE".to_string(), [135, 145, 160]),
    };

    let mut parts = vec![status];
    if snap.mic_configured && snap.mic_muted {
        parts.push("MIC OFF".to_string());
    }
    if let Some((msg, exp)) = &snap.flash
        && *exp > now
        && !msg.trim().is_empty()
    {
        parts.push(msg.trim().to_string());
    }
    (parts.join("  •  "), dot)
}

pub struct HudHandle {
    shared: Arc<Mutex<HudSnapshot>>,
    alive: Arc<AtomicBool>,
    #[cfg(windows)]
    hwnd: Arc<AtomicIsize>,
    handle: Option<JoinHandle<()>>,
}

#[cfg(windows)]
#[derive(PartialEq, Eq)]
struct RenderedHudSig {
    text: String,
    dot: [u8; 3],
    mon_left: i32,
    mon_top: i32,
    mon_width: i32,
    mon_height: i32,
    corner: HudCorner,
    alpha: u8,
    scale_pct: u32,
    visible: bool,
}

#[cfg(windows)]
const WM_HUD_UPDATE: u32 = 0x8000 + 10; // WM_APP + 10
#[cfg(windows)]
const WM_DPICHANGED: u32 = 0x02E0;
#[cfg(windows)]
const HUD_FLASH_TIMER_ID: usize = 1;

impl HudHandle {
    #[cfg(windows)]
    pub fn start() -> Result<Self, String> {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
            GetMessageW, IsWindow, KillTimer, MSG, PostQuitMessage, RegisterClassW, SW_HIDE,
            SetWindowLongPtrW, ShowWindow, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_TIMER,
            WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_EX_TRANSPARENT, WS_POPUP,
        };

        struct HudThreadState {
            shared: Arc<Mutex<HudSnapshot>>,
            last_rendered: Option<RenderedHudSig>,
            window_dpi: Option<u16>,
        }

        let shared = Arc::new(Mutex::new(HudSnapshot::default()));
        let alive = Arc::new(AtomicBool::new(true));
        let hwnd_atomic = Arc::new(AtomicIsize::new(0));
        let (init_tx, init_rx) = channel::<Result<(), String>>();

        let shared_t = Arc::clone(&shared);
        let alive_t = Arc::clone(&alive);
        let hwnd_t = Arc::clone(&hwnd_atomic);

        let handle = thread::spawn(move || unsafe {
            let class_name: Vec<u16> = "RecStatusHudClass\0".encode_utf16().collect();

            unsafe extern "system" fn wnd_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                unsafe {
                    if msg == WM_HUD_UPDATE
                        || msg == WM_DPICHANGED
                        || (msg == WM_TIMER && wparam == HUD_FLASH_TIMER_ID)
                    {
                        if msg == WM_TIMER {
                            KillTimer(hwnd, HUD_FLASH_TIMER_ID);
                        }
                        let ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                            hwnd,
                            GWLP_USERDATA,
                        ) as *mut HudThreadState;
                        if !ptr.is_null() {
                            let st = &mut *ptr;
                            if msg == WM_DPICHANGED {
                                let new_dpi = ((wparam >> 16) & 0xFFFF) as u16;
                                if new_dpi > 0 {
                                    st.window_dpi = Some(new_dpi);
                                }
                            }
                            let snap = st.shared.lock().map(|g| g.clone()).unwrap_or_default();
                            paint_hud_window(hwnd, &snap, st.window_dpi, &mut st.last_rendered);
                        }
                        return 0;
                    }
                    if msg == WM_CLOSE {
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

            let ex_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if hwnd.is_null() {
                alive_t.store(false, Ordering::Release);
                let _ = init_tx.send(Err("CreateWindowExW failed for HUD".into()));
                return;
            }
            ShowWindow(hwnd, SW_HIDE);

            let state_box = Box::new(HudThreadState {
                shared: shared_t,
                last_rendered: None,
                window_dpi: None,
            });
            let state_raw = Box::into_raw(state_box);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_raw as isize);
            hwnd_t.store(hwnd as isize, Ordering::Release);
            let _ = init_tx.send(Ok(()));

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            alive_t.store(false, Ordering::Release);
            hwnd_t.store(0, Ordering::Release);
            KillTimer(hwnd, HUD_FLASH_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if IsWindow(hwnd) != 0 {
                DestroyWindow(hwnd);
            }
            drop(Box::from_raw(state_raw));
        });

        init_rx
            .recv()
            .map_err(|_| "HUD thread exited unexpectedly".to_string())??;

        Ok(Self {
            shared,
            alive,
            hwnd: hwnd_atomic,
            handle: Some(handle),
        })
    }

    #[cfg(not(windows))]
    pub fn start() -> Result<Self, String> {
        Ok(Self {
            shared: Arc::new(Mutex::new(HudSnapshot::default())),
            alive: Arc::new(AtomicBool::new(false)),
            handle: None,
        })
    }

    pub fn update(&self, snap: HudSnapshot) {
        if let Ok(mut g) = self.shared.lock() {
            if *g == snap {
                return;
            }
            *g = snap;
        }
        #[cfg(windows)]
        {
            let h = self.hwnd.load(Ordering::Acquire);
            if h != 0 && self.alive.load(Ordering::Acquire) {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        h as _,
                        WM_HUD_UPDATE,
                        0,
                        0,
                    );
                }
            }
        }
    }
}

#[cfg(windows)]
impl Drop for HudHandle {
    fn drop(&mut self) {
        let h = self.hwnd.load(Ordering::Acquire);
        if h != 0 && self.alive.load(Ordering::Acquire) {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                    h as _,
                    windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                    0,
                    0,
                );
            }
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(not(windows))]
impl Drop for HudHandle {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn hud_alpha_u8(opacity: f32) -> u8 {
    let clamped = if opacity.is_finite() {
        opacity.clamp(0.3, 1.0)
    } else {
        0.85
    };
    (clamped * 230.0).round() as u8
}

#[cfg(windows)]
unsafe fn paint_hud_window(
    hwnd: windows_sys::Win32::Foundation::HWND,
    snap: &HudSnapshot,
    window_dpi: Option<u16>,
    last_rendered: &mut Option<RenderedHudSig>,
) {
    use windows_sys::Win32::Foundation::{POINT, RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
        BLENDFUNCTION, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
        DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
        DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_SWISS, FW_SEMIBOLD, GetDeviceCaps,
        LOGPIXELSY, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_TOPMOST, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer,
        SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow,
    };

    let now = Instant::now();
    let flash_active = snap
        .flash
        .as_ref()
        .is_some_and(|(msg, exp)| *exp > now && !msg.trim().is_empty());
    let effectively_visible =
        snap.visible && (snap.kind != ActiveKind::Idle || snap.show_when_idle || flash_active);
    if !effectively_visible {
        unsafe { ShowWindow(hwnd, SW_HIDE) };
        if let Some(prev) = last_rendered.as_mut() {
            prev.visible = false;
        }
        return;
    }

    if let Some((_, exp)) = &snap.flash
        && *exp > now
    {
        let ms = exp
            .saturating_duration_since(now)
            .as_millis()
            .clamp(50, 5000) as u32;
        unsafe { SetTimer(hwnd, HUD_FLASH_TIMER_ID, ms + 25, None) };
    }

    let (text, dot) = format_hud_text(snap, now);
    let alpha_u8 = hud_alpha_u8(snap.opacity);

    let wide_text: Vec<u16> = text.encode_utf16().collect();
    let font_face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();

    unsafe {
        let hdc = CreateCompatibleDC(std::ptr::null_mut());
        if hdc.is_null() {
            return;
        }
        let snap_scale = if snap.dpi_scale.is_finite() {
            snap.dpi_scale.clamp(1.0, 3.0)
        } else {
            1.0
        };
        let dpi_scale = if let Some(dpi) = window_dpi {
            (dpi as f32 / 96.0).clamp(1.0, 3.0)
        } else if snap_scale > 1.0 {
            snap_scale
        } else {
            let dpi = GetDeviceCaps(hdc, LOGPIXELSY as i32);
            if dpi > 0 {
                (dpi as f32 / 96.0).clamp(1.0, 3.0)
            } else {
                1.0
            }
        };
        let res_scale = if snap.monitor_rect.height >= 2160 {
            (snap.monitor_rect.height as f32 / 1440.0).clamp(1.0, 2.5)
        } else {
            1.0
        };
        let scale = if window_dpi.is_some() {
            dpi_scale.max(res_scale)
        } else {
            dpi_scale.max(snap_scale).max(res_scale)
        };
        let m = hud_metrics_for_scale(scale);
        let sig = RenderedHudSig {
            text: text.clone(),
            dot,
            mon_left: snap.monitor_rect.left,
            mon_top: snap.monitor_rect.top,
            mon_width: snap.monitor_rect.width,
            mon_height: snap.monitor_rect.height,
            corner: snap.corner,
            alpha: alpha_u8,
            scale_pct: (scale * 100.0).round() as u32,
            visible: true,
        };
        if last_rendered.as_ref() == Some(&sig) {
            DeleteDC(hdc);
            return;
        }
        let font = CreateFontW(
            m.font_height,
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_SWISS) as u32,
            font_face.as_ptr(),
        );
        let old_font = if !font.is_null() {
            SelectObject(hdc, font)
        } else {
            std::ptr::null_mut()
        };

        let mut calc_rect = RECT {
            left: 0,
            top: 0,
            right: m.max_text_width + 40,
            bottom: m.height + 10,
        };
        if !wide_text.is_empty() {
            const DT_CALCRECT: u32 = 0x0000_0400;
            DrawTextW(
                hdc,
                wide_text.as_ptr(),
                wide_text.len() as i32,
                &mut calc_rect,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        let text_w = (calc_rect.right - calc_rect.left).clamp(32, m.max_text_width);
        let width = (text_w + m.pad_left + m.pad_right).max(m.min_width);
        let height = m.height;

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(
            hdc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            std::ptr::null_mut(),
            0,
        );
        if hbmp.is_null() || bits_ptr.is_null() {
            if !old_font.is_null() {
                SelectObject(hdc, old_font);
            }
            if !font.is_null() {
                DeleteObject(font);
            }
            DeleteDC(hdc);
            return;
        }
        let old_bmp = SelectObject(hdc, hbmp);

        // Pre-fill RGB canvas with solid pill background so GDI antialiased text
        // blends smoothly without ClearType fringes before we apply pill alpha mask.
        let bg_r = 20u8;
        let bg_g = 23u8;
        let bg_b = 30u8;
        let px_count = (width * height) as usize;
        let buf = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, px_count * 4);
        for px in buf.as_chunks_mut::<4>().0 {
            px[0] = bg_b;
            px[1] = bg_g;
            px[2] = bg_r;
            px[3] = 255;
        }

        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, 0x00F4_F6FA); // crisp off-white RGB (BGR in COLORREF)
        let mut text_rect = RECT {
            left: m.pad_left,
            top: 0,
            right: width - m.pad_right,
            bottom: height,
        };
        if !wide_text.is_empty() {
            DrawTextW(
                hdc,
                wide_text.as_ptr(),
                wide_text.len() as i32,
                &mut text_rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // Apply anti-aliased rounded pill mask + crisp status dot + premultiplied alpha.
        let radius = m.radius;
        let cx_half = width as f32 * 0.5;
        let cy_half = height as f32 * 0.5;
        let hx = cx_half - 1.0;
        let hy = cy_half - 1.0;
        let dot_cx = m.dot_cx;
        let dot_cy = cy_half;
        let dot_r = m.dot_r;

        for y in 0..height {
            for x in 0..width {
                let px_f = x as f32 + 0.5;
                let py_f = y as f32 + 0.5;
                let dx = ((px_f - cx_half).abs() - (hx - radius)).max(0.0);
                let dy = ((py_f - cy_half).abs() - (hy - radius)).max(0.0);
                let dist = (dx * dx + dy * dy).sqrt() - radius;
                let mask = (0.7 - dist).clamp(0.0, 1.0);
                let rim = if (-1.2..=0.5).contains(&dist) {
                    (1.0 - (dist + 0.35).abs() / 0.85).clamp(0.0, 1.0) * 0.35
                } else {
                    0.0
                };

                let idx = ((y * width + x) * 4) as usize;
                let mut b = buf[idx] as f32;
                let mut g = buf[idx + 1] as f32;
                let mut r = buf[idx + 2] as f32;
                if rim > 0.0 {
                    b = b * (1.0 - rim) + 120.0 * rim;
                    g = g * (1.0 - rim) + 130.0 * rim;
                    r = r * (1.0 - rim) + 148.0 * rim;
                }

                let dot_dist = ((px_f - dot_cx).powi(2) + (py_f - dot_cy).powi(2)).sqrt();
                let mut pixel_opacity = (alpha_u8 as f32 / 255.0) * mask;
                if dot_dist <= dot_r + 0.7 {
                    let dot_aa = (dot_r + 0.7 - dot_dist).clamp(0.0, 1.0);
                    r = r * (1.0 - dot_aa) + (dot[0] as f32) * dot_aa;
                    g = g * (1.0 - dot_aa) + (dot[1] as f32) * dot_aa;
                    b = b * (1.0 - dot_aa) + (dot[2] as f32) * dot_aa;
                    pixel_opacity = pixel_opacity.max(dot_aa * (alpha_u8 as f32 / 255.0).max(0.9));
                }

                let a = (pixel_opacity * 255.0).round().clamp(0.0, 255.0);
                let premul = a / 255.0;
                buf[idx] = (b * premul).round().clamp(0.0, 255.0) as u8;
                buf[idx + 1] = (g * premul).round().clamp(0.0, 255.0) as u8;
                buf[idx + 2] = (r * premul).round().clamp(0.0, 255.0) as u8;
                buf[idx + 3] = a as u8;
            }
        }

        let (wx, wy) =
            compute_hud_window_pos(snap.monitor_rect, snap.corner, width, height, m.margin);
        let dst_pt = POINT { x: wx, y: wy };
        let src_pt = POINT { x: 0, y: 0 };
        let sz = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        let updated = UpdateLayeredWindow(
            hwnd,
            std::ptr::null_mut(),
            &dst_pt,
            &sz,
            hdc,
            &src_pt,
            0,
            &blend,
            ULW_ALPHA,
        );
        if updated != 0 {
            let positioned = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if positioned != 0 {
                *last_rendered = Some(sig);
            }
        }

        SelectObject(hdc, old_bmp);
        DeleteObject(hbmp);
        if !old_font.is_null() {
            SelectObject(hdc, old_font);
        }
        if !font.is_null() {
            DeleteObject(font);
        }
        DeleteDC(hdc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn compute_hud_window_pos_places_all_four_corners_with_monitor_offset() {
        let mon = MonitorRect {
            left: 1920,
            top: 0,
            width: 2560,
            height: 1440,
        };
        assert_eq!(
            compute_hud_window_pos(mon, HudCorner::TopLeft, 200, 34, 18),
            (1938, 18)
        );
        assert_eq!(
            compute_hud_window_pos(mon, HudCorner::TopRight, 200, 34, 18),
            (1920 + 2560 - 200 - 18, 18)
        );
        assert_eq!(
            compute_hud_window_pos(mon, HudCorner::BottomLeft, 200, 34, 18),
            (1938, 1440 - 34 - 18)
        );
        assert_eq!(
            compute_hud_window_pos(mon, HudCorner::BottomRight, 200, 34, 18),
            (1920 + 2560 - 200 - 18, 1440 - 34 - 18)
        );
    }

    #[test]
    fn format_hud_text_includes_elapsed_mic_off_and_active_flash() {
        let now = Instant::now();
        let snap = HudSnapshot {
            kind: ActiveKind::Recording,
            mic_muted: true,
            mic_configured: true,
            elapsed_label: "01:23".into(),
            flash: Some(("CLIP SAVED".into(), now + Duration::from_secs(2))),
            ..Default::default()
        };
        let (text, dot) = format_hud_text(&snap, now);
        assert_eq!(text, "REC  01:23  •  MIC OFF  •  CLIP SAVED");
        assert_eq!(dot, [255, 68, 58]);

        // Expired flash drops cleanly.
        let (later_text, _) = format_hud_text(&snap, now + Duration::from_secs(3));
        assert_eq!(later_text, "REC  01:23  •  MIC OFF");
    }

    #[test]
    fn hud_metrics_scale_with_dpi() {
        let m100 = hud_metrics_for_scale(1.0);
        assert_eq!(m100.height, 34);
        assert_eq!(m100.font_height, -16);
        assert_eq!(m100.margin, 18);

        let m150 = hud_metrics_for_scale(1.5);
        assert_eq!(m150.height, 51);
        assert_eq!(m150.font_height, -24);
        assert_eq!(m150.margin, 27);

        let m200 = hud_metrics_for_scale(2.0);
        assert_eq!(m200.height, 68);
        assert_eq!(m200.font_height, -32);

        assert_eq!(hud_metrics_for_scale(f32::NAN), m100);
        assert_eq!(hud_metrics_for_scale(0.5), m100);
    }

    #[test]
    fn hud_alpha_sanitizes_nan_and_clamps_bounds() {
        let fallback = (0.85_f32 * 230.0).round() as u8;
        assert_eq!(hud_alpha_u8(f32::NAN), fallback);
        assert_eq!(hud_alpha_u8(f32::INFINITY), fallback);
        assert_eq!(hud_alpha_u8(f32::NEG_INFINITY), fallback);
        assert_eq!(hud_alpha_u8(0.0), (0.3_f32 * 230.0).round() as u8);
        assert_eq!(hud_alpha_u8(2.0), 230);
    }
}
