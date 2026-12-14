use crate::config::Config;
use crate::ffmpeg::{self, FfmpegProcess, ProgressStats, RunMode};
use crate::hotkeys::{HotkeyEvent, HotkeyListener};
use crate::replay;
use crate::telemetry::{TelemetryMonitor, TelemetrySnapshot};
use crate::tray::{self, CueKind, TrayEvent, TrayHandle};
use crate::windows_enum::{self, MonitorEntry, WindowEntry};
use chrono::{DateTime, Local};
use eframe::egui;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const WINDOW_TITLE: &str = "rec — AMD RX 9070 XT Recorder";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Recorder,
    Library,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveKind {
    Idle,
    Recording,
    Replay,
    Streaming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaJobKind {
    Compress,
    Trim,
}

#[derive(Debug, Clone)]
struct MediaFile {
    path: PathBuf,
    name: String,
    kind: &'static str,
    size_mb: f64,
    modified: SystemTime,
}

pub fn run_gui(config_path: PathBuf, force_minimized: bool) -> Result<(), String> {
    let cfg = Config::load(&config_path)?;
    let minimized = force_minimized || cfg.output.start_minimized;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([720.0, 620.0])
            .with_min_inner_size([580.0, 480.0])
            .with_visible(!minimized),
        ..Default::default()
    };

    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |cc| Ok(Box::new(RecApp::new(config_path, cfg, cc.egui_ctx.clone())))),
    )
    .map_err(|e| format!("GUI error: {e}"))
}

struct RecState {
    config_path: PathBuf,
    cfg: Config,
    tab: Tab,
    kind: ActiveKind,
    proc: Option<FfmpegProcess>,
    active_output: Option<PathBuf>,
    hotkeys: Option<HotkeyListener>,
    active_hotkeys: (String, String, String, String, String),
    wakeup: Arc<dyn Fn() + Send + Sync>,
    main_hwnd: Arc<AtomicIsize>,
    tray: Option<TrayHandle>,
    force_exit: bool,
    telemetry: TelemetryMonitor,
    last_telemetry: TelemetrySnapshot,
    last_stats: ProgressStats,
    last_audio_db: Option<f32>,
    last_sample: Instant,
    last_audio_sample: Instant,
    started_at: Instant,
    last_frame_progress: Instant,
    last_out_time_ms: u64,
    stall_alerted: bool,
    auto_armed: bool,
    auto_arm_suppressed: bool,
    last_watch_check: Instant,
    watch_exes_text: String,
    logs: VecDeque<String>,
    status_banner: String,
    audio_devices: Vec<String>,
    playback_devices: Vec<String>,
    open_windows: Vec<WindowEntry>,
    monitors: Vec<MonitorEntry>,
    media_files: Vec<MediaFile>,
    job_rx: Option<(MediaJobKind, mpsc::Receiver<Result<PathBuf, String>>)>,
    duration_rx: Option<(PathBuf, mpsc::Receiver<Result<f64, String>>)>,
    clip_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    shot_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    devices_rx: Option<mpsc::Receiver<(Vec<String>, Vec<String>)>>,
    pending_clip_at: Option<Instant>,
    library_filter: String,
    trim_target: Option<PathBuf>,
    trim_start: f64,
    trim_end: f64,
    delete_confirm: Option<PathBuf>,
}

struct RecApp {
    state: Arc<Mutex<RecState>>,
}

impl RecApp {
    fn new(config_path: PathBuf, cfg: Config, ctx: egui::Context) -> Self {
        let wakeup: Arc<dyn Fn() + Send + Sync> = {
            let c = ctx.clone();
            Arc::new(move || c.request_repaint())
        };
        let main_hwnd = Arc::new(AtomicIsize::new(
            tray::find_window_by_title(WINDOW_TITLE).unwrap_or(0),
        ));
        let hotkeys = HotkeyListener::start_with_wakeup(
            &cfg.hotkeys.start_stop,
            &cfg.hotkeys.save_clip,
            &cfg.hotkeys.screenshot,
            &cfg.hotkeys.bookmark,
            &cfg.hotkeys.mute_mic,
            Some(Arc::clone(&wakeup)),
        )
        .ok();
        let active_hotkeys = (
            cfg.hotkeys.start_stop.clone(),
            cfg.hotkeys.save_clip.clone(),
            cfg.hotkeys.screenshot.clone(),
            cfg.hotkeys.bookmark.clone(),
            cfg.hotkeys.mute_mic.clone(),
        );
        let watch_exes_text = cfg.capture.watch_exes.join(", ");
        let tray =
            TrayHandle::start_with_wakeup(Some(Arc::clone(&wakeup)), Arc::clone(&main_hwnd)).ok();
        let mut logs = VecDeque::with_capacity(40);
        if let Some(hk) = &hotkeys {
            logs.push_back(format!(
                "Hotkeys active: {} (record), {} (clip), {} (shot), {} (bookmark)",
                cfg.hotkeys.start_stop,
                cfg.hotkeys.save_clip,
                cfg.hotkeys.screenshot,
                cfg.hotkeys.bookmark
            ));
            for w in &hk.warnings {
                logs.push_back(format!("Hotkey warning: {w}"));
            }
        } else {
            logs.push_back("Note: global hotkeys unavailable".into());
        }

        // Load audio devices off the UI thread at startup.
        let (dev_tx, dev_rx) = mpsc::channel();
        let dev_wake = Arc::clone(&wakeup);
        thread::spawn(move || {
            let _ = dev_tx.send((
                ffmpeg::list_dshow_audio_devices(),
                crate::audio::list_playback_devices(),
            ));
            dev_wake();
        });

        let open_windows = windows_enum::list_visible_windows();
        let monitors = windows_enum::list_monitors();
        let now = Instant::now();
        let mut st = RecState {
            config_path,
            cfg,
            tab: Tab::Recorder,
            kind: ActiveKind::Idle,
            proc: None,
            active_output: None,
            hotkeys,
            active_hotkeys,
            wakeup,
            main_hwnd,
            tray,
            force_exit: false,
            telemetry: TelemetryMonitor::new(),
            last_telemetry: TelemetrySnapshot::default(),
            last_stats: ProgressStats::default(),
            last_audio_db: None,
            last_sample: now.checked_sub(Duration::from_secs(2)).unwrap_or(now),
            last_audio_sample: now,
            started_at: now,
            last_frame_progress: now,
            last_out_time_ms: 0,
            stall_alerted: false,
            auto_armed: false,
            auto_arm_suppressed: false,
            last_watch_check: now.checked_sub(Duration::from_secs(5)).unwrap_or(now),
            watch_exes_text,
            logs,
            status_banner: String::new(),
            audio_devices: Vec::new(),
            playback_devices: Vec::new(),
            open_windows,
            monitors,
            media_files: Vec::new(),
            job_rx: None,
            duration_rx: None,
            clip_rx: None,
            shot_rx: None,
            devices_rx: Some(dev_rx),
            pending_clip_at: None,
            library_filter: String::new(),
            trim_target: None,
            trim_start: 0.0,
            trim_end: 10.0,
            delete_confirm: None,
        };
        st.refresh_library();

        let state = Arc::new(Mutex::new(st));
        let bg_state = Arc::clone(&state);
        let bg_ctx = ctx;
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(100));
                let Ok(mut guard) = bg_state.lock() else {
                    break;
                };
                if guard.force_exit {
                    break;
                }
                if guard.tick_background(&bg_ctx) {
                    bg_ctx.request_repaint();
                }
                if guard.force_exit {
                    break;
                }
            }
        });

        Self { state }
    }
}

