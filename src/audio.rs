use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessLoopbackMode {
    IncludeTree,
    ExcludeTree,
}

#[derive(Debug, Clone)]
pub enum WasapiRole {
    DesktopLoopback {
        device_name: Option<String>,
        gain_db: f32,
        process_mode: Option<(ProcessLoopbackMode, u32)>,
        process_exe: Option<String>,
    },
    Microphone {
        device_name: Option<String>,
        mono: bool,
        muted: bool,
        gain_db: f32,
        gate_db: f32,
    },
}

#[cfg(windows)]
pub(crate) fn play_wav_blocking(wav_path: &Path, cancel: &AtomicBool) -> Result<(), String> {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};

    if cancel.load(Ordering::SeqCst) {
        return Ok(());
    }
    let data_bytes = std::fs::metadata(wav_path)
        .map(|m| m.len())
        .unwrap_or(0)
        .saturating_sub(44);
    let play_ms = ((data_bytes * 1000) / 192_000).clamp(250, 10_000) + 350;

    let clean = crate::config::clean_windows_path_string(wav_path).replace('/', "\\");
    let mut wide: Vec<u16> = clean.encode_utf16().collect();
    wide.push(0);
    let ok = unsafe {
        PlaySoundW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            SND_FILENAME | SND_NODEFAULT | SND_ASYNC,
        )
    };
    if ok == 0 {
        if cancel.load(Ordering::SeqCst) {
            return Ok(());
        }
        return Err("Failed to play mic check audio".into());
    }

    let deadline = Instant::now() + Duration::from_millis(play_ms);
    loop {
        if cancel.load(Ordering::SeqCst) {
            stop_wav_playback();
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
    stop_wav_playback();
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn play_wav_blocking(_wav_path: &Path, _cancel: &AtomicBool) -> Result<(), String> {
    stop_wav_playback();
    Ok(())
}

#[cfg(windows)]
pub(crate) fn stop_wav_playback() {
    use windows_sys::Win32::Media::Audio::PlaySoundW;
    unsafe {
        let _ = PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
    }
}

#[cfg(not(windows))]
pub(crate) fn stop_wav_playback() {}

/// Return true if Windows build supports per-app WASAPI process loopback (20348+).
#[cfg(windows)]
pub fn is_process_loopback_supported() -> bool {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0"
        .encode_utf16()
        .collect();
    let val_name: Vec<u16> = "CurrentBuildNumber\0".encode_utf16().collect();
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut buf = [0u16; 64];
        let mut buf_bytes = (buf.len() * 2) as u32;
        let mut reg_type = 0u32;
        let ok = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr() as *mut u8,
            &mut buf_bytes,
        );
        RegCloseKey(hkey);
        if ok != 0 || reg_type != REG_SZ {
            return false;
        }
        let n_u16 = (buf_bytes as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n_u16]);
        let build = s.trim_end_matches('\0').trim().parse::<u32>().unwrap_or(0);
        build >= 20348
    }
}

#[cfg(not(windows))]
pub fn is_process_loopback_supported() -> bool {
    false
}

