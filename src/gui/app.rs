use super::{
    ActiveKind, MediaJobKind, RecState, TrimProbeEvent, WINDOW_TITLE, format_elapsed,
    normalize_config_path,
};
use crate::config::{Config, UiAccent};
use crate::ffmpeg::ProgressStats;
use crate::hotkeys::{HotkeyEvent, HotkeyListener};
use crate::replay;
use crate::telemetry::{TelemetryMonitor, TelemetrySnapshot};
use crate::tray::{self, CueKind, TrayEvent, TrayHandle};
use crate::ui::state::{Tab, ToastKind, UiState};
use crate::windows_enum;
use chrono::Local;
use eframe::egui;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

type UiStyleSig = (u32, bool, bool, UiAccent);

pub(super) struct RecApp {
    state: Arc<Mutex<RecState>>,
    ui_state: UiState,
    last_ui_sig: Option<UiStyleSig>,
    last_telemetry_seq: u64,
    last_kind: ActiveKind,
    last_session_id: u64,
    last_window_title: String,
    last_focused: bool,
}

impl RecApp {
    pub(super) fn new(
        config_path: PathBuf,
        cfg: Config,
        minimized: bool,
        ctx: egui::Context,
    ) -> Self {
        let initial_nav_expanded = cfg.ui.nav_expanded;
        let initial_log_open = cfg.ui.log_open;
        let saved_cfg = cfg.clone();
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
            &cfg.hotkeys.toggle_replay,
            Some(Arc::clone(&wakeup)),
        )
        .ok();
        let active_hotkeys = (
            cfg.hotkeys.start_stop.clone(),
            cfg.hotkeys.save_clip.clone(),
            cfg.hotkeys.screenshot.clone(),
            cfg.hotkeys.bookmark.clone(),
            cfg.hotkeys.mute_mic.clone(),
            cfg.hotkeys.toggle_replay.clone(),
        );
        let watch_exes_text = cfg.capture.watch_exes.join(", ");
        let tray =
            TrayHandle::start_with_wakeup(Some(Arc::clone(&wakeup)), Arc::clone(&main_hwnd)).ok();
        let needs_unhide_on_start = minimized && tray.is_none();
        let mut logs = VecDeque::with_capacity(500);
        let ts_boot = Local::now().format("%H:%M:%S");
        if needs_unhide_on_start {
            logs.push_back(format!(
                "[{ts_boot}] Note: tray unavailable — showing window instead of starting minimized"
            ));
        }
        if let Some(hk) = &hotkeys {
            let replay_note = if cfg.hotkeys.toggle_replay.trim().is_empty() {
                "unbound".to_string()
            } else {
                cfg.hotkeys.toggle_replay.clone()
            };
            logs.push_back(format!(
                "[{ts_boot}] Hotkeys active: {} (record), {} (clip), {} (shot), {} (bookmark), {} (mute), {} (replay)",
                cfg.hotkeys.start_stop,
                cfg.hotkeys.save_clip,
                cfg.hotkeys.screenshot,
                cfg.hotkeys.bookmark,
                cfg.hotkeys.mute_mic,
                replay_note,
            ));
            for w in &hk.warnings {
                logs.push_back(format!("[{ts_boot}] Hotkey warning: {w}"));
            }
        } else {
            logs.push_back(format!("[{ts_boot}] Note: global hotkeys unavailable"));
        }

        // Load audio devices and verify FFmpeg/FFprobe availability off the UI thread at startup.
        let (dev_tx, dev_rx) = mpsc::channel();
        let dev_wake = Arc::clone(&wakeup);
        thread::spawn(move || {
            let _ = dev_tx.send((
                crate::audio::list_capture_devices(),
                crate::audio::list_playback_devices(),
            ));
            dev_wake();
        });

        let (ff_tx, ff_rx) = mpsc::channel();
        let ff_wake = Arc::clone(&wakeup);
        thread::spawn(move || {
            let _ = ff_tx.send(crate::ffmpeg::check_ffmpeg_tools());
            ff_wake();
        });

        let open_windows = windows_enum::list_visible_windows();
        let monitors = windows_enum::list_monitors();
        let now = Instant::now();
        let tray_present = tray.is_some();
        let norm_cfg_path = normalize_config_path(&config_path);
        let root_config_path = if norm_cfg_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("profiles"))
        {
            let root_dir = norm_cfg_path
                .parent()
                .and_then(|p| p.parent())
                .unwrap_or_else(|| Path::new("."));
            normalize_config_path(&root_dir.join("rec.toml"))
        } else {
            norm_cfg_path.clone()
        };
        let mut st = RecState {
            config_path: norm_cfg_path,
            root_config_path,
            cfg,
            kind: ActiveKind::Idle,
            proc: None,
            stopping: false,
            stop_rx: None,
            active_output: None,
            active_output_canon: None,
            hotkeys,
            active_hotkeys,
            hotkeys_suspended: false,
            ptt_tracker: crate::hotkeys::PttTracker::default(),
            pre_ptt_mic_muted: None,
            wakeup,
            main_hwnd,
            tray,
            hud: None,
            hud_flash: None,
            force_exit: false,
            telemetry: TelemetryMonitor::new(),
            last_telemetry: TelemetrySnapshot::default(),
            last_stats: ProgressStats::default(),
            last_audio_db: None,
            last_mic_db: None,
            idle_desktop_mon: None,
            idle_mic_mon: None,
            idle_mon_sig: None,
            idle_mon_retry_at: now,
            idle_preview_allowed: !minimized && !tray_present,
            last_sample: now.checked_sub(Duration::from_secs(2)).unwrap_or(now),
            last_audio_sample: now,
            started_at: now,
            last_frame_progress: now,
            last_out_time_ms: 0,
            stall_alerted: false,
            overload_since: None,
            overload_alerted: false,
            overload_last_drop_frames: 0,
            last_overload_alert: None,
            auto_armed: false,
            auto_arm_suppressed: false,
            auto_arm_fast_failures: 0,
            auto_switched_from: None,
            active_rule_exe: None,
            auto_profile_dirty_warned: false,
            broken_auto_profiles: HashSet::new(),
            unsupported_loopback_warned: false,
            last_watch_check: now.checked_sub(Duration::from_secs(5)).unwrap_or(now),
            last_disk_check: now.checked_sub(Duration::from_secs(60)).unwrap_or(now),
            last_low_disk_warn: None,
            watch_exes_text,
            logs,
            status_banner: String::new(),
            audio_devices: Vec::new(),
            playback_devices: Vec::new(),
            open_windows,
            monitors,
            media_files: Vec::new(),
            library_rev: 0,
            pinned_media: HashSet::new(),
            library_cache: super::library_scan::LibraryCache::default(),
            library_scan_gen: 0,
            library_scan_in_flight: false,
            library_rescan_pending: false,
            library_scan_rx: None,
            job_rx: None,
            job_cancel: None,
            job_progress: None,
            job_label: String::new(),
            job_queue: VecDeque::new(),
            pending_trim_compress: None,
            trim_probe_target: None,
            trim_probe_rx: None,
            trim_waveform_rx: None,
            trim_waveform_gen: 0,
            trim_waveform_cancel: None,
            probed_trim_meta: None,
            probed_trim_waveform: None,
            scrub_slot: None,
            scrub_rx: None,
            clip_rx: None,
            shot_rx: None,
            devices_rx: Some(dev_rx),
            prune_rx: None,
            ffmpeg_check_rx: Some(ff_rx),
            ffmpeg_error: None,
            thumb_tx: None,
            thumb_rx: None,
            thumb_inflight: HashSet::new(),
            meta_tx: None,
            meta_rx: None,
            meta_inflight: HashSet::new(),
            meta_attempted: HashSet::new(),
            mic_check_rx: None,
            mic_check_gen: 0,
            mic_check_stage: None,
            mic_check_cancel: None,
            mic_check_wav: None,
            pending_clip_at: None,
            saved_cfg,
            telemetry_seq: 0,
            pending_toasts: Vec::new(),
            window_hidden: minimized && tray_present,
            needs_unhide_on_start,
            exit_confirm_open: false,
            current_window_title: WINDOW_TITLE.to_string(),
            sync_ui_prefs: false,
            profiles: Vec::new(),
            session_id: 0,
        };
        let app_root = st.app_root();
        st.pinned_media = replay::load_pinned_keys(&app_root);
        st.library_cache = super::library_scan::LibraryCache::load(&app_root);
        st.refresh_profiles();
        st.refresh_library();
        st.poll_ptt_step();

        let state = Arc::new(Mutex::new(st));
        let bg_state = Arc::clone(&state);
        let bg_ctx = ctx;
        thread::spawn(move || {
            let mut last_tick = Instant::now();
            loop {
                let fast_ptt = {
                    let Ok(guard) = bg_state.lock() else {
                        break;
                    };
                    if guard.force_exit {
                        break;
                    }
                    guard.ptt_owns_mute()
                };
                thread::sleep(Duration::from_millis(if fast_ptt { 20 } else { 100 }));
                let Ok(mut guard) = bg_state.lock() else {
                    break;
                };
                if guard.force_exit {
                    break;
                }
                let mut repaint = guard.poll_ptt_step();
                if last_tick.elapsed() >= Duration::from_millis(95) {
                    last_tick = Instant::now();
                    repaint |= guard.tick_background(&bg_ctx);
                }
                if repaint {
                    bg_ctx.request_repaint();
                }
                if guard.force_exit {
                    break;
                }
            }
        });

        Self {
            state,
            ui_state: UiState {
                nav_expanded: initial_nav_expanded,
                log_open: initial_log_open,
                ..UiState::default()
            },
            last_ui_sig: None,
            last_telemetry_seq: 0,
            last_kind: ActiveKind::Idle,
            last_session_id: 0,
            last_window_title: WINDOW_TITLE.to_string(),
            last_focused: false,
        }
    }
}