impl RecState {
    fn reload_hotkeys_if_changed(&mut self) {
        let desired = (
            self.cfg.hotkeys.start_stop.clone(),
            self.cfg.hotkeys.save_clip.clone(),
            self.cfg.hotkeys.screenshot.clone(),
            self.cfg.hotkeys.bookmark.clone(),
            self.cfg.hotkeys.mute_mic.clone(),
        );
        if desired == self.active_hotkeys && self.hotkeys.is_some() {
            return;
        }
        for (label, spec) in [
            ("start_stop", &desired.0),
            ("save_clip", &desired.1),
            ("screenshot", &desired.2),
            ("bookmark", &desired.3),
            ("mute_mic", &desired.4),
        ] {
            if !spec.trim().is_empty() {
                if let Err(e) = crate::hotkeys::parse_hotkey(spec) {
                    self.log(format!("Invalid {label} hotkey '{spec}': {e}"));
                    self.status_banner = format!("Hotkey error: {e}");
                    return;
                }
            }
        }
        self.hotkeys = None;
        match HotkeyListener::start_with_wakeup(
            &desired.0,
            &desired.1,
            &desired.2,
            &desired.3,
            &desired.4,
            Some(Arc::clone(&self.wakeup)),
        ) {
            Ok(hk) => {
                for w in &hk.warnings {
                    self.log(format!("Hotkey warning: {w}"));
                }
                self.hotkeys = Some(hk);
                self.active_hotkeys = desired;
                self.log("Updated global hotkeys");
            }
            Err(e) => {
                self.log(format!("Hotkey registration failed: {e}"));
                self.status_banner = format!("Hotkey error: {e}");
            }
        }
    }

    fn log(&mut self, msg: impl Into<String>) {
        if self.logs.len() >= 40 {
            self.logs.pop_front();
        }
        let ts = Local::now().format("%H:%M:%S");
        self.logs.push_back(format!("[{ts}] {}", msg.into()));
    }

    fn refresh_library(&mut self) {
        self.delete_confirm = None;
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut files = Vec::new();
        collect_media_dir(
            &self.cfg.resolve_dir(&self.cfg.output.record_dir),
            "Recording",
            &["mkv", "mp4"],
            &mut seen,
            &mut files,
        );
        collect_media_dir(
            &self.cfg.resolve_dir(&self.cfg.output.clip_dir),
            "Clip",
            &["mkv", "mp4"],
            &mut seen,
            &mut files,
        );
        collect_media_dir(
            &self.cfg.resolve_dir(&self.cfg.output.screenshot_dir),
            "Screenshot",
            &["png"],
            &mut seen,
            &mut files,
        );
        files.sort_by(|a, b| b.modified.cmp(&a.modified));
        self.media_files = files;
    }