/// Choose the best PID for `target_exe`, walking up from `foreground_pid`
/// to its matching process-tree root when present, else picking the root process.
pub(crate) fn select_target_pid<'a, I>(
    target_exe: &str,
    foreground_pid: Option<u32>,
    procs: I,
) -> Option<u32>
where
    I: IntoIterator<Item = (u32, Option<u32>, &'a str)>,
{
    let target = target_exe.trim();
    if target.is_empty() {
        return None;
    }
    let matches: Vec<(u32, Option<u32>)> = procs
        .into_iter()
        .filter(|(_, _, name)| crate::telemetry::exe_name_matches(name, target))
        .map(|(pid, parent, _)| (pid, parent))
        .collect();
    if matches.is_empty() {
        return None;
    }
    if let Some(fg) = foreground_pid
        && matches.iter().any(|(pid, _)| *pid == fg)
    {
        let mut visited = std::collections::HashSet::new();
        let mut cur = fg;
        while visited.insert(cur) {
            if let Some((_, Some(pp))) = matches.iter().find(|(pid, _)| *pid == cur)
                && matches.iter().any(|(pid, _)| *pid == *pp)
            {
                cur = *pp;
            } else {
                break;
            }
        }
        return Some(cur);
    }
    // For multi-process apps (e.g. Electron/Chromium), prefer the root process whose
    // parent is not another instance of `target_exe` so the tree flag covers children.
    if let Some(root_pid) = matches
        .iter()
        .filter(|(_, parent)| parent.is_none_or(|pp| !matches.iter().any(|(pid, _)| *pid == pp)))
        .map(|(pid, _)| *pid)
        .min()
    {
        return Some(root_pid);
    }
    matches.iter().map(|(pid, _)| *pid).min()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveLoopbackKind {
    None,
    FallbackAllDesktop,
    TargetProcess(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessLoopbackDecision {
    KeepCurrent,
    AttachProcess(u32),
    SwitchToFallbackAllDesktop,
    WaitSilent,
}

/// Pure state-transition decision for per-app WASAPI process loopback.
pub(crate) fn decide_process_loopback_step(
    mode: ProcessLoopbackMode,
    current: ActiveLoopbackKind,
    current_pid_alive: bool,
    resolved_pid: Option<u32>,
) -> ProcessLoopbackDecision {
    match current {
        ActiveLoopbackKind::TargetProcess(_pid) => {
            if current_pid_alive {
                ProcessLoopbackDecision::KeepCurrent
            } else if let Some(new_pid) = resolved_pid {
                ProcessLoopbackDecision::AttachProcess(new_pid)
            } else if mode == ProcessLoopbackMode::ExcludeTree {
                ProcessLoopbackDecision::SwitchToFallbackAllDesktop
            } else {
                ProcessLoopbackDecision::WaitSilent
            }
        }
        ActiveLoopbackKind::FallbackAllDesktop => {
            if let Some(new_pid) = resolved_pid {
                ProcessLoopbackDecision::AttachProcess(new_pid)
            } else {
                ProcessLoopbackDecision::KeepCurrent
            }
        }
        ActiveLoopbackKind::None => {
            if let Some(new_pid) = resolved_pid {
                ProcessLoopbackDecision::AttachProcess(new_pid)
            } else if mode == ProcessLoopbackMode::ExcludeTree {
                ProcessLoopbackDecision::SwitchToFallbackAllDesktop
            } else {
                ProcessLoopbackDecision::WaitSilent
            }
        }
    }
}

/// Unescape a literal executable name from a regex like `(?i)^Notepad\+\+\.exe$`.
fn unescape_exe_regex(regex: &str) -> String {
    let mut s = regex.trim();
    s = s.strip_prefix('^').unwrap_or(s);
    s = s.strip_suffix('$').unwrap_or(s);
    if s.starts_with("(?")
        && let Some(end) = s.find(')')
    {
        s = &s[end + 1..];
    }
    s = s.strip_prefix('^').unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            }
        } else {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// Resolve dynamic `@rule` / `@window` tokens for `desktop_target_exe`.
/// Returns an empty string if a token has no static target (caller may fall back to foreground exe).
pub fn resolve_dynamic_target_exe(
    raw: &str,
    active_rule_exe: Option<&str>,
    window_exe_regex: &str,
) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("@rule") {
        active_rule_exe
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string()
    } else if trimmed.eq_ignore_ascii_case("@window") {
        unescape_exe_regex(window_exe_regex)
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn resolve_rule_fallback_exe(
    fg_pid: Option<u32>,
    self_pid: u32,
    fg_exe: Option<String>,
    self_exe: Option<&str>,
) -> String {
    if fg_pid == Some(self_pid) {
        return String::new();
    }
    let Some(exe) = fg_exe
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return String::new();
    };
    if let Some(me) = self_exe.map(str::trim).filter(|s| !s.is_empty())
        && crate::telemetry::exe_name_matches(&exe, me)
    {
        return String::new();
    }
    exe
}

/// Build the `WasapiRole::DesktopLoopback` configuration from `AudioConfig`,
/// resolving dynamic `@rule` / `@window` targets when present.
pub fn desktop_loopback_role_for(
    audio: &crate::config::AudioConfig,
    capture: &crate::config::CaptureConfig,
    active_rule_exe: Option<&str>,
) -> (WasapiRole, Option<&'static str>) {
    let dev = audio.desktop_device.trim();
    let device_name = if dev.is_empty()
        || dev.eq_ignore_ascii_case("default")
        || dev.eq_ignore_ascii_case("(windows default)")
    {
        None
    } else {
        Some(dev.to_string())
    };
    let pmode = match audio.desktop_mode {
        crate::config::DesktopAudioMode::AllDesktop => None,
        crate::config::DesktopAudioMode::IncludeProcess => Some(ProcessLoopbackMode::IncludeTree),
        crate::config::DesktopAudioMode::ExcludeProcess => Some(ProcessLoopbackMode::ExcludeTree),
    };
    let target_exe = if pmode.is_some() {
        let mut exe = resolve_dynamic_target_exe(
            &audio.desktop_target_exe,
            active_rule_exe,
            &capture.window_exe,
        );
        if exe.is_empty()
            && audio
                .desktop_target_exe
                .trim()
                .eq_ignore_ascii_case("@rule")
        {
            let self_exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string));
            exe = resolve_rule_fallback_exe(
                crate::windows_enum::foreground_process_pid(),
                std::process::id(),
                crate::windows_enum::foreground_process_exe(),
                self_exe.as_deref(),
            );
        }
        exe
    } else {
        String::new()
    };
    if let Some(mode) = pmode
        && !target_exe.is_empty()
    {
        if !is_process_loopback_supported() {
            return (
                WasapiRole::DesktopLoopback {
                    device_name,
                    gain_db: audio.desktop_gain_db,
                    process_mode: None,
                    process_exe: None,
                },
                Some(
                    "Per-app WASAPI loopback requires Windows 10 20348+ / Windows 11 — falling back to All Desktop",
                ),
            );
        }
        let pid = 0;
        return (
            WasapiRole::DesktopLoopback {
                device_name,
                gain_db: audio.desktop_gain_db,
                process_mode: Some((mode, pid)),
                process_exe: Some(target_exe),
            },
            None,
        );
    }
    let fallback_warn = if pmode.is_some() {
        Some("Per-app WASAPI loopback target could not be resolved — falling back to All Desktop")
    } else {
        None
    };
    (
        WasapiRole::DesktopLoopback {
            device_name,
            gain_db: audio.desktop_gain_db,
            process_mode: None,
            process_exe: None,
        },
        fallback_warn,
    )
}

/// Build the `WasapiRole::DesktopLoopback` configuration from `AudioConfig`,
/// returning an optional fallback warning when running on older Windows builds.
#[allow(dead_code)]
pub fn desktop_loopback_role(
    audio: &crate::config::AudioConfig,
) -> (WasapiRole, Option<&'static str>) {
    desktop_loopback_role_for(audio, &crate::config::CaptureConfig::default(), None)
}

/// Resolve `target_exe` to the best matching live PID reusing `sys`.
pub(crate) fn resolve_target_pid_with_sys(
    sys: &mut sysinfo::System,
    target_exe: &str,
) -> Option<u32> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
    if target_exe.trim().is_empty() {
        return None;
    }
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let fg = crate::windows_enum::foreground_window_pid();
    let entries: Vec<(u32, Option<u32>, String)> = sys
        .processes()
        .iter()
        .map(|(pid, proc_)| {
            (
                pid.as_u32(),
                proc_.parent().map(|p| p.as_u32()),
                proc_.name().to_string_lossy().into_owned(),
            )
        })
        .collect();
    select_target_pid(
        target_exe,
        fg,
        entries
            .iter()
            .map(|(pid, pp, name)| (*pid, *pp, name.as_str())),
    )
}

/// Resolve `target_exe` to the best matching live PID via `sysinfo`.
#[allow(dead_code)]
pub fn resolve_target_pid(target_exe: &str) -> Option<u32> {
    let mut sys = sysinfo::System::new().ok()?;
    resolve_target_pid_with_sys(&mut sys, target_exe)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioPipeStats {
    pub silence_frames: u64,
    pub write_retries: u64,
    pub reconnects: u64,
}

pub struct WasapiPipe {
    pub input_url: String,
    peak_bits: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    gain_db_bits: Arc<AtomicU32>,
    gate_db_bits: Arc<AtomicU32>,
    silence_frames: Arc<std::sync::atomic::AtomicU64>,
    write_retries: Arc<std::sync::atomic::AtomicU64>,
    reconnects: Arc<std::sync::atomic::AtomicU64>,
    last_error: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WasapiPipe {
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stats(&self) -> AudioPipeStats {
        AudioPipeStats {
            silence_frames: self.silence_frames.load(Ordering::Relaxed),
            write_retries: self.write_retries.load(Ordering::Relaxed),
            reconnects: self.reconnects.load(Ordering::Relaxed),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }

    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_gain_db(&self, db: f32) {
        if !db.is_finite() {
            return;
        }
        self.gain_db_bits
            .store(db.clamp(-24.0, 24.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_gate_db(&self, db: f32) {
        if !db.is_finite() {
            return;
        }
        self.gate_db_bits
            .store(db.clamp(-80.0, -10.0).to_bits(), Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn for_test(muted: bool, gain_db: f32, gate_db: f32) -> Self {
        Self {
            input_url: String::new(),
            peak_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            muted: Arc::new(AtomicBool::new(muted)),
            gain_db_bits: Arc::new(AtomicU32::new(gain_db.to_bits())),
            gate_db_bits: Arc::new(AtomicU32::new(gate_db.to_bits())),
            silence_frames: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            write_retries: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            reconnects: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_error: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            handle: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_live_test(muted: bool, gain_db: f32, gate_db: f32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_ref = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !stop_ref.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
        });
        Self {
            input_url: String::new(),
            peak_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            muted: Arc::new(AtomicBool::new(muted)),
            gain_db_bits: Arc::new(AtomicU32::new(gain_db.to_bits())),
            gate_db_bits: Arc::new(AtomicU32::new(gate_db.to_bits())),
            silence_frames: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            write_retries: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            reconnects: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_error: Arc::new(Mutex::new(None)),
            stop,
            handle: Some(handle),
        }
    }

    #[cfg(test)]
    pub(crate) fn gain_db(&self) -> f32 {
        f32::from_bits(self.gain_db_bits.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn gate_db(&self) -> f32 {
        f32::from_bits(self.gate_db_bits.load(Ordering::Relaxed))
    }

    /// Read the peak amplitude since the last call and decay it so transients
    /// are never missed between UI repaints.
    pub fn take_peak_db(&self) -> f32 {
        let mut cur = self.peak_bits.load(Ordering::Relaxed);
        loop {
            let amp = f32::from_bits(cur);
            let decayed = (amp * 0.5).to_bits();
            match self.peak_bits.compare_exchange_weak(
                cur,
                decayed,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return if amp <= 1e-3 {
                        -60.0
                    } else {
                        (20.0 * amp.log10()).clamp(-60.0, 0.0)
                    };
                }
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn take_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|mut g| g.take())
    }

    pub fn set_initial_warning(&self, msg: String) {
        if let Ok(mut g) = self.last_error.lock()
            && g.is_none()
        {
            *g = Some(msg);
        }
    }

    /// Start a loopback-only TCP audio stream + WASAPI thread that sends
    /// 48 kHz stereo `f32le` PCM to FFmpeg.
    #[cfg(windows)]
    pub fn start_role(
        role: WasapiRole,
        aec_ref: Option<Arc<crate::aec::AecReference>>,
    ) -> Result<Self, String> {
        Self::start_role_with_epoch(role, aec_ref, Instant::now())
    }

    /// Same as `start_role`, anchored to a shared monotonic `session_start` instant
    /// so paired desktop/mic pipes pace initial silence against the same clock.
    #[cfg(windows)]
    pub fn start_role_with_epoch(
        role: WasapiRole,
        aec_ref: Option<Arc<crate::aec::AecReference>>,
        session_start: Instant,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("failed to bind audio socket: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("failed to read local_addr: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;

        Self::spawn_role_inner(role, Some((listener, addr.port())), aec_ref, session_start)
    }

    /// Start a lightweight monitor-only WASAPI thread that updates live peak levels
    /// without binding a TCP socket or emitting PCM to FFmpeg.
    #[cfg(windows)]
    pub fn start_monitor(role: WasapiRole) -> Result<Self, String> {
        Self::spawn_role_inner(role, None, None, Instant::now())
    }

    /// Start a monitor-only WASAPI thread with an optional AEC reference sink/source.
    #[cfg(windows)]
    pub fn start_monitor_with_aec(
        role: WasapiRole,
        aec_ref: Option<Arc<crate::aec::AecReference>>,
    ) -> Result<Self, String> {
        Self::spawn_role_inner(role, None, aec_ref, Instant::now())
    }

    #[cfg(windows)]
    fn spawn_role_inner(
        role: WasapiRole,
        tcp: Option<(TcpListener, u16)>,
        aec_ref: Option<Arc<crate::aec::AecReference>>,
        session_start: Instant,
    ) -> Result<Self, String> {
        let (init_muted, init_gain, init_gate) = match &role {
            WasapiRole::DesktopLoopback { gain_db, .. } => (
                false,
                if gain_db.is_finite() {
                    gain_db.clamp(-24.0, 24.0)
                } else {
                    0.0
                },
                -80.0f32,
            ),
            WasapiRole::Microphone {
                muted,
                gain_db,
                gate_db,
                ..
            } => (
                *muted,
                if gain_db.is_finite() {
                    gain_db.clamp(-24.0, 24.0)
                } else {
                    0.0
                },
                if gate_db.is_finite() {
                    gate_db.clamp(-80.0, -10.0)
                } else {
                    -80.0
                },
            ),
        };

        let input_url = tcp
            .as_ref()
            .map(|(_, port)| format!("tcp://127.0.0.1:{port}"))
            .unwrap_or_default();
        let listener = tcp.map(|(l, _)| l);
        let peak_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let peak_ref = Arc::clone(&peak_bits);
        let muted = Arc::new(AtomicBool::new(init_muted));
        let muted_ref = Arc::clone(&muted);
        let gain_db_bits = Arc::new(AtomicU32::new(init_gain.to_bits()));
        let gain_ref = Arc::clone(&gain_db_bits);
        let gate_db_bits = Arc::new(AtomicU32::new(init_gate.to_bits()));
        let gate_ref = Arc::clone(&gate_db_bits);
        let silence_frames = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let silence_ref = Arc::clone(&silence_frames);
        let write_retries = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let retries_ref = Arc::clone(&write_retries);
        let reconnects = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let reconnects_ref = Arc::clone(&reconnects);
        let last_error = Arc::new(Mutex::new(None));
        let err_ref = Arc::clone(&last_error);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_ref = Arc::clone(&stop);
        let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        let handle = thread::spawn(move || {
            let _ = wasapi::initialize_mta();
            let mut proc_sys = if matches!(
                role,
                WasapiRole::DesktopLoopback {
                    process_mode: Some(_),
                    ..
                }
            ) {
                sysinfo::System::new().ok()
            } else {
                None
            };
            let mut initial_proc_err: Option<(u32, String)> = None;
            let (active, loopback_kind) = match &role {
                WasapiRole::DesktopLoopback {
                    device_name,
                    process_mode: Some((mode, pid)),
                    process_exe,
                    ..
                } => {
                    let initial_pid = if *pid > 0 {
                        Some(*pid)
                    } else if let (Some(sys), Some(exe)) =
                        (proc_sys.as_mut(), process_exe.as_deref())
                    {
                        resolve_target_pid_with_sys(sys, exe)
                    } else {
                        None
                    };
                    let opened_target = if let Some(p) = initial_pid {
                        match open_process_loopback_device(p, *mode) {
                            Ok(dev) => Some((dev, p)),
                            Err(e) => {
                                record_proc_loopback_error(
                                    p,
                                    process_exe.as_deref(),
                                    &e,
                                    &mut initial_proc_err,
                                    &err_ref,
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };
                    if let Some((dev, p)) = opened_target {
                        let _ = init_tx.send(Ok(()));
                        (Some(dev), ActiveLoopbackKind::TargetProcess(p))
                    } else if *mode == ProcessLoopbackMode::ExcludeTree {
                        if let Ok(dev) =
                            open_fallback_hardware_desktop_loopback(device_name.as_deref())
                        {
                            let _ = init_tx.send(Ok(()));
                            (Some(dev), ActiveLoopbackKind::FallbackAllDesktop)
                        } else {
                            let _ = init_tx.send(Ok(()));
                            (None, ActiveLoopbackKind::None)
                        }
                    } else {
                        let _ = init_tx.send(Ok(()));
                        (None, ActiveLoopbackKind::None)
                    }
                }
                _ => match open_wasapi_device(&role) {
                    Ok(dev) => {
                        let _ = init_tx.send(Ok(()));
                        (Some(dev), ActiveLoopbackKind::None)
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                },
            };

            let res = if let Some(listener) = listener {
                let mut stream = loop {
                    if stop_ref.load(Ordering::SeqCst) {
                        return;
                    }
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(e) => {
                            if let Ok(mut g) = err_ref.lock() {
                                *g = Some(format!("audio socket accept error: {e}"));
                            }
                            return;
                        }
                    }
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                let _ = stream.set_nodelay(true);
                stream_wasapi_to_writer(
                    Some(&mut stream),
                    &stop_ref,
                    &peak_ref,
                    &muted_ref,
                    &gain_ref,
                    &gate_ref,
                    &silence_ref,
                    &retries_ref,
                    &reconnects_ref,
                    &err_ref,
                    &role,
                    active,
                    loopback_kind,
                    proc_sys,
                    initial_proc_err,
                    aec_ref,
                    session_start,
                )
            } else {
                stream_wasapi_to_writer::<std::io::Sink>(
                    None,
                    &stop_ref,
                    &peak_ref,
                    &muted_ref,
                    &gain_ref,
                    &gate_ref,
                    &silence_ref,
                    &retries_ref,
                    &reconnects_ref,
                    &err_ref,
                    &role,
                    active,
                    loopback_kind,
                    proc_sys,
                    initial_proc_err,
                    aec_ref,
                    session_start,
                )
            };

            if let Err(e) = res
                && !stop_ref.load(Ordering::SeqCst)
                && let Ok(mut g) = err_ref.lock()
            {
                *g = Some(format!("wasapi audio error: {e}"));
            }
        });

        match init_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => {
                let _ = handle.join();
                return Err("wasapi initialization thread exited unexpectedly".into());
            }
        }

        Ok(Self {
            input_url,
            peak_bits,
            muted,
            gain_db_bits,
            gate_db_bits,
            silence_frames,
            write_retries,
            reconnects,
            last_error,
            stop,
            handle: Some(handle),
        })
    }

    #[cfg(not(windows))]
    pub fn start_role(
        _role: WasapiRole,
        _aec_ref: Option<Arc<crate::aec::AecReference>>,
    ) -> Result<Self, String> {
        Err("WASAPI audio is only supported on Windows".into())
    }

    #[cfg(not(windows))]
    pub fn start_role_with_epoch(
        _role: WasapiRole,
        _aec_ref: Option<Arc<crate::aec::AecReference>>,
        _session_start: Instant,
    ) -> Result<Self, String> {
        Err("WASAPI audio is only supported on Windows".into())
    }

    #[cfg(not(windows))]
    pub fn start_monitor(_role: WasapiRole) -> Result<Self, String> {
        Err("WASAPI audio is only supported on Windows".into())
    }

    #[cfg(not(windows))]
    pub fn start_monitor_with_aec(
        _role: WasapiRole,
        _aec_ref: Option<Arc<crate::aec::AecReference>>,
    ) -> Result<Self, String> {
        Err("WASAPI audio is only supported on Windows".into())
    }
}

impl Drop for WasapiPipe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// List active Windows playback (render) device names.
#[cfg(windows)]
pub fn list_playback_devices() -> Vec<String> {
    list_devices_for_direction(wasapi::Direction::Render)
}

/// List active Windows capture (microphone) device names.
#[cfg(windows)]
pub fn list_capture_devices() -> Vec<String> {
    list_devices_for_direction(wasapi::Direction::Capture)
}

#[cfg(windows)]
fn list_devices_for_direction(dir: wasapi::Direction) -> Vec<String> {
    let _ = wasapi::initialize_mta();
    let Ok(enumerator) = wasapi::DeviceEnumerator::new() else {
        return Vec::new();
    };
    let Ok(col) = enumerator.get_device_collection(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let count = col.get_nbr_devices().unwrap_or(0);
    for i in 0..count {
        if let Ok(dev) = col.get_device_at_index(i)
            && let Ok(name) = dev.get_friendlyname()
            && !name.trim().is_empty()
        {
            names.push(name);
        }
    }
    names
}

#[cfg(not(windows))]
pub fn list_playback_devices() -> Vec<String> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn list_capture_devices() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
fn update_peak_max(peak_bits: &AtomicU32, amp: f32) {
    if !amp.is_finite() {
        return;
    }
    let mut cur = peak_bits.load(Ordering::Relaxed);
    loop {
        let cur_amp = f32::from_bits(cur);
        if amp <= cur_amp {
            break;
        }
        match peak_bits.compare_exchange_weak(
            cur,
            amp.to_bits(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

#[cfg(windows)]
struct ActiveWasapi {
    audio_client: wasapi::AudioClient,
    capture_client: wasapi::AudioCaptureClient,
    channels: u16,
    device_id: Option<String>,
}

#[cfg(windows)]
fn default_device_id(dir: wasapi::Direction) -> Option<String> {
    let enumerator = wasapi::DeviceEnumerator::new().ok()?;
    let dev = enumerator.get_default_device(dir).ok()?;
    dev.get_id().ok()
}

#[cfg(windows)]
fn open_wasapi_device(role: &WasapiRole) -> Result<ActiveWasapi, String> {
    use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

    let (dir, target_name) = match role {
        WasapiRole::DesktopLoopback { device_name, .. } => {
            (Direction::Render, device_name.as_deref())
        }
        WasapiRole::Microphone { device_name, .. } => (Direction::Capture, device_name.as_deref()),
    };

    let enumerator = DeviceEnumerator::new().map_err(|e| format!("DeviceEnumerator: {e}"))?;
    let device = if let Some(wanted) = target_name.map(str::trim).filter(|s| {
        !s.is_empty()
            && !s.eq_ignore_ascii_case("default")
            && !s.eq_ignore_ascii_case("(windows default)")
    }) {
        let mut chosen = None;
        if let Ok(col) = enumerator.get_device_collection(dir) {
            let count = col.get_nbr_devices().unwrap_or(0);
            let wanted_lower = wanted.to_ascii_lowercase();
            // Exact case-insensitive match first, then prefix fallback for truncated DirectShow names.
            let mut prefix_match = None;
            for i in 0..count {
                if let Ok(dev) = col.get_device_at_index(i)
                    && let Ok(fname) = dev.get_friendlyname()
                {
                    let fl = fname.to_ascii_lowercase();
                    if fl == wanted_lower {
                        chosen = Some(dev);
                        break;
                    }
                    if prefix_match.is_none() && fl.starts_with(&wanted_lower) {
                        prefix_match = Some(dev);
                    }
                }
            }
            if chosen.is_none() {
                chosen = prefix_match;
            }
        }
        chosen.ok_or_else(|| format!("audio device '{wanted}' not found"))?
    } else {
        enumerator
            .get_default_device(dir)
            .map_err(|e| format!("get_default_device: {e}"))?
    };

    let device_id = device.get_id().ok();
    let mut audio_client = device
        .get_iaudioclient()
        .map_err(|e| format!("get_iaudioclient: {e}"))?;

    let desired_stereo = WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None);
    let (_def_time, min_time) = audio_client
        .get_device_period()
        .map_err(|e| format!("get_device_period: {e}"))?;
    let buffer_hns = min_time.max(200_000);
    let mode = StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: buffer_hns,
    };
    let mut channels = 2u16;
    if let Err(e) = audio_client.initialize_client(&desired_stereo, Direction::Capture, mode, None)
    {
        if matches!(role, WasapiRole::Microphone { .. }) {
            let mut retry_client = device
                .get_iaudioclient()
                .map_err(|e2| format!("get_iaudioclient (mono retry): {e2}"))?;
            let desired_mono = WaveFormat::new(32, 32, SampleType::Float, 48000, 1, None);
            let mono_mode = StreamMode::PollingShared {
                autoconvert: true,
                buffer_duration_hns: buffer_hns,
            };
            retry_client
                .initialize_client(&desired_mono, Direction::Capture, mono_mode, None)
                .map_err(|e2| format!("initialize_client (stereo: {e}; mono: {e2})"))?;
            audio_client = retry_client;
            channels = 1;
        } else {
            return Err(format!("initialize_client: {e}"));
        }
    }

    let capture_client = audio_client
        .get_audiocaptureclient()
        .map_err(|e| format!("get_audiocaptureclient: {e}"))?;

    Ok(ActiveWasapi {
        audio_client,
        capture_client,
        channels,
        device_id,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SilenceAction {
    Reset,
    Emit(usize),
    Wait,
}

fn plan_silence_pacing(elapsed: Duration, gap_silence_frames: u64) -> SilenceAction {
    let target_gap_frames = (elapsed.as_secs_f64() * 48_000.0) as u64;
    let behind = target_gap_frames.saturating_sub(gap_silence_frames);
    if behind > 48_000 {
        SilenceAction::Reset
    } else if elapsed >= Duration::from_millis(40) && behind >= 1920 {
        SilenceAction::Emit(behind.min(9_600) as usize)
    } else {
        SilenceAction::Wait
    }
}

#[cfg(windows)]
fn open_fallback_hardware_desktop_loopback(
    device_name: Option<&str>,
) -> Result<ActiveWasapi, String> {
    let build_role = |dev_name: Option<String>| WasapiRole::DesktopLoopback {
        device_name: dev_name,
        gain_db: 0.0,
        process_mode: None,
        process_exe: None,
    };
    if let Some(name) = device_name
        && let Ok(dev) = open_wasapi_device(&build_role(Some(name.to_string())))
    {
        return Ok(dev);
    }
    open_wasapi_device(&build_role(None))
}

#[cfg(windows)]
fn record_proc_loopback_error(
    pid: u32,
    exe_opt: Option<&str>,
    err: &str,
    last_proc_open_err: &mut Option<(u32, String)>,
    last_error: &Mutex<Option<String>>,
) {
    let exe = exe_opt.filter(|s| !s.is_empty()).unwrap_or("target");
    let msg = format!("process loopback for {exe} (PID {pid}) failed: {err}");
    if last_proc_open_err
        .as_ref()
        .is_none_or(|(prev_pid, prev_msg)| *prev_pid != pid || prev_msg != &msg)
    {
        if let Ok(mut g) = last_error.lock() {
            *g = Some(msg.clone());
        }
        *last_proc_open_err = Some((pid, msg));
    }
}

#[cfg(windows)]
fn open_process_loopback_device(
    pid: u32,
    mode: ProcessLoopbackMode,
) -> Result<ActiveWasapi, String> {
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};

    let include_tree = matches!(mode, ProcessLoopbackMode::IncludeTree);
    let mut audio_client = AudioClient::new_application_loopback_client(pid, include_tree)
        .map_err(|e| format!("new_application_loopback_client({pid}): {e}"))?;

    let desired_stereo = WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None);
    // Do NOT call get_device_period() on process loopback virtual clients (returns E_NOTIMPL).
    let stream_mode = StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: 200_000,
    };
    audio_client
        .initialize_client(&desired_stereo, Direction::Capture, stream_mode, None)
        .map_err(|e| format!("initialize process loopback: {e}"))?;

    let capture_client = audio_client
        .get_audiocaptureclient()
        .map_err(|e| format!("get_audiocaptureclient: {e}"))?;

    Ok(ActiveWasapi {
        audio_client,
        capture_client,
        channels: 2,
        device_id: None,
    })
}

#[cfg(windows)]
fn is_pid_running(
    sys_opt: &mut Option<sysinfo::System>,
    pid: u32,
    expected_exe: Option<&str>,
) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate};
    let Some(sys) = sys_opt.as_mut() else {
        return true;
    };
    let p = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[p]),
        true,
        ProcessRefreshKind::nothing(),
    );
    sys.process(p).is_some_and(|proc_| {
        expected_exe.is_none_or(|exe| {
            crate::telemetry::exe_name_matches(&proc_.name().to_string_lossy(), exe)
        })
    })
}

#[cfg(windows)]
fn open_started_fallback_all_desktop(device_name: Option<&str>) -> Option<ActiveWasapi> {
    let fb_dev = open_fallback_hardware_desktop_loopback(device_name).ok()?;
    fb_dev.audio_client.start_stream().ok()?;
    Some(fb_dev)
}

#[cfg(windows)]
fn reset_loopback_stream_state(
    queue: &mut VecDeque<u8>,
    last_audio_at: &mut Instant,
    gap_silence_frames: &mut u64,
    l_env: &mut f32,
    r_env: &mut f32,
    aec_ref: &Option<Arc<crate::aec::AecReference>>,
) {
    queue.clear();
    *last_audio_at = Instant::now();
    *gap_silence_frames = 0;
    *l_env = 0.0;
    *r_env = 0.0;
    if let Some(ref_buf) = aec_ref {
        ref_buf.clear();
    }
}

#[allow(clippy::too_many_arguments)]
fn process_mic_gain_gate_mute(
    chunk: &mut [u8],
    gain_lin: f32,
    gate_active: bool,
    gate_thresh: f32,
    target_mute: f32,
    gate_env: &mut f32,
    gate_hold_samples: &mut u32,
    mute_env: &mut f32,
) -> f32 {
    const MUTE_STEP: f32 = 1.0 / 240.0; // 5 ms at 48 kHz
    const GATE_ATTACK: f32 = 1.0 / 240.0; // 5 ms
    const GATE_RELEASE: f32 = 1.0 / 5760.0; // 120 ms
    const GATE_HOLD: u32 = 5760; // 120 ms hold at 48 kHz

    let mut max_amp: f32 = 0.0;
    for frame in chunk.as_chunks_mut::<8>().0 {
        let l_raw = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
        let r_raw = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
        let mut l = if l_raw.is_finite() { l_raw } else { 0.0 };
        let mut r = if r_raw.is_finite() { r_raw } else { 0.0 };
        l *= gain_lin;
        r *= gain_lin;

        let amp = l.abs().max(r.abs());
        if gate_active {
            if amp >= gate_thresh {
                *gate_hold_samples = GATE_HOLD;
                *gate_env = (*gate_env + GATE_ATTACK).min(1.0);
            } else if *gate_hold_samples > 0 {
                *gate_env = (*gate_env + GATE_ATTACK).min(1.0);
                *gate_hold_samples -= 1;
            } else {
                *gate_env = (*gate_env - GATE_RELEASE).max(0.0);
            }
        } else {
            *gate_hold_samples = 0;
            *gate_env = 1.0;
        }

        if (*mute_env - target_mute).abs() > MUTE_STEP {
            if target_mute > *mute_env {
                *mute_env += MUTE_STEP;
            } else {
                *mute_env -= MUTE_STEP;
            }
        } else {
            *mute_env = target_mute;
        }

        let scale = *gate_env * *mute_env;
        l = (l * scale).clamp(-1.0, 1.0);
        r = (r * scale).clamp(-1.0, 1.0);
        let out_amp = l.abs().max(r.abs());
        if out_amp > max_amp {
            max_amp = out_amp;
        }
        frame[0..4].copy_from_slice(&l.to_le_bytes());
        frame[4..8].copy_from_slice(&r.to_le_bytes());
    }
    max_amp
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn stream_wasapi_to_writer<W: Write>(
    mut writer: Option<&mut W>,
    stop: &AtomicBool,
    peak_bits: &AtomicU32,
    muted: &AtomicBool,
    gain_db_bits: &AtomicU32,
    gate_db_bits: &AtomicU32,
    silence_frames: &std::sync::atomic::AtomicU64,
    write_retries: &std::sync::atomic::AtomicU64,
    reconnects: &std::sync::atomic::AtomicU64,
    last_error: &Mutex<Option<String>>,
    role: &WasapiRole,
    mut active: Option<ActiveWasapi>,
    mut loopback_kind: ActiveLoopbackKind,
    mut proc_sys: Option<sysinfo::System>,
    mut last_proc_open_err: Option<(u32, String)>,
    aec_ref: Option<Arc<crate::aec::AecReference>>,
    session_start: Instant,
) -> Result<(), String> {
    let is_mic = matches!(role, WasapiRole::Microphone { .. });
    let desktop_device_name = match role {
        WasapiRole::DesktopLoopback { device_name, .. } => device_name.as_deref(),
        _ => None,
    };
    let process_loopback = match role {
        WasapiRole::DesktopLoopback {
            process_mode: Some((mode, _)),
            process_exe,
            ..
        } => Some((*mode, process_exe.clone())),
        _ => None,
    };
    let follow_default_dir = match role {
        WasapiRole::DesktopLoopback {
            device_name: None,
            process_mode: None,
            ..
        } => Some(wasapi::Direction::Render),
        WasapiRole::Microphone {
            device_name: None, ..
        } => Some(wasapi::Direction::Capture),
        _ => None,
    };
    let mono_downmix = matches!(role, WasapiRole::Microphone { mono: true, .. });
    let mut aec = if is_mic && aec_ref.is_some() {
        Some(crate::aec::PbfdafAec::new())
    } else {
        None
    };

    const OUT_BYTES_PER_FRAME: usize = 8; // 48 kHz stereo f32le over TCP
    const MAX_SILENCE_EMIT_FRAMES: usize = 9_600; // matches plan_silence_pacing cap
    if let Some(dev) = active.as_ref()
        && let Err(e) = dev.audio_client.start_stream()
    {
        if let Some((mode, ref target_exe_opt)) = process_loopback {
            if let ActiveLoopbackKind::TargetProcess(pid) = loopback_kind {
                record_proc_loopback_error(
                    pid,
                    target_exe_opt.as_deref(),
                    &format!("start_stream: {e}"),
                    &mut last_proc_open_err,
                    last_error,
                );
            }
            active = None;
            loopback_kind = ActiveLoopbackKind::None;
            if mode == ProcessLoopbackMode::ExcludeTree
                && let Ok(fb_dev) = open_fallback_hardware_desktop_loopback(desktop_device_name)
                && fb_dev.audio_client.start_stream().is_ok()
            {
                active = Some(fb_dev);
                loopback_kind = ActiveLoopbackKind::FallbackAllDesktop;
            }
        } else {
            return Err(format!("start_stream: {e}"));
        }
    }
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(48000 * OUT_BYTES_PER_FRAME);
    // Pre-allocated scratch buffers reused across iterations to avoid real-time heap churn.
    let mut raw_scratch: Vec<u8> = Vec::with_capacity(48000 * 4);
    let mut chunk_scratch: Vec<u8> = Vec::with_capacity(48000 * OUT_BYTES_PER_FRAME);
    let silence_buf: Vec<u8> = vec![0u8; MAX_SILENCE_EMIT_FRAMES * OUT_BYTES_PER_FRAME];
    let mut last_default_check = Instant::now();
    let mut last_proc_check = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut failed_pid_backoff: Option<(u32, Instant)> = last_proc_open_err
        .as_ref()
        .map(|(pid, _)| (*pid, Instant::now() + Duration::from_secs(10)));
    let mut last_audio_at = session_start;
    let mut gap_silence_frames: u64 = 0;

    // Smooth mute ramp (5 ms = 240 samples at 48 kHz) and live noise gate state.
    let mut mute_env: f32 = if muted.load(Ordering::Relaxed) {
        0.0
    } else {
        1.0
    };
    let mut gate_env: f32 = 1.0;
    let mut gate_hold_samples: u32 = 0;
    let mut l_env: f32 = 0.0;
    let mut r_env: f32 = 0.0;

    'outer: while !stop.load(Ordering::SeqCst) {
        if let Some((mode, ref target_exe_opt)) = process_loopback {
            if last_proc_check.elapsed() >= Duration::from_secs(1) {
                last_proc_check = Instant::now();
                let current_pid_alive = match loopback_kind {
                    ActiveLoopbackKind::TargetProcess(pid) => {
                        is_pid_running(&mut proc_sys, pid, target_exe_opt.as_deref())
                    }
                    _ => false,
                };
                let need_resolve = match loopback_kind {
                    ActiveLoopbackKind::TargetProcess(_) => !current_pid_alive,
                    ActiveLoopbackKind::FallbackAllDesktop | ActiveLoopbackKind::None => true,
                };
                let resolved_pid = if need_resolve
                    && let (Some(sys), Some(exe)) = (proc_sys.as_mut(), target_exe_opt.as_deref())
                {
                    resolve_target_pid_with_sys(sys, exe)
                } else {
                    None
                };

                match decide_process_loopback_step(
                    mode,
                    loopback_kind,
                    current_pid_alive,
                    resolved_pid,
                ) {
                    ProcessLoopbackDecision::KeepCurrent => {}
                    ProcessLoopbackDecision::AttachProcess(new_pid) => {
                        let in_backoff = matches!(
                            failed_pid_backoff,
                            Some((pid, until)) if pid == new_pid && Instant::now() < until
                        );
                        let mut need_dead_target_cleanup = false;
                        if !in_backoff {
                            let attach_res =
                                open_process_loopback_device(new_pid, mode).and_then(|d| {
                                    d.audio_client
                                        .start_stream()
                                        .map_err(|e| format!("start_stream: {e}"))?;
                                    Ok(d)
                                });
                            match attach_res {
                                Ok(new_dev) => {
                                    if let Some(old) = active.take() {
                                        let _ = old.audio_client.stop_stream();
                                    }
                                    active = Some(new_dev);
                                    loopback_kind = ActiveLoopbackKind::TargetProcess(new_pid);
                                    last_proc_open_err = None;
                                    failed_pid_backoff = None;
                                    queue.clear();
                                    last_audio_at = Instant::now();
                                    gap_silence_frames = 0;
                                    l_env = 0.0;
                                    r_env = 0.0;
                                    if let Some(ref_buf) = &aec_ref {
                                        ref_buf.clear();
                                    }
                                    if let (Some(exe), Ok(mut g)) =
                                        (target_exe_opt.as_deref(), last_error.lock())
                                    {
                                        *g = Some(format!(
                                            "attached audio loopback -> {exe} (PID {new_pid})"
                                        ));
                                    }
                                    continue 'outer;
                                }
                                Err(e) => {
                                    failed_pid_backoff =
                                        Some((new_pid, Instant::now() + Duration::from_secs(10)));
                                    record_proc_loopback_error(
                                        new_pid,
                                        target_exe_opt.as_deref(),
                                        &e,
                                        &mut last_proc_open_err,
                                        last_error,
                                    );
                                    need_dead_target_cleanup = true;
                                }
                            }
                        } else if matches!(loopback_kind, ActiveLoopbackKind::TargetProcess(_)) {
                            need_dead_target_cleanup = true;
                        }
                        if need_dead_target_cleanup {
                            let was_target =
                                matches!(loopback_kind, ActiveLoopbackKind::TargetProcess(_));
                            if was_target {
                                if let Some(old) = active.take() {
                                    let _ = old.audio_client.stop_stream();
                                }
                                loopback_kind = ActiveLoopbackKind::None;
                            }
                            if mode == ProcessLoopbackMode::ExcludeTree
                                && active.is_none()
                                && let Some(fb_dev) =
                                    open_started_fallback_all_desktop(desktop_device_name)
                            {
                                active = Some(fb_dev);
                                loopback_kind = ActiveLoopbackKind::FallbackAllDesktop;
                                reset_loopback_stream_state(
                                    &mut queue,
                                    &mut last_audio_at,
                                    &mut gap_silence_frames,
                                    &mut l_env,
                                    &mut r_env,
                                    &aec_ref,
                                );
                                continue 'outer;
                            }
                            if was_target {
                                reset_loopback_stream_state(
                                    &mut queue,
                                    &mut last_audio_at,
                                    &mut gap_silence_frames,
                                    &mut l_env,
                                    &mut r_env,
                                    &aec_ref,
                                );
                                peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                            }
                        }
                    }
                    ProcessLoopbackDecision::SwitchToFallbackAllDesktop => {
                        if let Some(old) = active.take() {
                            let _ = old.audio_client.stop_stream();
                        }
                        if let Some(fb_dev) = open_started_fallback_all_desktop(desktop_device_name)
                        {
                            active = Some(fb_dev);
                            loopback_kind = ActiveLoopbackKind::FallbackAllDesktop;
                            reset_loopback_stream_state(
                                &mut queue,
                                &mut last_audio_at,
                                &mut gap_silence_frames,
                                &mut l_env,
                                &mut r_env,
                                &aec_ref,
                            );
                            continue 'outer;
                        } else {
                            loopback_kind = ActiveLoopbackKind::None;
                            reset_loopback_stream_state(
                                &mut queue,
                                &mut last_audio_at,
                                &mut gap_silence_frames,
                                &mut l_env,
                                &mut r_env,
                                &aec_ref,
                            );
                            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                        }
                    }
                    ProcessLoopbackDecision::WaitSilent => {
                        let had_active =
                            active.is_some() || loopback_kind != ActiveLoopbackKind::None;
                        if let Some(old) = active.take() {
                            let _ = old.audio_client.stop_stream();
                        }
                        loopback_kind = ActiveLoopbackKind::None;
                        if had_active {
                            queue.clear();
                            l_env = 0.0;
                            r_env = 0.0;
                            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                            if let Some(ref_buf) = &aec_ref {
                                ref_buf.clear();
                            }
                        }
                    }
                }
            }

            if active.is_none() {
                if writer.is_some() || (!is_mic && aec_ref.is_some()) {
                    match plan_silence_pacing(last_audio_at.elapsed(), gap_silence_frames) {
                        SilenceAction::Reset => {
                            last_audio_at = Instant::now();
                            gap_silence_frames = 0;
                            thread::sleep(Duration::from_millis(10));
                        }
                        SilenceAction::Emit(emit_frames) => {
                            let frames = emit_frames.min(MAX_SILENCE_EMIT_FRAMES);
                            let silence = &silence_buf[..frames * OUT_BYTES_PER_FRAME];
                            if !is_mic && let Some(ref_buf) = &aec_ref {
                                ref_buf.push_stereo_f32le(silence);
                            }
                            if let Some(w) = writer.as_deref_mut()
                                && !write_chunk(w, silence, stop, write_retries, last_error)
                            {
                                break 'outer;
                            }
                            silence_frames.fetch_add(frames as u64, Ordering::Relaxed);
                            gap_silence_frames += frames as u64;
                        }
                        SilenceAction::Wait => {
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
                } else {
                    thread::sleep(Duration::from_millis(15));
                }
                continue 'outer;
            }
        }

        let effective_follow_dir = if loopback_kind == ActiveLoopbackKind::FallbackAllDesktop
            && desktop_device_name.is_none()
        {
            Some(wasapi::Direction::Render)
        } else {
            follow_default_dir
        };
        if let Some(dir) = effective_follow_dir
            && let Some(cur_dev) = active.as_ref()
            && last_default_check.elapsed() >= Duration::from_secs(1)
        {
            last_default_check = Instant::now();
            if let Some(new_id) = default_device_id(dir)
                && cur_dev
                    .device_id
                    .as_deref()
                    .is_some_and(|cur| cur != new_id.as_str())
            {
                let open_res = if loopback_kind == ActiveLoopbackKind::FallbackAllDesktop {
                    open_fallback_hardware_desktop_loopback(desktop_device_name)
                } else {
                    open_wasapi_device(role)
                };
                if let Ok(new_dev) = open_res
                    && new_dev.audio_client.start_stream().is_ok()
                {
                    let _ = cur_dev.audio_client.stop_stream();
                    active = Some(new_dev);
                    queue.clear();
                    last_audio_at = Instant::now();
                    gap_silence_frames = 0;
                    l_env = 0.0;
                    r_env = 0.0;
                    if is_mic {
                        if let Some(aec_inst) = &mut aec {
                            aec_inst.reset();
                        }
                    } else if let Some(ref_buf) = &aec_ref {
                        ref_buf.clear();
                    }
                    if let Ok(mut g) = last_error.lock() {
                        let label = if is_mic { "capture" } else { "playback" };
                        *g = Some(format!("default {label} device changed — switched"));
                    }
                }
            }
        }

        let Some(cur_dev) = active.as_ref() else {
            continue 'outer;
        };
        if let Err(e) = cur_dev.capture_client.read_from_device_to_deque(&mut queue) {
            if let Some(old) = active.take() {
                let _ = old.audio_client.stop_stream();
            }
            if let Some((mode, ref target_exe_opt)) = process_loopback {
                queue.clear();
                l_env = 0.0;
                r_env = 0.0;
                peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                if let Some(ref_buf) = &aec_ref {
                    ref_buf.clear();
                }
                let old_kind = loopback_kind;
                loopback_kind = ActiveLoopbackKind::None;
                if old_kind == ActiveLoopbackKind::FallbackAllDesktop {
                    if let Ok(mut g) = last_error.lock() {
                        *g = Some(format!("desktop audio device lost ({e}) — reconnecting..."));
                    }
                    // Back off for the 1 s poll interval (pacing silence via `active.is_none()`)
                    // instead of spinning tightly on hardware open calls.
                    last_proc_check = Instant::now();
                    continue 'outer;
                }
                let resolved_pid = if matches!(old_kind, ActiveLoopbackKind::TargetProcess(_))
                    && let (Some(sys), Some(exe)) = (proc_sys.as_mut(), target_exe_opt.as_deref())
                {
                    resolve_target_pid_with_sys(sys, exe)
                } else {
                    None
                };
                match decide_process_loopback_step(mode, old_kind, false, resolved_pid) {
                    ProcessLoopbackDecision::AttachProcess(new_pid) => {
                        match open_process_loopback_device(new_pid, mode).and_then(|d| {
                            d.audio_client
                                .start_stream()
                                .map_err(|err| format!("start_stream: {err}"))?;
                            Ok(d)
                        }) {
                            Ok(new_dev) => {
                                active = Some(new_dev);
                                loopback_kind = ActiveLoopbackKind::TargetProcess(new_pid);
                                last_proc_open_err = None;
                                last_audio_at = Instant::now();
                                gap_silence_frames = 0;
                            }
                            Err(err) => {
                                failed_pid_backoff =
                                    Some((new_pid, Instant::now() + Duration::from_secs(10)));
                                record_proc_loopback_error(
                                    new_pid,
                                    target_exe_opt.as_deref(),
                                    &err,
                                    &mut last_proc_open_err,
                                    last_error,
                                );
                                if mode == ProcessLoopbackMode::ExcludeTree
                                    && let Some(fb_dev) =
                                        open_started_fallback_all_desktop(desktop_device_name)
                                {
                                    active = Some(fb_dev);
                                    loopback_kind = ActiveLoopbackKind::FallbackAllDesktop;
                                    last_audio_at = Instant::now();
                                    gap_silence_frames = 0;
                                }
                            }
                        }
                    }
                    ProcessLoopbackDecision::SwitchToFallbackAllDesktop => {
                        if let Some(fb_dev) = open_started_fallback_all_desktop(desktop_device_name)
                        {
                            active = Some(fb_dev);
                            loopback_kind = ActiveLoopbackKind::FallbackAllDesktop;
                            last_audio_at = Instant::now();
                            gap_silence_frames = 0;
                        }
                    }
                    _ => {}
                }
                last_proc_check = Instant::now();
                continue 'outer;
            }
            if let Ok(mut g) = last_error.lock() {
                *g = Some(format!("audio device lost ({e}) — reconnecting..."));
            }
            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            let retry_deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                if writer.is_some() || (!is_mic && aec_ref.is_some()) {
                    match plan_silence_pacing(last_audio_at.elapsed(), gap_silence_frames) {
                        SilenceAction::Reset => {
                            last_audio_at = Instant::now();
                            gap_silence_frames = 0;
                        }
                        SilenceAction::Emit(emit_frames) => {
                            let frames = emit_frames.min(MAX_SILENCE_EMIT_FRAMES);
                            let silence = &silence_buf[..frames * OUT_BYTES_PER_FRAME];
                            if !is_mic && let Some(ref_buf) = &aec_ref {
                                ref_buf.push_stereo_f32le(silence);
                            }
                            if let Some(w) = writer.as_deref_mut()
                                && !write_chunk(w, silence, stop, write_retries, last_error)
                            {
                                break 'outer;
                            }
                            silence_frames.fetch_add(frames as u64, Ordering::Relaxed);
                            gap_silence_frames += frames as u64;
                        }
                        SilenceAction::Wait => {}
                    }
                }

                if let Ok(new_dev) = open_wasapi_device(role)
                    && new_dev.audio_client.start_stream().is_ok()
                {
                    active = Some(new_dev);
                    queue.clear();
                    last_audio_at = Instant::now();
                    gap_silence_frames = 0;
                    l_env = 0.0;
                    r_env = 0.0;
                    reconnects.fetch_add(1, Ordering::Relaxed);
                    if is_mic {
                        if let Some(aec_inst) = &mut aec {
                            aec_inst.reset();
                        }
                    } else if let Some(ref_buf) = &aec_ref {
                        ref_buf.clear();
                    }
                    if let Ok(mut g) = last_error.lock() {
                        *g = Some("audio device reconnected".into());
                    }
                    continue 'outer;
                }
                if Instant::now() >= retry_deadline {
                    return Err(format!("audio capture read failed: {e}"));
                }
                for _ in 0..8 {
                    if stop.load(Ordering::SeqCst) {
                        break 'outer;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }

        if !queue.is_empty() {
            let channels = active.as_ref().map(|d| d.channels).unwrap_or(2);
            let in_frame_bytes = if channels == 1 { 4 } else { 8 };
            let usable = (queue.len() / in_frame_bytes) * in_frame_bytes;
            if usable == 0 {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            last_audio_at = Instant::now();
            gap_silence_frames = 0;
            chunk_scratch.clear();
            if channels == 1 {
                raw_scratch.clear();
                raw_scratch.extend(queue.drain(..usable));
                chunk_scratch.reserve(raw_scratch.len() * 2);
                for sample in raw_scratch.as_chunks::<4>().0 {
                    chunk_scratch.extend_from_slice(sample);
                    chunk_scratch.extend_from_slice(sample);
                }
            } else {
                chunk_scratch.extend(queue.drain(..usable));
            }
            let chunk = &mut chunk_scratch;
            let mut max_amp: f32 = 0.0;

            if is_mic {
                if mono_downmix {
                    const ENV_ALPHA: f32 = 1.0 / 2400.0; // ~50 ms smoothing at 48 kHz
                    for frame in chunk.as_chunks_mut::<8>().0 {
                        let l_raw = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                        let r_raw = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
                        let l = if l_raw.is_finite() { l_raw } else { 0.0 };
                        let r = if r_raw.is_finite() { r_raw } else { 0.0 };
                        l_env = l_env * (1.0 - ENV_ALPHA) + l.abs() * ENV_ALPHA;
                        r_env = r_env * (1.0 - ENV_ALPHA) + r.abs() * ENV_ALPHA;
                        // Sum single-channel interfaces cleanly without zero-crossing distortion.
                        let m = if r_env < 1e-5 && l_env > 1e-4 {
                            l
                        } else if l_env < 1e-5 && r_env > 1e-4 {
                            r
                        } else {
                            0.5 * (l + r)
                        };
                        let mb = m.to_le_bytes();
                        frame[0..4].copy_from_slice(&mb);
                        frame[4..8].copy_from_slice(&mb);
                    }
                } else {
                    for sample_bytes in chunk.as_chunks_mut::<4>().0 {
                        let s = f32::from_le_bytes([
                            sample_bytes[0],
                            sample_bytes[1],
                            sample_bytes[2],
                            sample_bytes[3],
                        ]);
                        if !s.is_finite() {
                            sample_bytes.copy_from_slice(&0.0f32.to_le_bytes());
                        }
                    }
                }
                if let (Some(ref_buf), Some(aec_inst)) = (&aec_ref, &mut aec) {
                    aec_inst.process_stereo_f32le(chunk, ref_buf);
                }

                let gain_db = f32::from_bits(gain_db_bits.load(Ordering::Relaxed));
                let gain_lin = if gain_db.is_finite() && gain_db.abs() > 0.05 {
                    10.0f32.powf(gain_db / 20.0)
                } else {
                    1.0
                };
                let gate_db = f32::from_bits(gate_db_bits.load(Ordering::Relaxed));
                let gate_active = gate_db.is_finite() && gate_db > -75.0;
                let gate_thresh = if gate_active {
                    10.0f32.powf(gate_db / 20.0)
                } else {
                    0.0
                };
                let is_muted = muted.load(Ordering::Relaxed);
                let target_mute = if is_muted { 0.0f32 } else { 1.0f32 };
                max_amp = process_mic_gain_gate_mute(
                    chunk,
                    gain_lin,
                    gate_active,
                    gate_thresh,
                    target_mute,
                    &mut gate_env,
                    &mut gate_hold_samples,
                    &mut mute_env,
                );
            } else {
                for sample_bytes in chunk.as_chunks_mut::<4>().0 {
                    let s = f32::from_le_bytes([
                        sample_bytes[0],
                        sample_bytes[1],
                        sample_bytes[2],
                        sample_bytes[3],
                    ]);
                    if !s.is_finite() {
                        sample_bytes.copy_from_slice(&0.0f32.to_le_bytes());
                    }
                }
                // Feed pre-gain desktop audio to AEC so recording volume never shifts echo reference.
                if let Some(ref_buf) = &aec_ref {
                    ref_buf.push_stereo_f32le(chunk);
                }
                let gain_db = f32::from_bits(gain_db_bits.load(Ordering::Relaxed));
                let gain_lin = if gain_db.is_finite() && gain_db.abs() > 0.05 {
                    10.0f32.powf(gain_db / 20.0)
                } else {
                    1.0
                };
                for sample_bytes in chunk.as_chunks_mut::<4>().0 {
                    let s_raw = f32::from_le_bytes([
                        sample_bytes[0],
                        sample_bytes[1],
                        sample_bytes[2],
                        sample_bytes[3],
                    ]);
                    let mut s = if s_raw.is_finite() { s_raw } else { 0.0 };
                    if (gain_lin - 1.0).abs() > 1e-4 {
                        s = (s * gain_lin).clamp(-1.0, 1.0);
                        sample_bytes.copy_from_slice(&s.to_le_bytes());
                    } else if !s_raw.is_finite() {
                        sample_bytes.copy_from_slice(&0.0f32.to_le_bytes());
                    }
                    let abs_s = s.abs();
                    if abs_s > max_amp {
                        max_amp = abs_s;
                    }
                }
            }

            update_peak_max(peak_bits, max_amp);
            if let Some(w) = writer.as_deref_mut()
                && !write_chunk(w, chunk, stop, write_retries, last_error)
            {
                break;
            }
        } else if writer.is_some() || (!is_mic && aec_ref.is_some()) {
            match plan_silence_pacing(last_audio_at.elapsed(), gap_silence_frames) {
                SilenceAction::Reset => {
                    last_audio_at = Instant::now();
                    gap_silence_frames = 0;
                    thread::sleep(Duration::from_millis(5));
                }
                SilenceAction::Emit(emit_frames) => {
                    let frames = emit_frames.min(MAX_SILENCE_EMIT_FRAMES);
                    let silence = &silence_buf[..frames * OUT_BYTES_PER_FRAME];
                    if !is_mic && let Some(ref_buf) = &aec_ref {
                        ref_buf.push_stereo_f32le(silence);
                    }
                    if let Some(w) = writer.as_deref_mut()
                        && !write_chunk(w, silence, stop, write_retries, last_error)
                    {
                        break;
                    }
                    silence_frames.fetch_add(frames as u64, Ordering::Relaxed);
                    gap_silence_frames += frames as u64;
                }
                SilenceAction::Wait => {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }

    if let Some(dev) = active {
        let _ = dev.audio_client.stop_stream();
    }
    Ok(())
}

#[cfg(any(windows, test))]
const MAX_WRITE_STALL_DURATION: Duration = Duration::from_secs(5);

#[cfg(any(windows, test))]
fn write_chunk_with_backoff<W: Write>(
    writer: &mut W,
    data: &[u8],
    stop: &AtomicBool,
    write_retries: &std::sync::atomic::AtomicU64,
    last_error: &Mutex<Option<String>>,
    max_stall: Duration,
) -> bool {
    let mut offset = 0;
    let mut stall_started: Option<Instant> = None;
    while offset < data.len() {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match writer.write(&data[offset..]) {
            Ok(0) => return false,
            Ok(n) => {
                offset += n;
                stall_started = None;
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {
                continue;
            }
            Err(ref e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                write_retries.fetch_add(1, Ordering::Relaxed);
                let started = *stall_started.get_or_insert_with(Instant::now);
                if started.elapsed() >= max_stall {
                    if !stop.load(Ordering::SeqCst)
                        && let Ok(mut g) = last_error.lock()
                    {
                        *g = Some("audio pipe write stalled (timed out)".into());
                    }
                    return false;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return false,
        }
    }
    true
}

#[cfg(windows)]
fn write_chunk<W: Write>(
    writer: &mut W,
    data: &[u8],
    stop: &AtomicBool,
    write_retries: &std::sync::atomic::AtomicU64,
    last_error: &Mutex<Option<String>>,
) -> bool {
    write_chunk_with_backoff(
        writer,
        data,
        stop,
        write_retries,
        last_error,
        MAX_WRITE_STALL_DURATION,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_pacing_uses_gap_elapsed_without_cumulative_drift() {
        assert_eq!(
            plan_silence_pacing(Duration::from_millis(30), 0),
            SilenceAction::Wait
        );
        assert_eq!(
            plan_silence_pacing(Duration::from_millis(50), 0),
            SilenceAction::Emit(2400)
        );
        // Once 2400 frames have been emitted for the 50 ms gap, no extra silence is needed yet.
        assert_eq!(
            plan_silence_pacing(Duration::from_millis(50), 2400),
            SilenceAction::Wait
        );
        // Large stall > 1 second resets the gap clock instead of dumping a huge burst.
        assert_eq!(
            plan_silence_pacing(Duration::from_millis(1200), 0),
            SilenceAction::Reset
        );
    }

    #[test]
    fn select_target_pid_walks_up_to_process_tree_root_and_guards_cycles() {
        let procs = [
            (100u32, Some(1u32), "explorer.exe"),
            (200u32, Some(100u32), "Discord.exe"), // browser/root process
            (201u32, Some(200u32), "Discord.exe"), // renderer child
            (202u32, Some(201u32), "Discord.exe"), // deeper grandchild
            (300u32, Some(100u32), "cs2.exe"),
        ];
        // Background app: must pick root PID 200 so process-tree capture covers 201 & 202.
        assert_eq!(
            select_target_pid("discord", Some(300), procs.iter().copied()),
            Some(200)
        );
        // Focused child renderer (201) must walk up to matching tree root (200).
        assert_eq!(
            select_target_pid("Discord.exe", Some(201), procs.iter().copied()),
            Some(200)
        );
        // Focused deeper grandchild (202) also walks up to root (200).
        assert_eq!(
            select_target_pid("Discord.exe", Some(202), procs.iter().copied()),
            Some(200)
        );
        // Malformed parent cycle among matching processes must terminate cleanly.
        let cyclic = [
            (400u32, Some(401u32), "Loop.exe"),
            (401u32, Some(400u32), "Loop.exe"),
        ];
        assert!(select_target_pid("Loop.exe", Some(401), cyclic.iter().copied()).is_some());
        assert_eq!(
            select_target_pid("nonexistent.exe", Some(300), procs.iter().copied()),
            None
        );
    }

    #[test]
    fn process_loopback_transitions_exclude_falls_back_to_all_desktop() {
        // ExcludeTree absent at start -> fall back to normal AllDesktop instead of silence.
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::ExcludeTree,
                ActiveLoopbackKind::None,
                false,
                None
            ),
            ProcessLoopbackDecision::SwitchToFallbackAllDesktop
        );
        // While streaming fallback AllDesktop, if excluded process stays absent -> keep streaming.
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::ExcludeTree,
                ActiveLoopbackKind::FallbackAllDesktop,
                false,
                None
            ),
            ProcessLoopbackDecision::KeepCurrent
        );
        // Excluded process launches -> hot-swap to ExcludeTree process loopback.
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::ExcludeTree,
                ActiveLoopbackKind::FallbackAllDesktop,
                false,
                Some(512)
            ),
            ProcessLoopbackDecision::AttachProcess(512)
        );
        // Excluded process exits -> immediately fall back to AllDesktop (no replacement running).
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::ExcludeTree,
                ActiveLoopbackKind::TargetProcess(512),
                false,
                None
            ),
            ProcessLoopbackDecision::SwitchToFallbackAllDesktop
        );

        // IncludeTree absent at start or exits -> WaitSilent.
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::IncludeTree,
                ActiveLoopbackKind::None,
                false,
                None
            ),
            ProcessLoopbackDecision::WaitSilent
        );
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::IncludeTree,
                ActiveLoopbackKind::TargetProcess(100),
                false,
                None
            ),
            ProcessLoopbackDecision::WaitSilent
        );
        // Launcher-stub handoff: old PID exits while replacement PID is already present -> immediate attach.
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::IncludeTree,
                ActiveLoopbackKind::TargetProcess(100),
                false,
                Some(200)
            ),
            ProcessLoopbackDecision::AttachProcess(200)
        );
    }

    #[test]
    fn resolve_dynamic_target_exe_handles_tokens_regex_and_literals() {
        assert_eq!(
            resolve_dynamic_target_exe("@rule", Some("cs2.exe"), r"(?i)^other\.exe$"),
            "cs2.exe"
        );
        assert_eq!(
            resolve_dynamic_target_exe("@RULE", None, r"(?i)^other\.exe$"),
            ""
        );
        assert_eq!(
            resolve_dynamic_target_exe("@window", Some("cs2.exe"), r"(?i)^Notepad\+\+\.exe$"),
            "Notepad++.exe"
        );
        assert_eq!(
            resolve_dynamic_target_exe("@Window", None, r"(?i)^game\.exe$"),
            "game.exe"
        );
        assert_eq!(
            resolve_dynamic_target_exe("@Window", None, r"^(?i)game\.exe$"),
            "game.exe"
        );
        assert_eq!(
            resolve_dynamic_target_exe("  Discord.exe ", Some("cs2.exe"), r"(?i)^game\.exe$"),
            "Discord.exe"
        );
    }

    #[test]
    fn target_process_exit_transitions_for_include_and_exclude_tree() {
        for mode in [
            ProcessLoopbackMode::IncludeTree,
            ProcessLoopbackMode::ExcludeTree,
        ] {
            assert_eq!(
                decide_process_loopback_step(
                    mode,
                    ActiveLoopbackKind::TargetProcess(100),
                    false,
                    Some(200),
                ),
                ProcessLoopbackDecision::AttachProcess(200)
            );
            assert_eq!(
                decide_process_loopback_step(
                    mode,
                    ActiveLoopbackKind::TargetProcess(100),
                    false,
                    Some(100),
                ),
                ProcessLoopbackDecision::AttachProcess(100)
            );
        }

        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::IncludeTree,
                ActiveLoopbackKind::TargetProcess(100),
                false,
                None,
            ),
            ProcessLoopbackDecision::WaitSilent
        );
        assert_eq!(
            decide_process_loopback_step(
                ProcessLoopbackMode::ExcludeTree,
                ActiveLoopbackKind::TargetProcess(100),
                false,
                None,
            ),
            ProcessLoopbackDecision::SwitchToFallbackAllDesktop
        );
    }

    #[test]
    fn mic_dsp_reports_post_gate_and_post_mute_peak_amp() {
        let mut chunk = Vec::with_capacity(16);
        for _ in 0..2 {
            chunk.extend_from_slice(&0.5f32.to_le_bytes());
            chunk.extend_from_slice(&0.5f32.to_le_bytes());
        }

        // Muted mic (mute_env = 0.0) must report 0.0 max_amp even when input is 0.5.
        let mut muted_buf = chunk.clone();
        let mut gate_env = 1.0;
        let mut gate_hold = 0;
        let mut mute_env = 0.0;
        let max_muted = process_mic_gain_gate_mute(
            &mut muted_buf,
            1.0,
            false,
            0.0,
            0.0,
            &mut gate_env,
            &mut gate_hold,
            &mut mute_env,
        );
        assert_eq!(max_muted, 0.0);

        // Closed gate below threshold (gate_env = 0.0) must report 0.0 max_amp.
        let mut gated_buf = chunk.clone();
        let mut gate_env_closed = 0.0;
        let mut gate_hold_closed = 0;
        let mut mute_env_open = 1.0;
        let max_gated = process_mic_gain_gate_mute(
            &mut gated_buf,
            1.0,
            true,
            0.9,
            1.0,
            &mut gate_env_closed,
            &mut gate_hold_closed,
            &mut mute_env_open,
        );
        assert_eq!(max_gated, 0.0);

        // Open gate & unmuted reports post-gain amplitude.
        let mut open_buf = chunk;
        let mut gate_env_open = 1.0;
        let mut gate_hold_open = 0;
        let mut mute_env_live = 1.0;
        let max_open = process_mic_gain_gate_mute(
            &mut open_buf,
            1.0,
            true,
            0.1,
            1.0,
            &mut gate_env_open,
            &mut gate_hold_open,
            &mut mute_env_live,
        );
        assert!((max_open - 0.5).abs() < 1e-6);
    }

    #[test]
    fn play_wav_blocking_returns_ok_when_cancelled() {
        let missing =
            std::env::temp_dir().join(format!("rec_missing_mic_check_{}.wav", std::process::id()));
        let cancel = AtomicBool::new(true);
        assert!(play_wav_blocking(&missing, &cancel).is_ok());
    }

    #[test]
    fn resolve_rule_fallback_exe_ignores_self_and_resolves_game() {
        assert_eq!(
            resolve_rule_fallback_exe(Some(42), 42, Some("game.exe".into()), Some("rec.exe")),
            ""
        );
        assert_eq!(
            resolve_rule_fallback_exe(Some(99), 42, Some("REC.EXE".into()), Some("rec.exe")),
            ""
        );
        assert_eq!(
            resolve_rule_fallback_exe(Some(99), 42, Some("cs2.exe".into()), Some("rec.exe")),
            "cs2.exe"
        );
    }

    #[test]
    fn noise_gate_ramps_attack_to_one_during_hold_after_transient() {
        let mut buf = Vec::with_capacity(480 * 8);
        // 1 loud transient frame (>= threshold 0.1), followed by 479 silent frames.
        buf.extend_from_slice(&0.5f32.to_le_bytes());
        buf.extend_from_slice(&0.5f32.to_le_bytes());
        for _ in 1..480 {
            buf.extend_from_slice(&0.0f32.to_le_bytes());
            buf.extend_from_slice(&0.0f32.to_le_bytes());
        }
        let mut gate_env = 0.0f32;
        let mut gate_hold = 0u32;
        let mut mute_env = 1.0f32;
        process_mic_gain_gate_mute(
            &mut buf,
            1.0,
            true,
            0.1,
            1.0,
            &mut gate_env,
            &mut gate_hold,
            &mut mute_env,
        );
        assert!(
            (gate_env - 1.0).abs() < 1e-6,
            "expected gate_env to finish attack to 1.0 during hold, got {gate_env}"
        );
        assert!(gate_hold > 0);
    }

    #[test]
    fn select_target_pid_picks_minimum_root_pid_regardless_of_order() {
        let a = [
            (300, Some(100), "game.exe"),
            (200, Some(1), "game.exe"),
            (100, Some(1), "game.exe"),
        ];
        let b = [
            (100, Some(1), "game.exe"),
            (300, Some(100), "game.exe"),
            (200, Some(1), "game.exe"),
        ];
        assert_eq!(select_target_pid("game.exe", None, a), Some(100));
        assert_eq!(select_target_pid("game.exe", None, b), Some(100));
    }

    #[test]
    fn desktop_loopback_role_for_warns_on_unresolved_dynamic_target() {
        let capture = crate::config::CaptureConfig::default();
        let audio_win = crate::config::AudioConfig {
            desktop_mode: crate::config::DesktopAudioMode::IncludeProcess,
            desktop_target_exe: "@window".into(),
            ..Default::default()
        };
        let (role, warn) = desktop_loopback_role_for(&audio_win, &capture, None);
        assert!(warn.is_some(), "expected fallback warning for @window");
        assert!(matches!(
            role,
            WasapiRole::DesktopLoopback {
                process_mode: None,
                ..
            }
        ));

        let audio_blank = crate::config::AudioConfig {
            desktop_mode: crate::config::DesktopAudioMode::ExcludeProcess,
            desktop_target_exe: "  ".into(),
            ..Default::default()
        };
        let (_role2, warn2) = desktop_loopback_role_for(&audio_blank, &capture, None);
        assert!(
            warn2.is_some(),
            "expected fallback warning for blank target"
        );
    }

    #[test]
    fn write_chunk_with_backoff_times_out_and_sets_error() {
        struct AlwaysWouldBlock;
        impl Write for AlwaysWouldBlock {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "buffer full",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let stop = AtomicBool::new(false);
        let retries = std::sync::atomic::AtomicU64::new(0);
        let err = Mutex::new(None);
        let mut writer = AlwaysWouldBlock;
        let ok = write_chunk_with_backoff(
            &mut writer,
            &[0u8; 64],
            &stop,
            &retries,
            &err,
            Duration::from_millis(25),
        );
        assert!(!ok, "expected stalled write to bail out");
        assert!(retries.load(Ordering::Relaxed) >= 1);
        assert_eq!(
            err.lock().unwrap().as_deref(),
            Some("audio pipe write stalled (timed out)")
        );
    }

    #[test]
    fn write_chunk_with_backoff_exits_promptly_on_stop() {
        struct AlwaysTimedOut;
        impl Write for AlwaysTimedOut {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let stop = AtomicBool::new(true);
        let retries = std::sync::atomic::AtomicU64::new(0);
        let err = Mutex::new(None);
        let mut writer = AlwaysTimedOut;
        let ok = write_chunk_with_backoff(
            &mut writer,
            &[0u8; 64],
            &stop,
            &retries,
            &err,
            Duration::from_secs(5),
        );
        assert!(!ok);
        assert_eq!(retries.load(Ordering::Relaxed), 0);
        assert!(err.lock().unwrap().is_none());
    }

    #[test]
    fn write_chunk_with_backoff_handles_partial_writes_and_interrupted() {
        struct FlakyWriter {
            buf: Vec<u8>,
            calls: usize,
        }
        impl Write for FlakyWriter {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.calls += 1;
                match self.calls {
                    1 => Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "interrupted",
                    )),
                    2 => {
                        let n = data.len().min(3);
                        self.buf.extend_from_slice(&data[..n]);
                        Ok(n)
                    }
                    3 => Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "busy",
                    )),
                    _ => {
                        self.buf.extend_from_slice(data);
                        Ok(data.len())
                    }
                }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let stop = AtomicBool::new(false);
        let retries = std::sync::atomic::AtomicU64::new(0);
        let err = Mutex::new(None);
        let mut writer = FlakyWriter {
            buf: Vec::new(),
            calls: 0,
        };
        let payload = b"hello world";
        let ok = write_chunk_with_backoff(
            &mut writer,
            payload,
            &stop,
            &retries,
            &err,
            Duration::from_secs(1),
        );
        assert!(ok);
        assert_eq!(writer.buf, payload);
        assert_eq!(retries.load(Ordering::Relaxed), 1);
        assert!(err.lock().unwrap().is_none());
    }
}