impl RecState {
    pub(crate) fn log(&mut self, msg: impl Into<String>) {
        if self.logs.len() >= 500 {
            self.logs.pop_front();
        }
        let ts = Local::now().format("%H:%M:%S");
        self.logs.push_back(format!("[{ts}] {}", msg.into()));
    }

    pub(crate) fn push_toast(&mut self, msg: impl Into<String>, kind: ToastKind) {
        let now = Instant::now();
        self.pending_toasts.retain(|t| t.expires_at > now);
        self.pending_toasts.push(crate::ui::state::Toast {
            message: msg.into(),
            kind,
            expires_at: now + Duration::from_secs(4),
        });
        if self.pending_toasts.len() > 4 {
            let drop_n = self.pending_toasts.len() - 4;
            self.pending_toasts.drain(..drop_n);
        }
    }

    pub(super) fn evaluate_overload_telemetry(&mut self, now: Instant) -> bool {
        if self.kind == ActiveKind::Idle {
            self.overload_since = None;
            return false;
        }
        let speed = self.last_stats.speed;
        let cooldown_elapsed = self
            .last_overload_alert
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(30));
        if speed > 0.0 && speed < 0.92 {
            if self.overload_since.is_none() {
                self.overload_since = Some(now);
            }
        } else {
            self.overload_since = None;
            if speed >= 0.95 && self.last_overload_alert.is_some() && cooldown_elapsed {
                self.overload_alerted = false;
            }
        }
        let sustained_low_speed = self
            .overload_since
            .is_some_and(|since| now.saturating_duration_since(since) > Duration::from_secs(3));
        let drop_spike = self
            .last_stats
            .drop_frames
            .saturating_sub(self.overload_last_drop_frames)
            >= 15;
        if !cooldown_elapsed || ((!sustained_low_speed || self.overload_alerted) && !drop_spike) {
            return false;
        }
        self.overload_alerted = true;
        self.last_overload_alert = Some(now);
        self.overload_last_drop_frames = self.last_stats.drop_frames;
        let msg = if drop_spike {
            if self.last_stats.speed > 0.0 {
                format!(
                    "Encoder overload — {} dropped frames (speed {:.2}x)",
                    self.last_stats.drop_frames, self.last_stats.speed
                )
            } else {
                format!(
                    "Encoder overload — {} dropped frames",
                    self.last_stats.drop_frames
                )
            }
        } else {
            format!(
                "Encoder overload — encode speed {:.2}x (< 0.92x)",
                self.last_stats.speed
            )
        };
        self.log(msg.clone());
        self.push_toast(msg.clone(), ToastKind::Warning);
        self.flash_hud("ENC LAG");
        if let Some(t) = &self.tray {
            t.show_toast(self.cfg.output.visual_toast, "rec", &msg);
        }
        true
    }

    pub(super) fn sync_main_hwnd_and_unhide_with(
        &mut self,
        ctx: &egui::Context,
        find_hwnd: impl FnOnce(&str) -> Option<isize>,
        restore_hwnd: impl FnOnce(isize),
    ) -> bool {
        if self.main_hwnd.load(Ordering::Relaxed) == 0
            && let Some(h) = find_hwnd(&self.current_window_title)
        {
            self.main_hwnd.store(h, Ordering::Relaxed);
        }

        if self.needs_unhide_on_start {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            let h = self.main_hwnd.load(Ordering::Relaxed);
            if h != 0 {
                restore_hwnd(h);
                self.needs_unhide_on_start = false;
            }
            return true;
        }
        false
    }

    pub(super) fn sync_main_hwnd_and_unhide(&mut self, ctx: &egui::Context) -> bool {
        self.sync_main_hwnd_and_unhide_with(
            ctx,
            tray::find_window_by_title,
            tray::restore_native_window,
        )
    }

    pub(super) fn handle_tray_event(&mut self, ev: TrayEvent, ctx: &egui::Context) {
        match ev {
            TrayEvent::ShowWindow => {
                self.window_hidden = false;
                tray::restore_native_window(self.main_hwnd.load(Ordering::Relaxed));
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            TrayEvent::ToggleRecord => {
                if self.kind == ActiveKind::Idle {
                    self.start_record();
                } else if self.kind == ActiveKind::Recording {
                    self.stop_active();
                }
            }
            TrayEvent::ToggleReplay => {
                if self.kind == ActiveKind::Idle {
                    self.start_replay();
                } else if self.kind == ActiveKind::Replay {
                    self.stop_active();
                }
            }
            TrayEvent::SaveClip => {
                if matches!(self.kind, ActiveKind::Replay | ActiveKind::Recording) {
                    self.queue_clip();
                }
            }
            TrayEvent::ToggleMicMute => {
                self.toggle_mic_mute();
            }
            TrayEvent::Exit => {
                let _ = self.request_full_exit(ctx, true);
            }
        }
    }

    pub(super) fn request_full_exit(&mut self, ctx: &egui::Context, send_close_cmd: bool) -> bool {
        if self.is_config_dirty() && !self.force_exit {
            self.exit_confirm_open = true;
            self.window_hidden = false;
            tray::restore_native_window(self.main_hwnd.load(Ordering::Relaxed));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            return false;
        }
        self.exit_confirm_open = false;
        self.window_hidden = false;
        self.stop_active();
        self.force_exit = true;
        if send_close_cmd {
            tray::restore_native_window(self.main_hwnd.load(Ordering::Relaxed));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        true
    }

    /// Runs on a 100ms background thread (as well as UI wakeups) so hotkeys,
    /// tray actions, auto-arm, stall detection, and clip timers stay alive while
    /// the window is hidden to the tray.
    pub(super) fn tick_background(&mut self, ctx: &egui::Context) -> bool {
        let mut dirty = false;

        if self.sync_main_hwnd_and_unhide(ctx) {
            dirty = true;
        }
        let minimized = tray::is_window_minimized(self.main_hwnd.load(Ordering::Relaxed));

        let mut pending_audio_err: Option<String> = None;
        let mut check_overload = false;
        if let Some(p) = self.proc.as_mut() {
            match p.try_wait() {
                Ok(Some(status)) => {
                    let prev_kind = self.kind;
                    let prev_output = self.active_output.take();
                    let prev_output_for_cap = prev_output.clone();
                    let final_stats = p.stats();
                    let wall_ms = self.started_at.elapsed().as_millis() as u64;
                    let tail = p.stderr_tail();
                    let audio_err = p.take_audio_error();
                    let exited_proc = self.proc.take();
                    self.kind = ActiveKind::Idle;
                    self.active_output_canon = None;
                    self.pending_clip_at = None;
                    self.last_stats = ProgressStats::default();
                    self.last_audio_db = None;
                    self.last_mic_db = None;
                    self.overload_since = None;
                    self.overload_alerted = false;
                    self.overload_last_drop_frames = 0;
                    self.last_overload_alert = None;
                    let was_auto_armed = self.auto_armed;
                    self.auto_armed = false;
                    let mut pushed_auto_arm_pause = false;
                    if status.success() {
                        self.auto_arm_fast_failures = 0;
                        if prev_kind == ActiveKind::Recording
                            && let Some(out) = prev_output
                        {
                            let file_bytes = std::fs::metadata(&out).ok().map(|m| m.len());
                            self.log(format_session_summary(
                                &out,
                                &final_stats,
                                wall_ms,
                                file_bytes,
                            ));
                        } else {
                            self.log("FFmpeg finished cleanly");
                        }
                    } else {
                        let msg = format!("FFmpeg exited ({status})");
                        self.log(msg.clone());
                        for line in tail.into_iter().rev().take(3).rev() {
                            let safe = crate::config::redact_secret(&line, &self.cfg.stream.key);
                            self.log(format!("  {safe}"));
                        }
                        if was_auto_armed {
                            if self.started_at.elapsed() < Duration::from_secs(10) {
                                self.auto_arm_fast_failures =
                                    self.auto_arm_fast_failures.saturating_add(1);
                                if self.auto_arm_fast_failures >= 3 {
                                    self.auto_arm_suppressed = true;
                                    pushed_auto_arm_pause = true;
                                    let pause_msg = "Auto-arm paused after 3 fast FFmpeg failures";
                                    self.log(pause_msg);
                                    self.push_toast(pause_msg, ToastKind::Warning);
                                }
                            } else {
                                self.auto_arm_fast_failures = 0;
                            }
                        }
                        if !pushed_auto_arm_pause {
                            self.push_toast(msg, ToastKind::Error);
                        }
                    }
                    if let Some(err) = audio_err {
                        self.log(format!("Audio: {err}"));
                    }
                    let should_prune = prev_kind == ActiveKind::Recording
                        && self.cfg.output.max_storage_gb.is_finite()
                        && self.cfg.output.max_storage_gb > 0.0;
                    if exited_proc.is_some() || should_prune {
                        let rec_dir = self
                            .cfg
                            .resolve_output_dir(&self.cfg.output.record_dir, "recordings");
                        let clip_dir = self
                            .cfg
                            .resolve_output_dir(&self.cfg.output.clip_dir, "clips");
                        let replay_dir = self
                            .cfg
                            .resolve_output_dir(&self.cfg.output.replay_dir, "replay_buffer");
                        let max_gb = self.cfg.output.max_storage_gb;
                        let protected = self.pinned_media.clone();
                        let wake = Arc::clone(&self.wakeup);
                        let (tx, rx) = mpsc::channel();
                        self.prune_rx = Some(rx);
                        thread::spawn(move || {
                            drop(exited_proc);
                            let res = if should_prune {
                                replay::enforce_storage_cap_with_status(
                                    &rec_dir,
                                    &clip_dir,
                                    Some(&replay_dir),
                                    prev_output_for_cap.as_deref(),
                                    &protected,
                                    max_gb,
                                )
                            } else {
                                (0, false)
                            };
                            let _ = tx.send(res);
                            wake();
                        });
                    }
                    self.restore_auto_switched_profile_if_idle();
                    self.refresh_library();
                    dirty = true;
                }
                Ok(None) => {
                    self.last_stats = p.stats();
                    pending_audio_err = p.take_audio_error();
                    check_overload = true;
                    if self.last_audio_sample.elapsed() >= Duration::from_millis(80) {
                        self.last_audio_db = p.audio_peak_db();
                        self.last_mic_db = p.mic_peak_db();
                        self.last_audio_sample = Instant::now();
                        if !self.window_hidden && !minimized {
                            dirty = true;
                        }
                    }
                    if self.last_stats.out_time_ms != self.last_out_time_ms {
                        self.last_out_time_ms = self.last_stats.out_time_ms;
                        self.last_frame_progress = Instant::now();
                        self.stall_alerted = false;
                        if self.started_at.elapsed() >= Duration::from_secs(10) {
                            self.auto_arm_fast_failures = 0;
                        }
                    } else if self.started_at.elapsed() > Duration::from_secs(3)
                        && self.last_frame_progress.elapsed() > Duration::from_secs(4)
                        && !self.stall_alerted
                    {
                        self.stall_alerted = true;
                        let msg = "Capture stalled — check exclusive fullscreen";
                        self.log(msg);
                        self.push_toast(msg, ToastKind::Warning);
                        if let Some(t) = &self.tray {
                            t.show_toast(self.cfg.output.visual_toast, "rec", msg);
                        }
                        dirty = true;
                    }
                }
                Err(e) => {
                    let msg = format!("Process poll error: {e}");
                    self.log(msg.clone());
                    self.push_toast(msg, ToastKind::Error);
                    if let Some(broken_proc) = self.proc.take() {
                        thread::spawn(move || drop(broken_proc));
                    }
                    self.kind = ActiveKind::Idle;
                    self.active_output = None;
                    self.active_output_canon = None;
                    self.pending_clip_at = None;
                    self.last_stats = ProgressStats::default();
                    self.last_audio_db = None;
                    self.last_mic_db = None;
                    self.overload_since = None;
                    self.overload_alerted = false;
                    self.overload_last_drop_frames = 0;
                    self.last_overload_alert = None;
                    self.auto_armed = false;
                    self.restore_auto_switched_profile_if_idle();
                    self.refresh_library();
                    dirty = true;
                }
            }
        }
        if check_overload && self.evaluate_overload_telemetry(Instant::now()) {
            dirty = true;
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
                    self.toggle_mic_mute();
                }
                HotkeyEvent::ToggleReplay => {
                    if self.kind == ActiveKind::Idle {
                        self.start_replay();
                    } else if self.kind == ActiveKind::Replay {
                        self.stop_active();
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
            self.handle_tray_event(ev, ctx);
        }

        if let Some(rx) = &self.stop_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.stop_rx = None;
                    self.stopping = false;
                    self.active_output_canon = None;
                    if let Some(out) = res.out_path {
                        if res.kind == ActiveKind::Recording {
                            self.log(format_session_summary(
                                &out,
                                &res.stats,
                                res.wall_ms,
                                res.file_bytes,
                            ));
                        } else {
                            self.log(format!("Saved {}", out.display()));
                        }
                    } else {
                        self.log("Stopped");
                    }
                    if res.pruned > 0 {
                        self.log(format!("Pruned {} old file(s) for storage cap", res.pruned));
                    }
                    if res.over_cap_pinned {
                        self.log(
                            "Warning: storage remains over cap because pinned files are protected",
                        );
                    }
                    self.restore_auto_switched_profile_if_idle();
                    self.refresh_library();
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.stop_rx = None;
                    self.stopping = false;
                    self.active_output_canon = None;
                    self.restore_auto_switched_profile_if_idle();
                    self.refresh_library();
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.prune_rx {
            match rx.try_recv() {
                Ok((pruned, over_cap_pinned)) => {
                    self.prune_rx = None;
                    if pruned > 0 {
                        self.log(format!("Pruned {pruned} old file(s) for storage cap"));
                        self.refresh_library();
                        dirty = true;
                    }
                    if over_cap_pinned {
                        self.log(
                            "Warning: storage remains over cap because pinned files are protected",
                        );
                        dirty = true;
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.prune_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if self.pending_clip_at.is_some()
            && (!matches!(self.kind, ActiveKind::Replay | ActiveKind::Recording) || self.stopping)
        {
            self.pending_clip_at = None;
        } else if let Some(deadline) = self.pending_clip_at
            && Instant::now() >= deadline
            && self.clip_rx.is_none()
        {
            self.pending_clip_at = None;
            self.save_clip();
            dirty = true;
        }

        if let Some(rx) = &self.clip_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.clip_rx = None;
                    dirty = true;
                    match res {
                        Ok((path, pruned, over_cap_pinned)) => {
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
                            self.flash_hud("CLIP SAVED");
                            self.push_toast("Clip saved", ToastKind::Success);
                            if pruned > 0 {
                                self.log(format!("Pruned {pruned} old file(s) for storage cap"));
                            }
                            if over_cap_pinned {
                                self.log("Warning: storage remains over cap because pinned files are protected");
                            }
                            self.refresh_library();
                        }
                        Err(e) => {
                            let msg = format!("Clip save failed: {e}");
                            self.log(msg.clone());
                            self.push_toast(msg, ToastKind::Error);
                        }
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
                            self.push_toast("Screenshot saved", ToastKind::Success);
                            self.flash_hud("SCREENSHOT");
                            self.refresh_library();
                        }
                        Err(e) => {
                            let msg = format!("Screenshot failed: {e}");
                            self.log(msg.clone());
                            self.push_toast(msg, ToastKind::Error);
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.shot_rx = None;
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.mic_check_rx {
            let mut finished = false;
            loop {
                match rx.try_recv() {
                    Ok(super::MicCheckEvent::Phase(check_gen, stage, msg)) => {
                        if check_gen != self.mic_check_gen || self.kind != ActiveKind::Idle {
                            continue;
                        }
                        self.mic_check_stage = Some(stage);
                        self.status_banner = msg.to_string();
                        dirty = true;
                    }
                    Ok(super::MicCheckEvent::Done(check_gen, res)) => {
                        if check_gen != self.mic_check_gen {
                            continue;
                        }
                        finished = true;
                        self.mic_check_stage = None;
                        self.mic_check_cancel = None;
                        self.mic_check_wav = None;
                        match res {
                            Ok(()) => {
                                if self.kind == ActiveKind::Idle {
                                    self.status_banner = "Mic check complete".into();
                                    self.log("5s mic check complete");
                                    self.push_toast("Mic check complete", ToastKind::Success);
                                }
                            }
                            Err(e) => {
                                if e.contains("cancelled") {
                                    if self.kind == ActiveKind::Idle {
                                        self.status_banner = "Mic check cancelled".into();
                                        self.log("Mic check cancelled");
                                    }
                                } else if self.kind == ActiveKind::Idle {
                                    let msg = format!("Mic check failed: {e}");
                                    self.status_banner = msg.clone();
                                    self.log(msg.clone());
                                    self.push_toast(msg, ToastKind::Error);
                                }
                            }
                        }
                        dirty = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        finished = true;
                        self.mic_check_stage = None;
                        self.mic_check_cancel = None;
                        if let Some(wav) = self.mic_check_wav.take() {
                            let _ = std::fs::remove_file(wav);
                        }
                        if self.kind == ActiveKind::Idle
                            && self.status_banner == "Stopping mic check..."
                        {
                            self.status_banner = "Mic check cancelled".into();
                        }
                        dirty = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if finished {
                self.mic_check_rx = None;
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

        if let Some(rx) = &self.ffmpeg_check_rx {
            match rx.try_recv() {
                Ok(Ok(())) => {
                    self.ffmpeg_check_rx = None;
                    self.meta_attempted.clear();
                    if self.ffmpeg_error.take().is_some() {
                        self.log("FFmpeg and FFprobe are available");
                        dirty = true;
                    }
                }
                Ok(Err(msg)) => {
                    self.ffmpeg_check_rx = None;
                    if self.ffmpeg_error.as_deref() != Some(msg.as_str()) {
                        self.log(format!("FFmpeg check failed: {msg}"));
                    }
                    self.ffmpeg_error = Some(msg);
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.ffmpeg_check_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some((kind, rx)) = &self.job_rx {
            let mut job_finished = false;
            match rx.try_recv() {
                Ok(res) => {
                    let kind = *kind;
                    self.job_rx = None;
                    self.job_cancel = None;
                    self.job_progress = None;
                    self.job_label.clear();
                    job_finished = true;
                    dirty = true;
                    match res {
                        Ok(path) => {
                            let verb = match kind {
                                MediaJobKind::Compress => "Compressed",
                                MediaJobKind::Trim => "Trimmed",
                                MediaJobKind::Remux => "Remuxed",
                                MediaJobKind::Animated => "Exported",
                                MediaJobKind::Stitch => "Stitched",
                            };
                            self.log(format!("{verb} -> {}", path.display()));
                            self.push_toast(format!("{verb} complete"), ToastKind::Success);
                            self.refresh_library();
                            match kind {
                                MediaJobKind::Trim => {
                                    if let Some((mb, export_opts)) =
                                        self.pending_trim_compress.take()
                                    {
                                        let name = path
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("trimmed.mkv")
                                            .to_string();
                                        self.job_queue.push_front(
                                            super::QueuedMediaJob::Compress {
                                                path,
                                                name,
                                                mb,
                                                opts: export_opts,
                                            },
                                        );
                                    }
                                }
                                MediaJobKind::Compress => {
                                    if self.cfg.output.auto_copy_compressed {
                                        let name = path
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("compressed.mp4")
                                            .to_string();
                                        self.copy_media_to_clipboard(&path, &name);
                                    }
                                }
                                MediaJobKind::Remux
                                | MediaJobKind::Animated
                                | MediaJobKind::Stitch => {}
                            }
                        }
                        Err(e) => {
                            self.pending_trim_compress = None;
                            if e.ends_with("cancelled") {
                                self.log(e.clone());
                                self.push_toast(e, ToastKind::Info);
                            } else {
                                let msg = format!("Media job failed: {e}");
                                self.log(msg.clone());
                                self.push_toast(msg, ToastKind::Error);
                            }
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job_rx = None;
                    self.job_cancel = None;
                    self.job_progress = None;
                    self.job_label.clear();
                    self.pending_trim_compress = None;
                    self.log("Media job worker exited unexpectedly");
                    job_finished = true;
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if job_finished
                && !self.force_exit
                && self.job_rx.is_none()
                && let Some(next_job) = self.job_queue.pop_front()
            {
                self.launch_queued_job(next_job);
                dirty = true;
            }
        } else if !self.force_exit
            && let Some(next_job) = self.job_queue.pop_front()
        {
            self.launch_queued_job(next_job);
            dirty = true;
        }

        if let Some(rx) = &self.library_scan_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.library_scan_rx = None;
                    self.library_scan_in_flight = false;
                    if res.scan_gen == self.library_scan_gen {
                        self.apply_scanned_library(res.files, &res.scanned_dirs);
                        dirty = true;
                    }
                    if self.library_rescan_pending && !self.force_exit {
                        self.library_rescan_pending = false;
                        self.refresh_library();
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.library_scan_rx = None;
                    self.library_scan_in_flight = false;
                    if self.library_rescan_pending && !self.force_exit {
                        self.library_rescan_pending = false;
                        self.refresh_library();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.meta_rx {
            let mut disconnected = false;
            let mut cache_updated = false;
            loop {
                match rx.try_recv() {
                    Ok(res) => {
                        self.meta_inflight
                            .remove(&(res.canon_path.clone(), res.modified));
                        self.meta_attempted.insert((
                            res.canon_path.clone(),
                            res.file_bytes,
                            res.modified,
                        ));
                        if res.duration_s.is_some()
                            || res.width.is_some()
                            || res.height.is_some()
                            || res.audio_streams.is_some()
                        {
                            self.library_cache.upsert(
                                &res.canon_path,
                                res.file_bytes,
                                res.modified,
                                res.duration_s,
                                res.width,
                                res.height,
                                res.audio_streams,
                            );
                            cache_updated = true;
                            if let Some(dur) = res.duration_s {
                                let mut updated = false;
                                for item in &mut self.media_files {
                                    if item.canon_path == res.canon_path
                                        && item.file_bytes == res.file_bytes
                                        && item.modified == res.modified
                                        && item.duration_s.is_none()
                                    {
                                        item.duration_s = Some(dur);
                                        updated = true;
                                    }
                                }
                                if updated {
                                    self.library_rev = self.library_rev.wrapping_add(1);
                                    dirty = true;
                                }
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if cache_updated {
                let _ = self.library_cache.save(&self.app_root());
            }
            if disconnected {
                self.meta_rx = None;
                self.meta_tx = None;
                self.meta_inflight.clear();
            }
        }

        if let Some(rx) = &self.trim_probe_rx {
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    Ok(TrimProbeEvent::Metadata {
                        path,
                        duration,
                        width,
                        height,
                        audio_streams,
                    }) => {
                        if (duration.is_some()
                            || width.is_some()
                            || height.is_some()
                            || audio_streams.is_some())
                            && let Ok(meta) = std::fs::metadata(&path)
                        {
                            let canon = super::normalize_media_key(&path);
                            let modified =
                                meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                            self.library_cache.upsert(
                                &canon,
                                meta.len(),
                                modified,
                                duration,
                                width,
                                height,
                                audio_streams,
                            );
                            let _ = self.library_cache.save(&self.app_root());
                            if let Some(dur) = duration {
                                let mut updated = false;
                                for item in &mut self.media_files {
                                    if item.canon_path == canon
                                        && item.file_bytes == meta.len()
                                        && item.modified == modified
                                        && item.duration_s != Some(dur)
                                    {
                                        item.duration_s = Some(dur);
                                        updated = true;
                                    }
                                }
                                if updated {
                                    self.library_rev = self.library_rev.wrapping_add(1);
                                    dirty = true;
                                }
                            }
                        }
                        if self.trim_probe_target.as_ref() == Some(&path) {
                            self.probed_trim_meta = Some((path, duration, audio_streams));
                            dirty = true;
                        }
                    }
                    Ok(TrimProbeEvent::Waveform {
                        path,
                        wave_gen,
                        peaks,
                    }) => {
                        if wave_gen == self.trim_waveform_gen
                            && self.trim_probe_target.as_ref() == Some(&path)
                        {
                            self.probed_trim_waveform = Some((path, peaks));
                            dirty = true;
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if disconnected {
                self.trim_probe_rx = None;
            }
        }

        if let Some(rx) = &self.trim_waveform_rx {
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    Ok((path, wave_gen, peaks)) => {
                        if wave_gen == self.trim_waveform_gen
                            && self.trim_probe_target.as_ref() == Some(&path)
                        {
                            self.probed_trim_waveform = Some((path, peaks));
                            dirty = true;
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if disconnected {
                self.trim_waveform_rx = None;
            }
        }

        if (self.active_rule_exe.is_some()
            || self.auto_switched_from.is_some()
            || !self.cfg.capture.profile_rules.is_empty()
            || !self.cfg.capture.watch_exes.is_empty())
            && self.last_watch_check.elapsed() >= Duration::from_secs(3)
        {
            self.last_watch_check = Instant::now();
            let rule_still_running = self.active_rule_exe.as_ref().is_some_and(|exe| {
                self.telemetry
                    .any_process_running(std::slice::from_ref(exe))
            });
            let matched_rule_idx = if self.active_rule_exe.is_none()
                && self.auto_switched_from.is_none()
                && !self.cfg.capture.profile_rules.is_empty()
            {
                self.select_matching_profile_rule()
            } else {
                None
            };
            let watch_running = if self.active_rule_exe.is_none()
                && self.auto_switched_from.is_none()
                && !self.cfg.capture.watch_exes.is_empty()
            {
                self.telemetry
                    .any_process_running(&self.cfg.capture.watch_exes)
            } else {
                false
            };
            if self.evaluate_auto_watch_step(matched_rule_idx, rule_still_running, watch_running) {
                dirty = true;
            }
        }

        if self.cfg.output.low_disk_warning_gb > 0.0
            && self.last_disk_check.elapsed() >= Duration::from_secs(60)
        {
            self.last_disk_check = Instant::now();
            self.check_low_disk_space();
        }

        if self.kind == ActiveKind::Idle && !self.stopping && self.mic_check_rx.is_none() {
            if self.idle_preview_allowed
                && !self.window_hidden
                && !minimized
                && self.cfg.audio.enabled
            {
                self.sync_idle_monitors(true);
                if self.last_audio_sample.elapsed() >= Duration::from_millis(80)
                    && (self.idle_desktop_mon.is_some() || self.idle_mic_mon.is_some())
                {
                    let prev_audio = self.last_audio_db;
                    let prev_mic = self.last_mic_db;
                    self.last_audio_db = self.idle_desktop_mon.as_ref().map(|m| m.take_peak_db());
                    self.last_mic_db = self.idle_mic_mon.as_ref().map(|m| m.take_peak_db());
                    self.last_audio_sample = Instant::now();
                    let active_level = self.last_audio_db.is_some_and(|v| v > -59.9)
                        || self.last_mic_db.is_some_and(|v| v > -59.9);
                    let changed = self.last_audio_db != prev_audio || self.last_mic_db != prev_mic;
                    if !self.window_hidden && !minimized && (active_level || changed) {
                        dirty = true;
                    }
                }
            } else {
                self.stop_idle_monitors();
            }
        } else {
            self.stop_idle_monitors();
        }

        if let Some(t) = &self.tray {
            let mic_configured = crate::session::has_mic_configured(&self.cfg);
            let mic_muted = self.cfg.audio.mic_muted && mic_configured;
            t.set_state(tray::TrayIconState {
                recording: self.kind == ActiveKind::Recording,
                replay: self.kind == ActiveKind::Replay,
                streaming: self.kind == ActiveKind::Streaming,
                mic_muted,
                mic_configured,
                ptt_owns_mute: self.ptt_owns_mute(),
            });
        }
        self.sync_hud();

        if self.last_sample.elapsed() >= Duration::from_millis(500) {
            let pid = self.proc.as_ref().map(|p| p.pid());
            let mut snap = self.telemetry.sample(pid);
            if let Some(p) = &self.proc {
                snap = snap.with_audio_stats(p.audio_stats());
            }
            self.last_telemetry = snap;
            self.last_sample = Instant::now();
            self.telemetry_seq = self.telemetry_seq.wrapping_add(1);
            if !self.window_hidden && !minimized {
                dirty = true;
            }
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

        let _ = st.sync_main_hwnd_and_unhide(&ctx);

        let focused = ctx.input(|i| i.viewport().focused == Some(true));
        if st.window_hidden && focused && !self.last_focused {
            st.window_hidden = false;
        }
        self.last_focused = focused;

        let (close_req, ctrl_held) =
            ctx.input(|i| (i.viewport().close_requested(), i.modifiers.ctrl));
        if close_req && !st.force_exit {
            if st.tray.is_some() && !ctrl_held {
                st.window_hidden = true;
                st.exit_confirm_open = false;
                self.ui_state.capturing_hotkey = None;
                st.set_hotkeys_suspended(false);
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else if !st.request_full_exit(&ctx, false) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }

        let safe_scale = crate::ui::theme::sanitized_ui_scale(st.cfg.ui.scale);
        let ui_sig: UiStyleSig = (
            (safe_scale * 100.0).round() as u32,
            st.cfg.ui.compact,
            st.cfg.ui.light_mode,
            st.cfg.ui.accent,
        );
        let pointer_down = ctx.input(|i| i.pointer.any_down());
        let style_changed = self.last_ui_sig != Some(ui_sig);
        if style_changed {
            let scale_changed_only = self.last_ui_sig.is_some_and(|prev| {
                prev.0 != ui_sig.0 && prev.1 == ui_sig.1 && prev.2 == ui_sig.2 && prev.3 == ui_sig.3
            });
            if !pointer_down || !scale_changed_only {
                let effective_scale = if pointer_down {
                    self.last_ui_sig
                        .map(|p| p.0 as f32 / 100.0)
                        .unwrap_or(safe_scale)
                } else {
                    safe_scale
                };
                let mut ui_cfg = st.cfg.ui.clone();
                ui_cfg.scale = effective_scale;
                crate::ui::theme::apply_material_theme(&ctx, &ui_cfg);
                if !pointer_down {
                    self.last_ui_sig = Some(ui_sig);
                } else if let Some(prev) = self.last_ui_sig.as_mut() {
                    prev.1 = ui_sig.1;
                    prev.2 = ui_sig.2;
                    prev.3 = ui_sig.3;
                } else {
                    self.last_ui_sig = Some((
                        (effective_scale.clamp(0.80, 1.75) * 100.0).round() as u32,
                        ui_sig.1,
                        ui_sig.2,
                        ui_sig.3,
                    ));
                }
                ctx.request_repaint();
            }
        }

        let desired_title = if st.cfg.ui.title_stats && st.kind != ActiveKind::Idle {
            let tag = match st.kind {
                ActiveKind::Recording => "REC",
                ActiveKind::Replay => "BUF",
                ActiveKind::Streaming => "LIVE",
                ActiveKind::Idle => "",
            };
            format!(
                "[{tag} {} | {:.1} fps | {:.1} Mbps] {WINDOW_TITLE}",
                format_elapsed(st.last_stats.out_time_ms),
                st.last_stats.fps,
                st.last_stats.bitrate_kbps / 1000.0
            )
        } else {
            WINDOW_TITLE.to_string()
        };
        if desired_title != self.last_window_title {
            self.last_window_title = desired_title.clone();
            st.current_window_title = desired_title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired_title));
        }

        if st.sync_ui_prefs {
            st.sync_ui_prefs = false;
            self.ui_state.nav_expanded = st.cfg.ui.nav_expanded;
            self.ui_state.log_open = st.cfg.ui.log_open;
        }

        if st.session_id != self.last_session_id
            || (st.kind == ActiveKind::Idle && self.last_kind != ActiveKind::Idle)
        {
            self.ui_state.clear_live_telemetry();
        }
        self.last_kind = st.kind;
        self.last_session_id = st.session_id;

        if st.telemetry_seq != self.last_telemetry_seq {
            self.last_telemetry_seq = st.telemetry_seq;
            if st.kind != ActiveKind::Idle {
                self.ui_state
                    .push_telemetry_sample(st.last_stats.fps, st.last_stats.bitrate_kbps);
            }
        }

        apply_probed_trim_results(&mut st, &mut self.ui_state);
        while let Some(res) = st.poll_trim_scrub() {
            if self.ui_state.trim_target.as_ref() == Some(&res.path)
                && let Some((w, h, bytes)) = res.rgba
                && w > 0
                && h > 0
                && w.checked_mul(h).and_then(|n| n.checked_mul(4)) == Some(bytes.len())
            {
                let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &bytes);
                let tex = ctx.load_texture("trim_scrub", img, egui::TextureOptions::LINEAR);
                self.ui_state.trim_preview_tex = Some((res.path, res.sec, res.label, tex));
            }
        }
        while let Some(res) = st.poll_thumbnail_result() {
            let tex = res.rgba.and_then(|(w, h, bytes)| {
                (w > 0
                    && h > 0
                    && w.checked_mul(h).and_then(|n| n.checked_mul(4)) == Some(bytes.len()))
                .then(|| {
                    let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &bytes);
                    ctx.load_texture(
                        format!("thumb:{}", res.canon_path.display()),
                        img,
                        egui::TextureOptions::LINEAR,
                    )
                })
            });
            self.ui_state
                .insert_thumbnail((res.canon_path, res.modified), tex);
        }
        for toast in st.pending_toasts.drain(..) {
            self.ui_state.push_toast_entry(toast);
        }
        let now = Instant::now();
        self.ui_state.toasts.retain(|t| t.expires_at > now);

        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false))
            || tray::is_window_minimized(st.main_hwnd.load(Ordering::Relaxed));
        let preview_allowed = !st.window_hidden
            && !minimized
            && self.ui_state.tab == Tab::Recorder
            && st.cfg.audio.enabled
            && st.kind == ActiveKind::Idle
            && !st.stopping;
        st.idle_preview_allowed = preview_allowed;

        let meter_now = Instant::now();
        self.ui_state
            .desktop_meter
            .update(st.last_audio_db.unwrap_or(-60.0), meter_now);
        self.ui_state
            .mic_meter
            .update(st.last_mic_db.unwrap_or(-60.0), meter_now);

        let meters_decaying = st.kind != ActiveKind::Idle
            || self.ui_state.desktop_meter.level_db > -59.9
            || self.ui_state.mic_meter.level_db > -59.9
            || self.ui_state.desktop_meter.peak_db > -59.9
            || self.ui_state.mic_meter.peak_db > -59.9
            || self.ui_state.desktop_meter.clip_until.is_some()
            || self.ui_state.mic_meter.clip_until.is_some();
        crate::ui::schedule_adaptive_repaint(
            &ctx,
            st.kind,
            !self.ui_state.toasts.is_empty() || st.job_rx.is_some(),
            meters_decaying,
            minimized || st.window_hidden,
        );

        let focused_now = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if !focused_now || self.ui_state.tab != Tab::Settings || st.exit_confirm_open {
            self.ui_state.capturing_hotkey = None;
        }
        handle_gui_shortcuts(&ctx, &mut st, &mut self.ui_state);
        crate::ui::library::handle_trim_keyboard_shortcuts(&ctx, &mut st, &mut self.ui_state);
        crate::ui::draw(&mut st, &mut self.ui_state, &ctx, ui);
        if self.ui_state.trim_target.is_none() {
            st.clear_trim_probe_state();
        }
        if let Some((path, _, _, due)) = &self.ui_state.trim_preview_pending {
            if self.ui_state.trim_target.as_ref() != Some(path) {
                self.ui_state.trim_preview_pending = None;
            } else {
                let now_scrub = Instant::now();
                if now_scrub >= *due {
                    if let Some((path, sec, label, _)) = self.ui_state.trim_preview_pending.take() {
                        st.request_trim_scrub(path, sec, label);
                    }
                } else if !(minimized || st.window_hidden) {
                    ctx.request_repaint_after(due.saturating_duration_since(now_scrub));
                }
            }
        }
        st.set_hotkeys_suspended(self.ui_state.capturing_hotkey.is_some());
        if st.exit_confirm_open {
            egui::Window::new("Unsaved Settings")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    ui.label("You have unsaved settings changes. Save before exiting?");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save & Exit").clicked() {
                            self.ui_state.capturing_hotkey = None;
                            st.set_hotkeys_suspended(false);
                            st.update_watch_exes_from_text();
                            st.save_config();
                            if !st.is_config_dirty() {
                                st.exit_confirm_open = false;
                                st.force_exit = true;
                                st.stop_active();
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            } else {
                                st.exit_confirm_open = false;
                            }
                        }
                        if ui.button("Discard & Exit").clicked() {
                            st.exit_confirm_open = false;
                            st.force_exit = true;
                            st.stop_active();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Cancel").clicked() {
                            st.exit_confirm_open = false;
                        }
                    });
                });
        }
        if st.hud.is_some() {
            st.push_hud_snapshot_if_running();
        }

        let post_ui_sig: UiStyleSig = (
            (crate::ui::theme::sanitized_ui_scale(st.cfg.ui.scale) * 100.0).round() as u32,
            st.cfg.ui.compact,
            st.cfg.ui.light_mode,
            st.cfg.ui.accent,
        );
        if post_ui_sig != ui_sig || st.sync_ui_prefs {
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let (
            proc_to_stop,
            prev_kind,
            active_out,
            rec_dir,
            clip_dir,
            replay_dir,
            max_gb,
            protected,
            pending_stop,
            pending_job,
            pending_clip,
            pending_prune,
            pending_mic_check,
            mic_check_wav,
            idle_desk,
            idle_mic,
            hud_handle,
            hotkeys,
            tray,
        ) = if let Ok(mut st) = self.state.lock() {
            st.force_exit = true;
            let prev_kind = st.kind;
            let p = st.proc.take();
            let active_out = st.active_output.take();
            let rx = st.stop_rx.take();
            st.job_queue.clear();
            st.pending_trim_compress = None;
            if let Some(cancel) = st.job_cancel.take() {
                cancel.store(true, Ordering::Relaxed);
            }
            if let Some(cancel) = st.mic_check_cancel.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            crate::audio::stop_wav_playback();
            let mic_check_wav = st.mic_check_wav.take();
            let pending_mic_check = st.mic_check_rx.take();
            st.mic_check_stage = None;
            let job_rx = st.job_rx.take().map(|(_, rx)| rx);
            let clip_rx = st.clip_rx.take();
            let pending_prune = st.prune_rx.take();
            if let Some(slot) = st.scrub_slot.take() {
                if let Ok(mut guard) = slot.0.lock() {
                    guard.1 = true;
                }
                slot.1.notify_all();
            }
            let _ = st.scrub_rx.take();
            let idle_desk = st.idle_desktop_mon.take();
            let idle_mic = st.idle_mic_mon.take();
            if let Some(m) = &idle_desk {
                m.request_stop();
            }
            if let Some(m) = &idle_mic {
                m.request_stop();
            }
            st.idle_mon_sig = None;
            st.thumb_tx = None;
            st.thumb_rx = None;
            st.thumb_inflight.clear();
            st.meta_tx = None;
            st.meta_rx = None;
            st.meta_inflight.clear();
            st.meta_attempted.clear();
            if let Some(cancel) = st.trim_waveform_cancel.take() {
                cancel.store(true, Ordering::Relaxed);
            }
            let rec_dir = st
                .cfg
                .resolve_output_dir(&st.cfg.output.record_dir, "recordings");
            let clip_dir = st.cfg.resolve_output_dir(&st.cfg.output.clip_dir, "clips");
            let replay_dir = st
                .cfg
                .resolve_output_dir(&st.cfg.output.replay_dir, "replay_buffer");
            let max_gb = st.cfg.output.max_storage_gb;
            let protected = st.pinned_media.clone();
            st.main_hwnd.store(0, Ordering::Release);
            st.kind = ActiveKind::Idle;
            let hotkeys = st.hotkeys.take();
            let tray = st.tray.take();
            let hud_handle = st.hud.take();
            (
                p,
                prev_kind,
                active_out,
                rec_dir,
                clip_dir,
                replay_dir,
                max_gb,
                protected,
                rx,
                job_rx,
                clip_rx,
                pending_prune,
                pending_mic_check,
                mic_check_wav,
                idle_desk,
                idle_mic,
                hud_handle,
                hotkeys,
                tray,
            )
        } else {
            return;
        };
        drop(hud_handle);
        drop(hotkeys);
        drop(tray);
        drop(idle_desk);
        drop(idle_mic);
        if let Some(mut p) = proc_to_stop {
            let _ = p.stop(Duration::from_secs(5));
            if prev_kind == ActiveKind::Recording && max_gb.is_finite() && max_gb > 0.0 {
                let _ = replay::enforce_storage_cap(
                    &rec_dir,
                    &clip_dir,
                    Some(&replay_dir),
                    active_out.as_deref(),
                    &protected,
                    max_gb,
                );
            }
        }
        if let Some(rx) = pending_stop {
            let _ = rx.recv_timeout(Duration::from_secs(6));
        }
        if let Some(rx) = pending_job {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
        if let Some(rx) = pending_clip {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
        if let Some(rx) = pending_prune {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
        if let Some(rx) = pending_mic_check {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match rx.recv_timeout(remaining) {
                    Ok(_) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected)
                    | Err(mpsc::RecvTimeoutError::Timeout) => break,
                }
            }
        }
        if let Some(wav) = mic_check_wav {
            let _ = std::fs::remove_file(wav);
        }
    }
}

pub(super) fn apply_probed_trim_results(
    st: &mut RecState,
    ui_state: &mut crate::ui::state::UiState,
) {
    if let Some((target, duration_opt, audio_streams)) = st.probed_trim_meta.take()
        && ui_state.trim_target.as_ref() == Some(&target)
    {
        ui_state.trim_audio_streams = audio_streams;
        if let Some(secs) = duration_opt.filter(|s| s.is_finite() && *s > 0.1) {
            let dur = secs.clamp(0.1, 86400.0);
            ui_state.trim_duration = Some(dur);
            if !ui_state.trim_end_edited {
                ui_state.trim_end = dur;
            } else {
                ui_state.trim_end = ui_state.trim_end.clamp(0.1, dur);
            }
            ui_state.trim_start = ui_state
                .trim_start
                .clamp(0.0, (ui_state.trim_end - 0.1).max(0.0));
        }
    }
    if let Some((target, peaks)) = st.probed_trim_waveform.take()
        && ui_state.trim_target.as_ref() == Some(&target)
    {
        ui_state.trim_waveform = peaks;
    }
}

pub(super) fn format_session_summary(
    out_path: &Path,
    stats: &ProgressStats,
    wall_ms: u64,
    file_bytes: Option<u64>,
) -> String {
    let dur_ms = if stats.out_time_ms > 0 {
        stats.out_time_ms
    } else {
        wall_ms
    };
    let dur_str = format_elapsed(dur_ms);
    let dur_s = dur_ms as f64 / 1000.0;
    let avg_fps = if stats.frames > 0 && dur_s > 0.05 {
        stats.frames as f64 / dur_s
    } else {
        stats.fps
    };
    let total_bytes = file_bytes.unwrap_or(stats.total_bytes);
    let avg_mbps = if total_bytes > 0 && dur_s > 0.05 {
        (total_bytes as f64 * 8.0) / (dur_s * 1_000_000.0)
    } else {
        stats.bitrate_kbps / 1000.0
    };
    let size_mb = total_bytes as f64 / (1024.0 * 1024.0);
    format!(
        "Saved {} ({dur_str}, avg {avg_fps:.1} fps, avg {avg_mbps:.1} Mbps, {size_mb:.1} MB)",
        out_path.display()
    )
}

pub(super) fn handle_gui_shortcuts(
    ctx: &egui::Context,
    st: &mut RecState,
    ui_state: &mut crate::ui::state::UiState,
) {
    if ui_state.capturing_hotkey.is_some() || st.exit_confirm_open {
        return;
    }
    let mut save_requested = false;
    let mut focus_search = false;
    let mut target_tab: Option<crate::ui::state::Tab> = None;

    ctx.input_mut(|i| {
        i.events.retain(|ev| {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = ev
            else {
                return true;
            };
            if !modifiers.ctrl || modifiers.alt || modifiers.shift {
                return true;
            }
            match key {
                egui::Key::S => {
                    save_requested = true;
                    false
                }
                egui::Key::F => {
                    focus_search = true;
                    false
                }
                egui::Key::Num1 => {
                    target_tab = Some(crate::ui::state::Tab::Recorder);
                    false
                }
                egui::Key::Num2 => {
                    target_tab = Some(crate::ui::state::Tab::Library);
                    false
                }
                egui::Key::Num3 => {
                    target_tab = Some(crate::ui::state::Tab::Settings);
                    false
                }
                _ => true,
            }
        });
    });

    if let Some(tab) = target_tab {
        crate::ui::navigation::switch_tab(st, ui_state, tab);
    }
    if focus_search {
        if ui_state.tab != crate::ui::state::Tab::Library {
            crate::ui::navigation::switch_tab(st, ui_state, crate::ui::state::Tab::Library);
        }
        ui_state.focus_library_search = true;
    }
    if save_requested {
        st.update_watch_exes_from_text();
        st.save_config();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ActiveKind, MicCheckEvent, MicCheckStage, RecState, normalize_media_key};
    use crate::config::Config;
    use crate::ui::state::ToastKind;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn cancel_mic_check_clears_state_and_sets_cancelled_banner() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        let (tx, rx) = std::sync::mpsc::channel::<MicCheckEvent>();
        let cancel = Arc::new(AtomicBool::new(false));
        st.mic_check_gen = 3;
        st.mic_check_rx = Some(rx);
        st.mic_check_stage = Some(MicCheckStage::Playing);
        st.mic_check_cancel = Some(Arc::clone(&cancel));
        st.mic_check_wav = Some(PathBuf::from("dummy_mic_check.wav"));

        st.cancel_mic_check();

        assert!(cancel.load(Ordering::SeqCst));
        assert!(st.mic_check_rx.is_some());
        assert!(st.mic_check_wav.is_none());
        assert_eq!(st.status_banner, "Stopping mic check...");

        tx.send(MicCheckEvent::Done(3, Err("Mic check cancelled".into())))
            .unwrap();
        let ctx = eframe::egui::Context::default();
        st.tick_background(&ctx);

        assert!(st.mic_check_rx.is_none());
        assert!(st.mic_check_stage.is_none());
        assert!(st.mic_check_cancel.is_none());
        assert_eq!(st.status_banner, "Mic check cancelled");
    }

    #[test]
    fn late_mic_check_cancel_does_not_overwrite_banner_during_active_capture() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        let (tx, rx) = std::sync::mpsc::channel::<MicCheckEvent>();
        let cancel = Arc::new(AtomicBool::new(false));
        st.kind = ActiveKind::Recording;
        st.status_banner = "Recording".into();
        st.mic_check_gen = 4;
        st.mic_check_rx = Some(rx);
        st.mic_check_stage = Some(MicCheckStage::Recording);
        st.mic_check_cancel = Some(Arc::clone(&cancel));

        tx.send(MicCheckEvent::Done(4, Err("Mic check cancelled".into())))
            .unwrap();
        let ctx = eframe::egui::Context::default();
        st.tick_background(&ctx);

        assert!(st.mic_check_rx.is_none());
        assert!(st.mic_check_stage.is_none());
        assert!(st.mic_check_cancel.is_none());
        assert_eq!(st.status_banner, "Recording");
    }

    #[test]
    fn sync_idle_monitors_stops_during_mic_check_and_resyncs_live_params() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.cfg.audio.enabled = true;
        st.cfg.audio.desktop_loopback = true;
        st.cfg.audio.device = "USB Mic".into();

        // When mic_check_rx is active, sync_idle_monitors must stop/stay stopped.
        let (_tx, rx) = std::sync::mpsc::channel::<MicCheckEvent>();
        st.mic_check_rx = Some(rx);
        st.idle_desktop_mon = Some(crate::audio::WasapiPipe::for_live_test(false, 0.0, -40.0));
        st.sync_idle_monitors(true);
        assert!(st.idle_desktop_mon.is_none());

        // When mic_check_rx is None and monitors exist for the current sig, sync live params.
        st.mic_check_rx = None;
        let sig = super::super::IdleMonitorSig::from_cfg_with_rule(&st.cfg, None);
        st.idle_mon_sig = Some(sig);
        st.idle_desktop_mon = Some(crate::audio::WasapiPipe::for_live_test(false, 0.0, -40.0));
        st.idle_mic_mon = Some(crate::audio::WasapiPipe::for_live_test(false, 0.0, -40.0));

        st.cfg.audio.desktop_gain_db = -6.0;
        st.cfg.audio.mic_muted = true;
        st.cfg.audio.mic_gain_db = 4.5;
        st.cfg.audio.mic_gate_db = -32.0;

        st.sync_idle_monitors(true);

        let desk = st.idle_desktop_mon.as_ref().unwrap();
        assert!((desk.gain_db() - (-6.0)).abs() < 1e-5);
        let mic = st.idle_mic_mon.as_ref().unwrap();
        assert!(mic.is_muted());
        assert!((mic.gain_db() - 4.5).abs() < 1e-5);
        assert!((mic.gate_db() - (-32.0)).abs() < 1e-5);
    }

    #[test]
    fn rename_and_delete_refuse_active_output_canon() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        let active_path = PathBuf::from("recordings/active_session.mkv");
        st.active_output_canon = Some(normalize_media_key(&active_path));

        assert!(st.rename_media_file(&active_path, "renamed").is_none());
        assert!(!st.delete_media_file(&active_path, "active_session.mkv"));
        assert_eq!(st.pending_toasts.len(), 2);
        assert!(
            st.pending_toasts
                .iter()
                .all(|t| t.kind == ToastKind::Warning)
        );
    }

    #[test]
    fn queue_clip_with_post_clip_delay_flashes_hud_and_pushes_toast() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.kind = ActiveKind::Recording;
        st.cfg.output.post_clip_seconds = 5;

        st.queue_clip();

        assert!(st.pending_clip_at.is_some());
        assert_eq!(
            st.hud_flash.as_ref().map(|(msg, _)| msg.as_str()),
            Some("CLIP IN 5S")
        );
        assert!(
            st.pending_toasts
                .iter()
                .any(|t| t.kind == ToastKind::Info && t.message.contains("5s"))
        );
    }

    #[test]
    fn hdr_auto_tonemap_warns_once_and_leaves_saved_cfg_clean() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.monitors = vec![crate::windows_enum::MonitorEntry {
            index: 0,
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            is_primary: true,
            is_hdr_active: true,
            name: "\\\\.\\DISPLAY1".into(),
        }];
        st.cfg.capture.monitor_index = 0;
        st.cfg.capture.hdr_tonemap = false;
        st.cfg.capture.hdr_passthrough = false;

        let warned = std::sync::atomic::AtomicBool::new(false);
        st.warn_if_hdr_auto_tonemap_with(&warned);
        assert_eq!(
            st.pending_toasts
                .iter()
                .filter(|t| t.kind == ToastKind::Warning && t.message.contains("auto-tonemapping"))
                .count(),
            1
        );
        assert!(!st.saved_cfg.capture.hdr_tonemap);
        assert!(!st.cfg.capture.hdr_tonemap);

        // Second call is rate-limited while HDR remains active.
        st.warn_if_hdr_auto_tonemap_with(&warned);
        assert_eq!(
            st.pending_toasts
                .iter()
                .filter(|t| t.kind == ToastKind::Warning && t.message.contains("auto-tonemapping"))
                .count(),
            1
        );
    }
}