    fn start_record(&mut self) {
        if self.proc.is_some() {
            return;
        }
        let slug = if self.cfg.output.auto_name_by_app || self.cfg.output.auto_folder_by_app {
            windows_enum::foreground_app_slug()
        } else {
            None
        };
        let mut dir = self.cfg.resolve_dir(&self.cfg.output.record_dir);
        if self.cfg.output.auto_folder_by_app {
            if let Some(s) = &slug {
                dir = dir.join(s);
            }
        }
        if let Err(e) = fs::create_dir_all(&dir) {
            self.log(format!("Error creating {}: {e}", dir.display()));
            return;
        }
        let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
        let prefix = if self.cfg.output.auto_name_by_app {
            slug.as_deref().map(|s| format!("{s}_")).unwrap_or_default()
        } else {
            String::new()
        };
        let mut out = dir.join(format!("{prefix}{stamp}.mkv"));
        let mut suffix = 1u32;
        while out.exists() {
            out = dir.join(format!("{prefix}{stamp}_{suffix}.mkv"));
            suffix += 1;
        }
        match FfmpegProcess::spawn(
            &self.cfg,
            RunMode::Record {
                output_path: out.clone(),
            },
        ) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                if let Some(t) = &self.tray {
                    t.show_toast(self.cfg.output.visual_toast, "rec", "Recording started");
                }
                self.log(format!("Recording -> {}", out.display()));
                self.active_output = Some(out);
                self.proc = Some(p);
                self.kind = ActiveKind::Recording;
                self.started_at = Instant::now();
                self.last_frame_progress = Instant::now();
                self.last_out_time_ms = 0;
                self.stall_alerted = false;
            }
            Err(e) => self.log(format!("Failed to start ffmpeg: {e}")),
        }
    }

    fn start_replay(&mut self) {
        if self.proc.is_some() {
            return;
        }
        let replay_dir = self.cfg.resolve_dir(&self.cfg.output.replay_dir);
        if let Err(e) = fs::create_dir_all(&replay_dir) {
            self.log(format!("Error creating {}: {e}", replay_dir.display()));
            return;
        }
        replay::clear_segments(&replay_dir);
        let wrap = replay::compute_wrap_count(
            self.cfg.output.replay_buffer_seconds,
            self.cfg.output.replay_segment_seconds,
        );
        let mode = RunMode::Replay {
            segment_pattern: replay_dir.join("seg%03d.mkv"),
            segment_seconds: self.cfg.output.replay_segment_seconds,
            wrap_count: wrap,
        };
        match FfmpegProcess::spawn(&self.cfg, mode) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                self.log(format!(
                    "Replay buffer started ({}s rolling)",
                    self.cfg.output.replay_buffer_seconds
                ));
                self.active_output = None;
                self.proc = Some(p);
                self.kind = ActiveKind::Replay;
                self.started_at = Instant::now();
                self.last_frame_progress = Instant::now();
                self.last_out_time_ms = 0;
                self.stall_alerted = false;
            }
            Err(e) => self.log(format!("Failed to start replay buffer: {e}")),
        }
    }

    fn start_stream(&mut self) {
        if self.proc.is_some() {
            return;
        }
        if self.cfg.stream.key.trim().is_empty() {
            self.log("Stream key is empty — set it in Settings");
            return;
        }
        let target = format!(
            "{}/{}",
            self.cfg.stream.rtmp_url.trim_end_matches('/'),
            self.cfg.stream.key.trim()
        );
        match FfmpegProcess::spawn(
            &self.cfg,
            RunMode::Stream {
                rtmp_target: target,
            },
        ) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                self.log(format!("Streaming -> {}", self.cfg.stream.rtmp_url));
                self.active_output = None;
                self.proc = Some(p);
                self.kind = ActiveKind::Streaming;
                self.started_at = Instant::now();
                self.last_frame_progress = Instant::now();
                self.last_out_time_ms = 0;
                self.stall_alerted = false;
            }
            Err(e) => self.log(format!("Failed to start stream: {e}")),
        }
    }

    fn stop_active(&mut self) {
        self.pending_clip_at = None;
        if self.auto_armed
            || (!self.cfg.capture.watch_exes.is_empty()
                && self
                    .telemetry
                    .any_process_running(&self.cfg.capture.watch_exes))
        {
            self.auto_armed = false;
            self.auto_arm_suppressed = true;
        }
        if let Some(mut p) = self.proc.take() {
            let _ = p.stop(Duration::from_secs(5));
            tray::play_cue(self.cfg.output.audio_cues, CueKind::Stop);
            if let Some(t) = &self.tray {
                t.show_toast(self.cfg.output.visual_toast, "rec", "Stopped");
            }
            if let Some(out) = self.active_output.take() {
                self.log(format!("Saved {}", out.display()));
            } else {
                self.log("Stopped");
            }
            let pruned = replay::enforce_storage_cap(
                &self.cfg.resolve_dir(&self.cfg.output.record_dir),
                &self.cfg.resolve_dir(&self.cfg.output.clip_dir),
                self.cfg.output.max_storage_gb,
            );
            if pruned > 0 {
                self.log(format!("Pruned {pruned} old file(s) for storage cap"));
            }
            self.refresh_library();
        }
        self.kind = ActiveKind::Idle;
        self.last_stats = ProgressStats::default();
        self.last_audio_db = None;
    }

    fn queue_clip(&mut self) {
        let delay = self.cfg.output.post_clip_seconds;
        if delay == 0 {
            self.save_clip();
        } else {
            self.pending_clip_at = Some(Instant::now() + Duration::from_secs(delay as u64));
            self.log(format!("Clip queued — capturing {delay}s more..."));
        }
    }

    fn save_clip(&mut self) {
        if self.clip_rx.is_some() {
            return;
        }
        let replay_dir = self.cfg.resolve_dir(&self.cfg.output.replay_dir);
        let base_clip_dir = self.cfg.resolve_dir(&self.cfg.output.clip_dir);
        let slug = if self.cfg.output.auto_name_by_app || self.cfg.output.auto_folder_by_app {
            windows_enum::foreground_app_slug()
        } else {
            None
        };
        let clip_dir = if self.cfg.output.auto_folder_by_app {
            slug.as_ref()
                .map(|s| base_clip_dir.join(s))
                .unwrap_or_else(|| base_clip_dir.clone())
        } else {
            base_clip_dir
        };
        let prefix = if self.cfg.output.auto_name_by_app {
            slug
        } else {
            None
        };

        let kind = self.kind;
        let active_out = self.active_output.clone();
        let buf_secs = self.cfg.output.replay_buffer_seconds;
        let seg_secs = self.cfg.output.replay_segment_seconds;
        let elapsed_ms = Some(self.last_stats.out_time_ms);
        let wake = Arc::clone(&self.wakeup);
        let (tx, rx) = mpsc::channel();
        self.clip_rx = Some(rx);

        thread::spawn(move || {
            let res = match kind {
                ActiveKind::Recording => match active_out {
                    Some(p) => replay::save_clip_from_recording(
                        &p,
                        &clip_dir,
                        buf_secs,
                        elapsed_ms,
                        prefix.as_deref(),
                    ),
                    None => Err("no active recording file".into()),
                },
                ActiveKind::Replay => replay::save_clip(
                    &replay_dir,
                    &clip_dir,
                    buf_secs,
                    seg_secs,
                    prefix.as_deref(),
                ),
                _ => Err("not recording or replaying".into()),
            };
            let _ = tx.send(res);
            wake();
        });
    }

    fn add_bookmark(&mut self) {
        if self.kind != ActiveKind::Recording {
            return;
        }
        let Some(active_path) = &self.active_output else {
            return;
        };
        let total_ms = self.last_stats.out_time_ms;
        let hours = total_ms / 3_600_000;
        let mins = (total_ms % 3_600_000) / 60_000;
        let secs = (total_ms % 60_000) / 1000;
        let ms = total_ms % 1000;
        let ts = format!("{hours:02}:{mins:02}:{secs:02}.{ms:03}");
        let stem = active_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("recording");
        let parent = active_path.parent().unwrap_or_else(|| Path::new("."));
        let sidecar = parent.join(format!("{stem}_bookmarks.txt"));
        match fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&sidecar)
        {
            Ok(mut f) => {
                use std::io::Write;
                if let Err(e) = writeln!(f, "{ts}") {
                    self.log(format!("Bookmark write failed: {e}"));
                } else {
                    tray::play_cue(self.cfg.output.audio_cues, CueKind::Clip);
                    self.log(format!("Bookmarked {ts} -> {}", sidecar.display()));
                }
            }
            Err(e) => self.log(format!("Bookmark open failed: {e}")),
        }
    }

    fn take_screenshot(&mut self) {
        if self.shot_rx.is_some() {
            return;
        }
        let cfg = self.cfg.clone();
        let wake = Arc::clone(&self.wakeup);
        let (tx, rx) = mpsc::channel();
        self.shot_rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(ffmpeg::take_screenshot(&cfg, None));
            wake();
        });
    }

    fn refresh_audio_devices_async(&mut self) {
        if self.devices_rx.is_some() {
            return;
        }
        let wake = Arc::clone(&self.wakeup);
        let (tx, rx) = mpsc::channel();
        self.devices_rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send((
                ffmpeg::list_dshow_audio_devices(),
                crate::audio::list_playback_devices(),
            ));
            wake();
        });
    }

    /// Runs on a 100ms background thread (as well as UI wakeups) so hotkeys,
    /// tray actions, auto-arm, stall detection, and clip timers stay alive while
    /// the window is hidden to the tray.
    fn tick_background(&mut self, ctx: &egui::Context) -> bool {
        let mut dirty = false;

        if self.main_hwnd.load(Ordering::Relaxed) == 0 {
            if let Some(h) = tray::find_window_by_title(WINDOW_TITLE) {
                self.main_hwnd.store(h, Ordering::Relaxed);
            }
        }

        let mut pending_audio_err: Option<String> = None;
        if let Some(p) = self.proc.as_mut() {
            match p.try_wait() {
                Ok(Some(status)) => {
                    let tail = p.stderr_tail();
                    self.proc = None;
                    self.kind = ActiveKind::Idle;
                    self.active_output = None;
                    self.pending_clip_at = None;
                    self.last_stats = ProgressStats::default();
                    self.last_audio_db = None;
                    if status.success() {
                        self.log("FFmpeg finished cleanly");
                    } else {
                        self.log(format!("FFmpeg exited ({status})"));
                        for line in tail.into_iter().rev().take(3).rev() {
                            let safe = crate::config::redact_secret(&line, &self.cfg.stream.key);
                            self.log(format!("  {safe}"));
                        }
                    }
                    self.refresh_library();
                    dirty = true;
                }
                Ok(None) => {
                    self.last_stats = p.stats();
                    pending_audio_err = p.take_audio_error();
                    if self.last_audio_sample.elapsed() >= Duration::from_millis(80) {
                        self.last_audio_db = p.audio_peak_db();
                        self.last_audio_sample = Instant::now();
                        dirty = true;
                    }
                    if self.last_stats.out_time_ms != self.last_out_time_ms
                        || self.last_stats.fps > 0.0
                    {
                        self.last_out_time_ms = self.last_stats.out_time_ms;
                        self.last_frame_progress = Instant::now();
                        self.stall_alerted = false;
                    } else if self.started_at.elapsed() > Duration::from_secs(3)
                        && self.last_frame_progress.elapsed() > Duration::from_secs(4)
                        && !self.stall_alerted
                    {
                        self.stall_alerted = true;
                        let msg = "Capture stalled — check exclusive fullscreen";
                        self.log(msg);
                        if let Some(t) = &self.tray {
                            t.show_toast(true, "rec", msg);
                        }
                        dirty = true;
                    }
                }
                Err(e) => {
                    self.log(format!("Process poll error: {e}"));
                    dirty = true;
                }
            }
        }
        if let Some(err) = pending_audio_err {
            self.log(err);
            dirty = true;
        }

        let events: Vec<HotkeyEvent> = self
            .hotkeys
            .as_ref()
            .map(|hk| hk.rx.try_iter().collect())
            .unwrap_or_default();
        for ev in events {
            dirty = true;
            match ev {
                HotkeyEvent::StartStop => {
                    if self.kind == ActiveKind::Idle {
                        self.start_record();
                    } else {
                        self.stop_active();
                    }
                }
                HotkeyEvent::SaveClip => {
                    if matches!(self.kind, ActiveKind::Replay | ActiveKind::Recording) {
                        self.queue_clip();
                    }
                }
                HotkeyEvent::Screenshot => {
                    self.take_screenshot();
                }
                HotkeyEvent::Bookmark => {
                    self.add_bookmark();
                }
                HotkeyEvent::MuteMic => {
                    self.cfg.audio.mic_muted = !self.cfg.audio.mic_muted;
                    let state_str = if self.cfg.audio.mic_muted {
                        "muted"
                    } else {
                        "unmuted"
                    };
                    if self.kind == ActiveKind::Idle {
                        self.log(format!("Mic {state_str}"));
                    } else {
                        self.log(format!("Mic {state_str} (applies to next recording)"));
                    }
                }
            }
        }

        let tray_events: Vec<TrayEvent> = self
            .tray
            .as_ref()
            .map(|t| t.rx.try_iter().collect())
            .unwrap_or_default();
        for ev in tray_events {
            dirty = true;
            match ev {
                TrayEvent::ShowWindow => {
                    tray::restore_native_window(self.main_hwnd.load(Ordering::Relaxed));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::Exit => {
                    self.stop_active();
                    self.force_exit = true;
                    tray::restore_native_window(self.main_hwnd.load(Ordering::Relaxed));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        if let Some(deadline) = self.pending_clip_at {
            if Instant::now() >= deadline {
                self.pending_clip_at = None;
                self.save_clip();
                dirty = true;
            }
        }

        if let Some(rx) = &self.clip_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.clip_rx = None;
                    dirty = true;
                    match res {
                        Ok(path) => {
                            tray::play_cue(self.cfg.output.audio_cues, CueKind::Clip);
                            if let Some(t) = &self.tray {
                                t.show_toast(
                                    self.cfg.output.visual_toast,
                                    "rec",
                                    &format!(
                                        "Clip saved: {}",
                                        path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                                    ),
                                );
                            }
                            self.log(format!("Saved clip -> {}", path.display()));
                            let pruned = replay::enforce_storage_cap(
                                &self.cfg.resolve_dir(&self.cfg.output.record_dir),
                                &self.cfg.resolve_dir(&self.cfg.output.clip_dir),
                                self.cfg.output.max_storage_gb,
                            );
                            if pruned > 0 {
                                self.log(format!("Pruned {pruned} old file(s) for storage cap"));
                            }
                            self.refresh_library();
                        }
                        Err(e) => self.log(format!("Clip save failed: {e}")),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.clip_rx = None;
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.shot_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.shot_rx = None;
                    dirty = true;
                    match res {
                        Ok(path) => {
                            tray::play_cue(self.cfg.output.audio_cues, CueKind::Clip);
                            if let Some(t) = &self.tray {
                                t.show_toast(
                                    self.cfg.output.visual_toast,
                                    "rec",
                                    &format!(
                                        "Screenshot: {}",
                                        path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                                    ),
                                );
                            }
                            self.log(format!("Saved screenshot -> {}", path.display()));
                            self.refresh_library();
                        }
                        Err(e) => self.log(format!("Screenshot failed: {e}")),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.shot_rx = None;
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.devices_rx {
            match rx.try_recv() {
                Ok((mics, playback)) => {
                    self.audio_devices = mics;
                    self.playback_devices = playback;
                    self.devices_rx = None;
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.devices_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some((kind, rx)) = &self.job_rx {
            match rx.try_recv() {
                Ok(res) => {
                    let kind = *kind;
                    self.job_rx = None;
                    dirty = true;
                    match res {
                        Ok(path) => {
                            let verb = match kind {
                                MediaJobKind::Compress => "Compressed",
                                MediaJobKind::Trim => "Trimmed",
                            };
                            self.log(format!("{verb} -> {}", path.display()));
                            self.refresh_library();
                        }
                        Err(e) => self.log(format!("Media job failed: {e}")),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job_rx = None;
                    self.log("Media job worker exited unexpectedly");
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some((target, rx)) = &self.duration_rx {
            match rx.try_recv() {
                Ok(res) => {
                    let target = target.clone();
                    self.duration_rx = None;
                    if self.trim_target.as_ref() == Some(&target) {
                        if let Ok(secs) = res {
                            self.trim_end = secs;
                            dirty = true;
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.duration_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if !self.cfg.capture.watch_exes.is_empty()
            && self.last_watch_check.elapsed() >= Duration::from_secs(3)
        {
            self.last_watch_check = Instant::now();
            let running = self
                .telemetry
                .any_process_running(&self.cfg.capture.watch_exes);
            if running && !self.auto_arm_suppressed && self.kind == ActiveKind::Idle {
                self.log("Watched game detected — auto-arming replay buffer");
                self.start_replay();
                if self.kind == ActiveKind::Replay {
                    self.auto_armed = true;
                }
                dirty = true;
            } else if !running {
                self.auto_arm_suppressed = false;
                if self.auto_armed && self.kind == ActiveKind::Replay {
                    self.log("Watched game exited — stopping auto-armed replay buffer");
                    self.stop_active();
                    self.auto_armed = false;
                    self.auto_arm_suppressed = false;
                    dirty = true;
                }
            }
        }

        if self.last_sample.elapsed() >= Duration::from_millis(500) {
            let pid = self.proc.as_ref().map(|p| p.pid());
            self.last_telemetry = self.telemetry.sample(pid);
            self.last_sample = Instant::now();
            dirty = true;
        }

        dirty
    }
}

impl eframe::App for RecApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let Ok(mut st) = self.state.lock() else {
            return;
        };

        if st.main_hwnd.load(Ordering::Relaxed) == 0 {
            if let Some(h) = tray::find_window_by_title(WINDOW_TITLE) {
                st.main_hwnd.store(h, Ordering::Relaxed);
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) && !st.force_exit && st.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        ctx.request_repaint_after(Duration::from_millis(250));

        egui::Panel::top("top_tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("rec");
                ui.separator();
                let prev_tab = st.tab;
                ui.selectable_value(&mut st.tab, Tab::Recorder, "Recorder");
                if ui
                    .selectable_value(&mut st.tab, Tab::Library, "Recordings & Clips")
                    .clicked()
                {
                    st.refresh_library();
                }
                ui.selectable_value(&mut st.tab, Tab::Settings, "Settings");
                if prev_tab == Tab::Library && st.tab != Tab::Library {
                    st.delete_confirm = None;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, color) = match st.kind {
                        ActiveKind::Idle => ("IDLE", egui::Color32::GRAY),
                        ActiveKind::Recording => ("RECORDING", egui::Color32::RED),
                        ActiveKind::Replay => {
                            ("REPLAY BUFFER", egui::Color32::from_rgb(0, 170, 255))
                        }
                        ActiveKind::Streaming => {
                            ("STREAMING", egui::Color32::from_rgb(160, 90, 255))
                        }
                    };
                    ui.colored_label(color, egui::RichText::new(label).strong());
                });
            });
        });

        egui::CentralPanel::default().show(ui, |ui| match st.tab {
            Tab::Recorder => st.draw_recorder_tab(ui),
            Tab::Library => st.draw_library_tab(ui),
            Tab::Settings => st.draw_settings_tab(ui),
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Ok(mut st) = self.state.lock() {
            st.force_exit = true;
            st.stop_active();
        }
    }
}

impl RecState {
    fn draw_recorder_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let idle = self.kind == ActiveKind::Idle;
            if self.kind == ActiveKind::Recording {
                if ui.button("Stop Recording").clicked() {
                    self.stop_active();
                }
                if ui.button("Save Clip").clicked() {
                    self.queue_clip();
                }
            } else if ui
                .add_enabled(idle, egui::Button::new("Start Record"))
                .clicked()
            {
                self.start_record();
            }

            if self.kind == ActiveKind::Replay {
                if ui.button("Stop Replay").clicked() {
                    self.stop_active();
                }
                if ui.button("Save Clip").clicked() {
                    self.queue_clip();
                }
            } else if ui
                .add_enabled(idle, egui::Button::new("Start Replay"))
                .clicked()
            {
                self.start_replay();
            }

            if self.kind == ActiveKind::Streaming {
                if ui.button("Stop Stream").clicked() {
                    self.stop_active();
                }
            } else if ui
                .add_enabled(idle, egui::Button::new("Start Stream"))
                .clicked()
            {
                self.start_stream();
            }

            if ui
                .add_enabled(self.shot_rx.is_none(), egui::Button::new("Screenshot"))
                .clicked()
            {
                self.take_screenshot();
            }

            if self.tray.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Minimize to Tray").clicked() {
                        ui.ctx()
                            .send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                });
            }
        });

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.label(egui::RichText::new("Live Telemetry").strong());
            egui::Grid::new("telemetry_grid")
                .num_columns(4)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    let secs = self.last_stats.out_time_ms / 1000;
                    ui.label("Elapsed:");
                    ui.monospace(format!("{:02}:{:02}", secs / 60, secs % 60));
                    ui.label("System CPU:");
                    ui.monospace(format!("{:>5.1}%", self.last_telemetry.sys_cpu_pct));
                    ui.end_row();

                    ui.label("Encode FPS:");
                    ui.monospace(format!("{:>5.1} fps", self.last_stats.fps));
                    ui.label("System RAM:");
                    ui.monospace(format!(
                        "{:.1} / {:.1} GB",
                        self.last_telemetry.sys_mem_used_gb, self.last_telemetry.sys_mem_total_gb
                    ));
                    ui.end_row();

                    ui.label("Bitrate:");
                    ui.monospace(format!(
                        "{:>5.1} Mbps",
                        self.last_stats.bitrate_kbps / 1000.0
                    ));
                    ui.label("GPU 3D / VCN:");
                    ui.monospace(format!(
                        "{:>4.1}% / {:>4.1}%",
                        self.last_telemetry.gpu_3d_pct, self.last_telemetry.gpu_vcn_pct
                    ));
                    ui.end_row();

                    ui.label("Output Size:");
                    ui.monospace(format!(
                        "{:>6.1} MB",
                        self.last_stats.total_bytes as f64 / (1024.0 * 1024.0)
                    ));
                    ui.label("VRAM (Dedicated):");
                    ui.monospace(format!("{:.2} GB", self.last_telemetry.gpu_vram_gb));
                    ui.end_row();

                    ui.label("FFmpeg CPU / RAM:");
                    ui.monospace(format!(
                        "{:.1}% / {:.0} MB",
                        self.last_telemetry.ffmpeg_cpu_pct, self.last_telemetry.ffmpeg_mem_mb
                    ));
                    ui.label("rec CPU / RAM:");
                    ui.monospace(format!(
                        "{:.1}% / {:.0} MB",
                        self.last_telemetry.rec_cpu_pct, self.last_telemetry.rec_mem_mb
                    ));
                    ui.end_row();
                });
            if let Some(db) = self.last_audio_db {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Desktop Audio:");
                    let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(240.0)
                            .text(format!("{db:.1} dB")),
                    );
                });
            }
        });

        ui.add_space(8.0);
        ui.label(egui::RichText::new("Activity Log").strong());
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.logs {
                    ui.monospace(line);
                }
            });
    }

    fn draw_library_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Refresh").clicked() {
                self.refresh_library();
            }
            if ui.button("Open Recordings Folder").clicked() {
                open_in_shell(&self.cfg.resolve_dir(&self.cfg.output.record_dir), true);
            }
            if ui.button("Open Clips Folder").clicked() {
                open_in_shell(&self.cfg.resolve_dir(&self.cfg.output.clip_dir), true);
            }
            if ui.button("Open Screenshots Folder").clicked() {
                open_in_shell(&self.cfg.resolve_dir(&self.cfg.output.screenshot_dir), true);
            }
            ui.separator();
            ui.label("Search:");
            ui.text_edit_singleline(&mut self.library_filter);
            if !self.library_filter.is_empty() && ui.button("Clear").clicked() {
                self.library_filter.clear();
            }
        });

        if let Some(target) = self.trim_target.clone() {
            let name = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("clip");
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("Trim {name}:"));
                    ui.label("Start (s):");
                    ui.add(
                        egui::DragValue::new(&mut self.trim_start)
                            .speed(0.5)
                            .range(0.0..=86400.0),
                    );
                    ui.label("End (s):");
                    ui.add(
                        egui::DragValue::new(&mut self.trim_end)
                            .speed(0.5)
                            .range(0.1..=86400.0),
                    );
                    let valid_range = self.trim_end > self.trim_start && self.trim_start >= 0.0;
                    let busy = self.job_rx.is_some();
                    if ui
                        .add_enabled(!busy && valid_range, egui::Button::new("Export Trim"))
                        .clicked()
                    {
                        let start = self.trim_start;
                        let end = self.trim_end;
                        let p = target.clone();
                        let (tx, rx) = mpsc::channel();
                        let wake = Arc::clone(&self.wakeup);
                        self.job_rx = Some((MediaJobKind::Trim, rx));
                        self.trim_target = None;
                        self.log(format!("Trimming {name} ({start:.1}s - {end:.1}s)..."));
                        thread::spawn(move || {
                            let _ = tx.send(crate::compress::trim_clip(&p, start, end));
                            wake();
                        });
                    }
                    if !valid_range {
                        ui.colored_label(egui::Color32::RED, "End must be > Start");
                    }
                    if ui.button("Cancel").clicked() {
                        self.trim_target = None;
                    }
                });
            });
        }
        ui.separator();

        let filter_lower = self.library_filter.trim().to_ascii_lowercase();
        let filtered: Vec<MediaFile> = self
            .media_files
            .iter()
            .filter(|m| {
                filter_lower.is_empty() || m.name.to_ascii_lowercase().contains(&filter_lower)
            })
            .cloned()
            .collect();

        if filtered.is_empty() {
            ui.label("No matching recordings or clips.");
            return;
        }

        let active_canon = self
            .active_output
            .as_ref()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()));

        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("library_grid")
                .striped(true)
                .num_columns(5)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.strong("Type");
                    ui.strong("File");
                    ui.strong("Size");
                    ui.strong("Modified");
                    ui.strong("Action");
                    ui.end_row();

                    for item in filtered {
                        let item_canon =
                            fs::canonicalize(&item.path).unwrap_or_else(|_| item.path.clone());
                        let is_active = active_canon.as_ref() == Some(&item_canon);

                        ui.label(item.kind);
                        ui.monospace(&item.name);
                        ui.monospace(format!("{:.1} MB", item.size_mb));
                        let dt: DateTime<Local> = item.modified.into();
                        ui.monospace(dt.format("%Y-%m-%d %H:%M").to_string());
                        ui.horizontal(|ui| {
                            if ui.button("Play").clicked() {
                                open_in_shell(&item.path, false);
                            }
                            if ui.button("Copy").clicked() {
                                let owner = self.tray.as_ref().and_then(|t| t.hwnd());
                                match tray::copy_file_to_clipboard(&item.path, owner) {
                                    Ok(()) => {
                                        self.log(format!("Copied {} to clipboard", item.name))
                                    }
                                    Err(e) => self.log(format!("Clipboard copy failed: {e}")),
                                }
                            }
                            let is_image = item.kind == "Screenshot";
                            if ui
                                .add_enabled(!is_active && !is_image, egui::Button::new("Trim"))
                                .clicked()
                            {
                                self.trim_target = Some(item.path.clone());
                                self.trim_start = 0.0;
                                self.trim_end = 10.0;
                                let p = item.path.clone();
                                let (tx, rx) = mpsc::channel();
                                let wake = Arc::clone(&self.wakeup);
                                self.duration_rx = Some((item.path.clone(), rx));
                                thread::spawn(move || {
                                    let _ = tx.send(crate::compress::probe_duration_secs(&p));
                                    wake();
                                });
                            }
                            let busy = self.job_rx.is_some() || is_active || is_image;
                            for mb in [10.0_f64, 25.0_f64] {
                                if ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new(format!("{} MB", mb as u32)),
                                    )
                                    .clicked()
                                {
                                    let path = item.path.clone();
                                    let (tx, rx) = mpsc::channel();
                                    let wake = Arc::clone(&self.wakeup);
                                    self.job_rx = Some((MediaJobKind::Compress, rx));
                                    self.log(format!(
                                        "Compressing {} to {} MB...",
                                        item.name, mb as u32
                                    ));
                                    thread::spawn(move || {
                                        let _ = tx.send(crate::compress::compress_to_target_mb(
                                            &path, mb,
                                        ));
                                        wake();
                                    });
                                }
                            }
                            if self.delete_confirm.as_ref() == Some(&item.path) {
                                if ui.button("Confirm").clicked() {
                                    match fs::remove_file(&item.path) {
                                        Ok(()) => {
                                            replay::remove_bookmark_sidecar(&item.path);
                                            if self.trim_target.as_ref() == Some(&item.path) {
                                                self.trim_target = None;
                                            }
                                            self.log(format!("Deleted {}", item.name));
                                        }
                                        Err(e) => self.log(format!("Delete failed: {e}")),
                                    }
                                    self.delete_confirm = None;
                                    self.refresh_library();
                                }
                                if ui.button("No").clicked() {
                                    self.delete_confirm = None;
                                }
                            } else if ui
                                .add_enabled(!is_active, egui::Button::new("Delete"))
                                .clicked()
                            {
                                self.delete_confirm = Some(item.path.clone());
                            }
                        });
                        ui.end_row();
                    }
                });
        });
    }

    fn draw_settings_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Save to rec.toml").clicked() {
                match self.cfg.save(&self.config_path) {
                    Ok(()) => {
                        self.status_banner = format!("Saved {}", self.config_path.display());
                        self.log(self.status_banner.clone());
                        self.reload_hotkeys_if_changed();
                    }
                    Err(e) => self.status_banner = format!("Error: {e}"),
                }
            }
            if ui.button("Reload").clicked() {
                match Config::load(&self.config_path) {
                    Ok(c) => {
                        self.watch_exes_text = c.capture.watch_exes.join(", ");
                        self.cfg = c;
                        if self.cfg.capture.watch_exes.is_empty() {
                            self.auto_armed = false;
                            self.auto_arm_suppressed = false;
                        }
                        self.status_banner = "Reloaded config".into();
                        self.reload_hotkeys_if_changed();
                        self.refresh_library();
                    }
                    Err(e) => self.status_banner = format!("Error: {e}"),
                }
            }
            if ui.button("Copy FFmpeg Command").clicked() {
                let cmd = ffmpeg::format_command_preview(&self.cfg);
                ui.ctx().copy_text(cmd);
                self.status_banner = "Copied FFmpeg command to clipboard".into();
            }
            if !self.status_banner.is_empty() {
                ui.label(&self.status_banner);
            }
        });
        ui.separator();

        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.collapsing("Capture", |ui| {
                egui::Grid::new("cap_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Mode:");
                    egui::ComboBox::from_id_salt("cap_mode")
                        .selected_text(&self.cfg.capture.mode)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.cfg.capture.mode,
                                "desktop".into(),
                                "desktop",
                            );
                            ui.selectable_value(
                                &mut self.cfg.capture.mode,
                                "window".into(),
                                "window",
                            );
                        });
                    ui.end_row();

                    ui.label("Monitor:");
                    ui.horizontal(|ui| {
                        let current_label = self
                            .monitors
                            .iter()
                            .find(|m| m.index == self.cfg.capture.monitor_index)
                            .map(|m| m.label())
                            .unwrap_or_else(|| {
                                format!("Monitor {}", self.cfg.capture.monitor_index)
                            });
                        egui::ComboBox::from_id_salt("mon_picker")
                            .selected_text(current_label)
                            .show_ui(ui, |ui| {
                                for m in &self.monitors {
                                    if ui
                                        .selectable_label(
                                            self.cfg.capture.monitor_index == m.index,
                                            m.label(),
                                        )
                                        .clicked()
                                    {
                                        self.cfg.capture.monitor_index = m.index;
                                        self.cfg.capture.mode = "desktop".into();
                                    }
                                }
                            });
                        ui.add(
                            egui::DragValue::new(&mut self.cfg.capture.monitor_index).range(0..=8),
                        );
                        if ui.button("Refresh").clicked() {
                            self.monitors = windows_enum::list_monitors();
                        }
                    });
                    ui.end_row();

                    ui.label("Framerate:");
                    ui.add(egui::DragValue::new(&mut self.cfg.capture.framerate).range(15..=240));
                    ui.end_row();

                    ui.label("Pick open window:");
                    ui.horizontal(|ui| {
                        let preview = if self.cfg.capture.window_exe.is_empty() {
                            "(select window)".to_string()
                        } else {
                            self.cfg.capture.window_exe.clone()
                        };
                        egui::ComboBox::from_id_salt("win_picker")
                            .selected_text(preview)
                            .show_ui(ui, |ui| {
                                for w in &self.open_windows {
                                    let label = format!("{} — {}", w.exe, truncate(&w.title, 36));
                                    let regex = w.exe_regex();
                                    if ui
                                        .selectable_label(
                                            self.cfg.capture.window_exe == regex,
                                            label,
                                        )
                                        .clicked()
                                    {
                                        self.cfg.capture.window_exe = regex;
                                        self.cfg.capture.window_title.clear();
                                        self.cfg.capture.mode = "window".into();
                                    }
                                }
                            });
                        if ui.button("Refresh").clicked() {
                            self.open_windows = windows_enum::list_visible_windows();
                        }
                    });
                    ui.end_row();

                    ui.label("Window exe regex:");
                    ui.text_edit_singleline(&mut self.cfg.capture.window_exe);
                    ui.end_row();

                    ui.label("Window title regex:");
                    ui.text_edit_singleline(&mut self.cfg.capture.window_title);
                    ui.end_row();

                    ui.label("Capture cursor:");
                    ui.checkbox(&mut self.cfg.capture.capture_cursor, "");
                    ui.end_row();

                    ui.label("HDR -> SDR tonemap:");
                    ui.checkbox(&mut self.cfg.capture.hdr_tonemap, "");
                    ui.end_row();

                    ui.label("Auto-arm exes (csv):");
                    if ui.text_edit_singleline(&mut self.watch_exes_text).changed() {
                        self.cfg.capture.watch_exes = self
                            .watch_exes_text
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if self.cfg.capture.watch_exes.is_empty() {
                            self.auto_armed = false;
                            self.auto_arm_suppressed = false;
                        }
                    }
                    ui.end_row();
                });
            });

            ui.collapsing("Video Encoder (AMF)", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Presets:");
                    if ui.button("RX 9070 XT Optimal").clicked() {
                        self.cfg.apply_preset("rx9070xt");
                    }
                    if ui.button("High Quality AV1").clicked() {
                        self.cfg.apply_preset("high_quality");
                    }
                    if ui.button("Balanced AV1").clicked() {
                        self.cfg.apply_preset("balanced");
                    }
                    if ui.button("Compact VBR").clicked() {
                        self.cfg.apply_preset("compact");
                    }
                    if ui.button("Stream H.264").clicked() {
                        self.cfg.apply_preset("stream");
                    }
                });
                ui.separator();
                egui::Grid::new("vid_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Codec:");
                    egui::ComboBox::from_id_salt("vid_codec")
                        .selected_text(&self.cfg.video.codec)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.cfg.video.codec,
                                "av1_amf".into(),
                                "av1_amf",
                            );
                            ui.selectable_value(
                                &mut self.cfg.video.codec,
                                "hevc_amf".into(),
                                "hevc_amf",
                            );
                            ui.selectable_value(
                                &mut self.cfg.video.codec,
                                "h264_amf".into(),
                                "h264_amf",
                            );
                        });
                    ui.end_row();

                    ui.label("Rate control:");
                    egui::ComboBox::from_id_salt("vid_rc")
                        .selected_text(&self.cfg.video.rate_control)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.cfg.video.rate_control,
                                "cqp".into(),
                                "cqp",
                            );
                            ui.selectable_value(
                                &mut self.cfg.video.rate_control,
                                "vbr_peak".into(),
                                "vbr_peak",
                            );
                            ui.selectable_value(
                                &mut self.cfg.video.rate_control,
                                "cbr".into(),
                                "cbr",
                            );
                        });
                    ui.end_row();

                    let qp_max = if self.cfg.video.codec.eq_ignore_ascii_case("av1_amf") {
                        255
                    } else {
                        51
                    };
                    self.cfg.video.qp_i = self.cfg.video.qp_i.min(qp_max);
                    self.cfg.video.qp_p = self.cfg.video.qp_p.min(qp_max);
                    self.cfg.video.qp_b = self.cfg.video.qp_b.min(qp_max);
                    ui.label("QP (I / P / B):");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_i).range(0..=qp_max));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_p).range(0..=qp_max));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.qp_b).range(0..=qp_max));
                    });
                    ui.end_row();

                    ui.label("Bitrate / Max / Buf:");
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.cfg.video.bitrate);
                        if ui
                            .text_edit_singleline(&mut self.cfg.video.max_bitrate)
                            .changed()
                        {
                            self.cfg.video.bufsize = self.cfg.video.max_bitrate.clone();
                        }
                        ui.text_edit_singleline(&mut self.cfg.video.bufsize);
                    });
                    ui.end_row();

                    ui.label("GOP / B-frames:");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.cfg.video.gop).range(1..=3600));
                        ui.add(egui::DragValue::new(&mut self.cfg.video.b_frames).range(0..=3));
                    });
                    ui.end_row();

                    ui.label("High motion boost:");
                    ui.checkbox(&mut self.cfg.video.high_motion_boost, "");
                    ui.end_row();

                    ui.label("Est. size:");
                    if self.cfg.video.rate_control.eq_ignore_ascii_case("cqp") {
                        ui.label("Varies by scene (CQP)");
                    } else if let Some(v_mbps) = parse_bitrate_mbps(&self.cfg.video.bitrate) {
                        let a_mbps = if self.cfg.audio.enabled {
                            parse_bitrate_mbps(&self.cfg.audio.bitrate).unwrap_or(0.192)
                        } else {
                            0.0
                        };
                        let mb_per_min = (v_mbps + a_mbps) * 60.0 / 8.0;
                        let gb_per_hr = mb_per_min * 60.0 / 1024.0;
                        ui.monospace(format!("~{mb_per_min:.1} MB/min (~{gb_per_hr:.2} GB/hr)"));
                    } else {
                        ui.label("Invalid bitrate");
                    }
                    ui.end_row();
                });
            });

            ui.collapsing("Audio (WASAPI + Mic)", |ui| {
                egui::Grid::new("aud_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Enable audio:");
                    ui.checkbox(&mut self.cfg.audio.enabled, "");
                    ui.end_row();

                    ui.label("Desktop loopback (WASAPI):");
                    ui.checkbox(&mut self.cfg.audio.desktop_loopback, "");
                    ui.end_row();

                    ui.label("Desktop playback device:");
                    ui.horizontal(|ui| {
                        let current = if self.cfg.audio.desktop_device.is_empty() {
                            "(Windows default)".to_string()
                        } else {
                            self.cfg.audio.desktop_device.clone()
                        };
                        egui::ComboBox::from_id_salt("desk_picker")
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.cfg.audio.desktop_device,
                                    String::new(),
                                    "(Windows default)",
                                );
                                for dev in &self.playback_devices {
                                    ui.selectable_value(
                                        &mut self.cfg.audio.desktop_device,
                                        dev.clone(),
                                        dev,
                                    );
                                }
                            });
                        if ui
                            .add_enabled(self.devices_rx.is_none(), egui::Button::new("Refresh"))
                            .clicked()
                        {
                            self.refresh_audio_devices_async();
                        }
                    });
                    ui.end_row();

                    ui.label("Desktop gain (dB):");
                    ui.add(egui::Slider::new(
                        &mut self.cfg.audio.desktop_gain_db,
                        -20.0..=20.0,
                    ));
                    ui.end_row();

                    ui.label("Separate MKV tracks:");
                    ui.checkbox(&mut self.cfg.audio.separate_tracks, "");
                    ui.end_row();

                    ui.label("Mix soft limiter:");
                    ui.checkbox(&mut self.cfg.audio.mix_limiter, "");
                    ui.end_row();

                    ui.label("Mic dshow device:");
                    ui.horizontal(|ui| {
                        let current = if self.cfg.audio.device.is_empty() {
                            "(none)".to_string()
                        } else {
                            self.cfg.audio.device.clone()
                        };
                        egui::ComboBox::from_id_salt("mic_picker")
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.cfg.audio.device,
                                    String::new(),
                                    "(none)",
                                );
                                for dev in &self.audio_devices {
                                    ui.selectable_value(
                                        &mut self.cfg.audio.device,
                                        dev.clone(),
                                        dev,
                                    );
                                }
                            });
                        if ui
                            .add_enabled(self.devices_rx.is_none(), egui::Button::new("Refresh"))
                            .clicked()
                        {
                            self.refresh_audio_devices_async();
                        }
                    });
                    ui.end_row();

                    ui.label("Audio bitrate:");
                    ui.text_edit_singleline(&mut self.cfg.audio.bitrate);
                    ui.end_row();

                    ui.label("Mic noise suppression:");
                    ui.checkbox(&mut self.cfg.audio.mic_denoise, "");
                    ui.end_row();

                    ui.label("Speaker bleed gate (agate):");
                    ui.checkbox(&mut self.cfg.audio.mic_speaker_gate, "");
                    ui.end_row();

                    ui.label("Mute mic:");
                    ui.checkbox(&mut self.cfg.audio.mic_muted, "");
                    ui.end_row();

                    ui.label("Mic gain (dB):");
                    ui.add(egui::Slider::new(
                        &mut self.cfg.audio.mic_gain_db,
                        -20.0..=20.0,
                    ));
                    ui.end_row();
                });
            });

            ui.collapsing("Output & Replay", |ui| {
                egui::Grid::new("out_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Record dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.record_dir);
                    ui.end_row();

                    ui.label("Replay dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.replay_dir);
                    ui.end_row();

                    ui.label("Clip dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.clip_dir);
                    ui.end_row();

                    ui.label("Screenshot dir:");
                    ui.text_edit_singleline(&mut self.cfg.output.screenshot_dir);
                    ui.end_row();

                    ui.label("Replay seconds:");
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.output.replay_buffer_seconds)
                            .range(5..=300),
                    );
                    ui.end_row();

                    ui.label("Segment seconds:");
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.output.replay_segment_seconds)
                            .range(1..=30),
                    );
                    ui.end_row();

                    ui.label("Post-hotkey clip tail (s):");
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.output.post_clip_seconds).range(0..=30),
                    );
                    ui.end_row();

                    ui.label("Auto-name by app:");
                    ui.checkbox(&mut self.cfg.output.auto_name_by_app, "");
                    ui.end_row();

                    ui.label("Auto-folder by app:");
                    ui.checkbox(&mut self.cfg.output.auto_folder_by_app, "");
                    ui.end_row();

                    ui.label("Audio cues (beep):");
                    ui.checkbox(&mut self.cfg.output.audio_cues, "");
                    ui.end_row();

                    ui.label("Visual toast notifications:");
                    ui.checkbox(&mut self.cfg.output.visual_toast, "");
                    ui.end_row();

                    ui.label("Start minimized to tray:");
                    ui.checkbox(&mut self.cfg.output.start_minimized, "");
                    ui.end_row();

                    ui.label("Start with Windows:");
                    if ui
                        .checkbox(&mut self.cfg.output.start_with_windows, "")
                        .changed()
                    {
                        if let Err(e) = crate::instance::set_run_at_startup(
                            self.cfg.output.start_with_windows,
                            &self.config_path,
                        ) {
                            self.cfg.output.start_with_windows =
                                !self.cfg.output.start_with_windows;
                            self.log(format!("Startup setting failed: {e}"));
                            self.status_banner = format!("Startup error: {e}");
                        }
                    }
                    ui.end_row();

                    ui.label("Max storage cap (GB, 0=off):");
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.output.max_storage_gb)
                            .speed(1.0)
                            .range(0.0..=2000.0),
                    );
                    ui.end_row();
                });
            });

            ui.collapsing("Stream & Hotkeys", |ui| {
                egui::Grid::new("stm_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Stream codec:");
                    ui.text_edit_singleline(&mut self.cfg.stream.codec);
                    ui.end_row();

                    ui.label("RTMP URL:");
                    ui.text_edit_singleline(&mut self.cfg.stream.rtmp_url);
                    ui.end_row();

                    ui.label("Stream bitrate / Max:");
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.cfg.stream.bitrate);
                        if ui
                            .text_edit_singleline(&mut self.cfg.stream.max_bitrate)
                            .changed()
                        {
                            self.cfg.stream.bufsize = self.cfg.stream.max_bitrate.clone();
                        }
                    });
                    ui.end_row();

                    ui.label("Stream GOP / Audio:");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.cfg.stream.gop).range(1..=1200));
                        ui.text_edit_singleline(&mut self.cfg.stream.audio_bitrate);
                    });
                    ui.end_row();

                    ui.label("Stream key:");
                    ui.add(egui::TextEdit::singleline(&mut self.cfg.stream.key).password(true));
                    ui.end_row();

                    ui.label("Start/Stop hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.start_stop);
                    ui.end_row();

                    ui.label("Save clip hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.save_clip);
                    ui.end_row();

                    ui.label("Screenshot hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.screenshot);
                    ui.end_row();

                    ui.label("Bookmark hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.bookmark);
                    ui.end_row();

                    ui.label("Mute mic hotkey:");
                    ui.text_edit_singleline(&mut self.cfg.hotkeys.mute_mic);
                    ui.end_row();
                });
            });
        });
    }
}

fn collect_media_dir(
    dir: &Path,
    kind: &'static str,
    exts: &[&str],
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<MediaFile>,
) {
    collect_media_dir_depth(dir, kind, exts, 0, seen, out);
}

fn collect_media_dir_depth(
    dir: &Path,
    kind: &'static str,
    exts: &[&str],
    depth: u8,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<MediaFile>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && depth == 0 {
            collect_media_dir_depth(&path, kind, exts, 1, seen, out);
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !exts.iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            continue;
        }
        let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(canon) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        out.push(MediaFile {
            path,
            name,
            kind,
            size_mb: meta.len() as f64 / (1024.0 * 1024.0),
            modified,
        });
    }
}

fn open_in_shell(path: &Path, create_dir: bool) {
    if create_dir {
        let _ = fs::create_dir_all(path);
    }
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let clean = crate::config::clean_windows_path_string(&abs);
    let _ = Command::new("explorer.exe").arg(clean).spawn();
}

fn parse_bitrate_mbps(spec: &str) -> Option<f64> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = if let Some(n) = s.strip_suffix(['G', 'g']) {
        (n, 1000.0)
    } else if let Some(n) = s.strip_suffix(['M', 'm']) {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix(['K', 'k']) {
        (n, 0.001)
    } else {
        (s, 1e-6)
    };
    num.trim()
        .parse::<f64>()
        .ok()
        .map(|v| v * mult)
        .filter(|v| v.is_finite() && *v > 0.0)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{head}…")
    }
}
