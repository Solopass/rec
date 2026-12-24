use super::{
    ActiveKind, IdleMonitorSig, MediaFile, MediaJobKind, MicCheckEvent, MicCheckStage, RecState,
    ScrubJob, ScrubResult, StopResult, ThumbJob, ThumbResult, TrimProbeEvent, move_to_recycle_bin,
    normalize_media_key, open_in_shell,
};
use crate::audio::{WasapiPipe, WasapiRole};
use crate::compress::{AnimatedFormat, AudioTrackSelect, ExportAspect, ExportOptions};
use crate::config::Config;
use crate::ffmpeg::{self, FfmpegProcess, ProgressStats, RunMode};
use crate::replay;
use crate::session;
use crate::tray::{self, CueKind};
use crate::ui::state::ToastKind;
use eframe::egui;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

impl RecState {
    pub(crate) fn flash_hud(&mut self, msg: &str) {
        self.hud_flash = Some((
            msg.to_string(),
            Instant::now() + Duration::from_millis(2500),
        ));
        self.sync_hud();
    }

    pub(crate) fn sync_hud(&mut self) {
        if !self.cfg.ui.hud_enabled {
            self.hud = None;
            return;
        }
        if self.hud.is_none() {
            match crate::hud::HudHandle::start() {
                Ok(h) => self.hud = Some(h),
                Err(e) => {
                    let msg = format!("In-game HUD init failed: {e}");
                    self.log(msg.clone());
                    self.push_toast(msg, ToastKind::Error);
                    self.cfg.ui.hud_enabled = false;
                    return;
                }
            }
        }
        self.push_hud_snapshot_if_running();
    }

    pub(crate) fn push_hud_snapshot_if_running(&mut self) {
        let Some(h) = &self.hud else {
            return;
        };
        let now = Instant::now();
        if let Some((_, exp)) = &self.hud_flash
            && *exp <= now
        {
            self.hud_flash = None;
        }
        let mon = self
            .monitors
            .iter()
            .find(|m| m.index == self.cfg.ui.hud_monitor_index)
            .or_else(|| self.monitors.iter().find(|m| m.is_primary))
            .or_else(|| self.monitors.first());
        let monitor_rect = mon
            .map(|m| crate::hud::MonitorRect {
                left: m.left,
                top: m.top,
                width: m.width,
                height: m.height,
            })
            .unwrap_or_default();
        let elapsed_label = if matches!(self.kind, ActiveKind::Recording | ActiveKind::Streaming) {
            super::format_elapsed(self.last_stats.out_time_ms)
        } else {
            String::new()
        };
        let dpi_scale = mon
            .map(|m| {
                if m.height >= 2160 {
                    (m.height as f32 / 1440.0).clamp(1.0, 2.5)
                } else {
                    1.0
                }
            })
            .unwrap_or(1.0);
        h.update(crate::hud::HudSnapshot {
            kind: self.kind,
            mic_muted: self.cfg.audio.mic_muted,
            mic_configured: session::has_mic_configured(&self.cfg),
            elapsed_label,
            flash: self.hud_flash.clone(),
            visible: self.cfg.ui.hud_enabled,
            show_when_idle: self.cfg.ui.hud_show_when_idle,
            corner: self.cfg.ui.hud_corner,
            opacity: self.cfg.ui.hud_opacity,
            dpi_scale,
            monitor_rect,
        });
    }

    pub(crate) fn stop_idle_monitors(&mut self) {
        if let Some(m) = &self.idle_desktop_mon {
            m.request_stop();
        }
        if let Some(m) = &self.idle_mic_mon {
            m.request_stop();
        }
        self.idle_desktop_mon.take();
        self.idle_mic_mon.take();
        self.idle_mon_sig = None;
        if self.kind == ActiveKind::Idle {
            self.last_audio_db = None;
            self.last_mic_db = None;
        }
    }

    pub(crate) fn sync_idle_monitors(&mut self, allowed: bool) {
        self.idle_preview_allowed = allowed;
        let should_run = allowed
            && self.kind == ActiveKind::Idle
            && !self.stopping
            && !self.window_hidden
            && self.mic_check_rx.is_none()
            && self.cfg.audio.enabled;
        if !should_run {
            self.stop_idle_monitors();
            return;
        }
        let sig = IdleMonitorSig::from_cfg_with_rule(&self.cfg, self.active_rule_exe.as_deref());
        if self.idle_mon_sig.as_ref() != Some(&sig) {
            let had_sig = self.idle_mon_sig.is_some();
            self.stop_idle_monitors();
            self.idle_mon_sig = Some(sig.clone());
            let now = Instant::now();
            if had_sig && now >= self.idle_mon_retry_at {
                self.idle_mon_retry_at = now;
            }
        }

        if self
            .idle_desktop_mon
            .as_ref()
            .is_some_and(|m| m.is_finished())
        {
            self.idle_desktop_mon = None;
            self.last_audio_db = None;
            self.idle_mon_retry_at = Instant::now() + Duration::from_secs(3);
        }
        if self.idle_mic_mon.as_ref().is_some_and(|m| m.is_finished()) {
            self.idle_mic_mon = None;
            self.last_mic_db = None;
            self.idle_mon_retry_at = Instant::now() + Duration::from_secs(3);
        }

        if Instant::now() >= self.idle_mon_retry_at {
            if sig.desktop_loopback && self.idle_desktop_mon.is_none() {
                if sig.desktop_mode != crate::config::DesktopAudioMode::AllDesktop
                    && !sig.desktop_target_exe.is_empty()
                {
                    self.warn_if_process_loopback_unsupported();
                }
                let (role, _) = crate::audio::desktop_loopback_role_for(
                    &self.cfg.audio,
                    &self.cfg.capture,
                    self.active_rule_exe.as_deref(),
                );
                match WasapiPipe::start_monitor(role) {
                    Ok(m) => self.idle_desktop_mon = Some(m),
                    Err(_) => {
                        self.idle_mon_retry_at = Instant::now() + Duration::from_secs(3);
                    }
                }
            }
            if let Some(mic_name) = &sig.mic_device
                && self.idle_mic_mon.is_none()
            {
                let role = WasapiRole::Microphone {
                    device_name: mic_name.clone(),
                    mono: sig.mic_mono,
                    muted: self.cfg.audio.mic_muted,
                    gain_db: self.cfg.audio.mic_gain_db,
                    gate_db: self.cfg.audio.mic_gate_db,
                };
                match WasapiPipe::start_monitor(role) {
                    Ok(m) => self.idle_mic_mon = Some(m),
                    Err(_) => {
                        self.idle_mon_retry_at = Instant::now() + Duration::from_secs(3);
                    }
                }
            }
        }
        if let Some(m) = &self.idle_desktop_mon {
            m.set_gain_db(self.cfg.audio.desktop_gain_db);
        }
        if let Some(m) = &self.idle_mic_mon {
            m.set_muted(self.cfg.audio.mic_muted);
            m.set_gain_db(self.cfg.audio.mic_gain_db);
            m.set_gate_db(self.cfg.audio.mic_gate_db);
        }
    }

    fn warn_if_process_loopback_unsupported(&mut self) {
        if self.cfg.audio.desktop_mode == crate::config::DesktopAudioMode::AllDesktop {
            self.unsupported_loopback_warned = false;
            return;
        }
        if self.cfg.audio.enabled
            && self.cfg.audio.desktop_loopback
            && !self.cfg.audio.desktop_target_exe.trim().is_empty()
            && !crate::audio::is_process_loopback_supported()
            && !self.unsupported_loopback_warned
        {
            self.unsupported_loopback_warned = true;
            let msg = "Per-app WASAPI loopback requires Windows 10 20348+ / Windows 11 — falling back to All Desktop";
            self.log(msg);
            self.push_toast(msg, ToastKind::Warning);
        }
    }

    fn warn_if_process_loopback_unresolved(&mut self) {
        if self.cfg.audio.enabled
            && self.cfg.audio.desktop_loopback
            && self.cfg.audio.desktop_mode != crate::config::DesktopAudioMode::AllDesktop
            && crate::audio::is_process_loopback_supported()
        {
            let (role, warn) = crate::audio::desktop_loopback_role_for(
                &self.cfg.audio,
                &self.cfg.capture,
                self.active_rule_exe.as_deref(),
            );
            if matches!(
                role,
                WasapiRole::DesktopLoopback {
                    process_mode: None,
                    ..
                }
            ) {
                let msg = warn.unwrap_or(
                    "Per-app WASAPI loopback target could not be resolved — falling back to All Desktop",
                );
                self.log(msg);
                self.push_toast(msg, ToastKind::Warning);
            }
        }
    }

    pub(crate) fn warn_if_hdr_auto_tonemap(&mut self) {
        self.monitors = crate::windows_enum::list_monitors();
        static HDR_AUTO_TONEMAP_WARNED: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        self.warn_if_hdr_auto_tonemap_with(&HDR_AUTO_TONEMAP_WARNED);
    }

    pub(crate) fn warn_if_hdr_auto_tonemap_with(&mut self, warned: &std::sync::atomic::AtomicBool) {
        if self.monitors.is_empty() {
            self.monitors = crate::windows_enum::list_monitors();
        }
        let hdr_active =
            crate::windows_enum::monitor_hdr_active(&self.monitors, self.cfg.capture.monitor_index);
        if hdr_active && !self.cfg.capture.hdr_tonemap && !self.cfg.capture.hdr_passthrough {
            if !warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
                let msg = "HDR is active on target monitor — auto-tonemapping HDR to SDR to prevent color wrap-around";
                self.log(msg);
                self.push_toast(msg, ToastKind::Warning);
            }
        } else {
            warned.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn start_record(&mut self) {
        if self.proc.is_some() || self.stopping {
            return;
        }
        self.check_low_disk_space();
        self.cancel_mic_check_for_capture();
        self.stop_idle_monitors();
        self.warn_if_process_loopback_unsupported();
        self.warn_if_process_loopback_unresolved();
        self.warn_if_hdr_auto_tonemap();
        let out = match session::make_recording_path(&self.cfg) {
            Ok(p) => p,
            Err(msg) => {
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
                return;
            }
        };
        match FfmpegProcess::spawn_with_active_rule(
            &self.cfg,
            RunMode::Record {
                output_path: out.clone(),
            },
            self.active_rule_exe.as_deref(),
        ) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                if let Some(t) = &self.tray {
                    t.show_toast(self.cfg.output.visual_toast, "rec", "Recording started");
                }
                self.log(format!("Recording -> {}", out.display()));
                self.active_output_canon = Some(normalize_media_key(&out));
                self.active_output = Some(out);
                self.proc = Some(p);
                self.kind = ActiveKind::Recording;
                self.reset_session_monitors();
            }
            Err(e) => {
                let msg = format!("Failed to start ffmpeg: {e}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
            }
        }
    }

    pub(crate) fn start_replay(&mut self) {
        if self.proc.is_some() || self.stopping {
            return;
        }
        self.check_low_disk_space();
        self.cancel_mic_check_for_capture();
        self.stop_idle_monitors();
        self.warn_if_process_loopback_unsupported();
        self.warn_if_process_loopback_unresolved();
        self.warn_if_hdr_auto_tonemap();
        let replay_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.replay_dir, "replay_buffer");
        if let Err(e) = fs::create_dir_all(&replay_dir) {
            let msg = format!("Error creating {}: {e}", replay_dir.display());
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Error);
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
        match FfmpegProcess::spawn_with_active_rule(
            &self.cfg,
            mode,
            self.active_rule_exe.as_deref(),
        ) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                self.log(format!(
                    "Replay buffer started ({}s rolling)",
                    self.cfg.output.replay_buffer_seconds
                ));
                self.active_output = None;
                self.active_output_canon = None;
                self.proc = Some(p);
                self.kind = ActiveKind::Replay;
                self.reset_session_monitors();
            }
            Err(e) => {
                let msg = format!("Failed to start replay buffer: {e}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
            }
        }
    }

    pub(crate) fn start_stream(&mut self) {
        if self.proc.is_some() || self.stopping {
            return;
        }
        if !crate::config::is_valid_rtmp_url(&self.cfg.stream.rtmp_url) {
            let msg = "Stream URL is invalid — must start with rtmp:// or rtmps://";
            self.log(msg);
            self.push_toast(msg, ToastKind::Error);
            return;
        }
        if self.cfg.stream.key.trim().is_empty() {
            let msg = "Stream key is empty — set it in Settings";
            self.log(msg);
            self.push_toast(msg, ToastKind::Warning);
            return;
        }
        if self.cfg.stream.key.trim().chars().any(char::is_whitespace) {
            let msg = "Stream key must not contain whitespace";
            self.log(msg);
            self.push_toast(msg, ToastKind::Error);
            return;
        }
        if !self.cfg.stream.output_resolution.trim().is_empty()
            && crate::config::parse_resolution(&self.cfg.stream.output_resolution).is_none()
        {
            let msg = format!(
                "Stream resolution '{}' is invalid (expected WxH with even dimensions, e.g. 1280x720)",
                self.cfg.stream.output_resolution
            );
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Error);
            return;
        }
        if self.cfg.stream.output_fps != 0 && !(15..=120).contains(&self.cfg.stream.output_fps) {
            let msg = format!(
                "Stream FPS {} is invalid (expected 0 to match capture or 15..=120)",
                self.cfg.stream.output_fps
            );
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Error);
            return;
        }
        if self.cfg.stream.codec.trim().is_empty() {
            let msg = "Stream codec cannot be blank";
            self.log(msg);
            self.push_toast(msg, ToastKind::Error);
            return;
        }
        if let Some((label, val)) = [
            ("Stream bitrate", self.cfg.stream.bitrate.clone()),
            ("Stream max bitrate", self.cfg.stream.max_bitrate.clone()),
            ("Stream bufsize", self.cfg.stream.bufsize.clone()),
            (
                "Stream audio bitrate",
                self.cfg.stream.audio_bitrate.clone(),
            ),
        ]
        .into_iter()
        .find(|(_, val)| crate::config::parse_bitrate_mbps(val).is_none())
        {
            let msg = format!("{label} '{val}' is invalid (expected e.g. 6M, 128k)");
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Error);
            return;
        }
        self.cancel_mic_check_for_capture();
        self.stop_idle_monitors();
        self.warn_if_process_loopback_unsupported();
        self.warn_if_process_loopback_unresolved();
        self.warn_if_hdr_auto_tonemap();
        let target = format!(
            "{}/{}",
            self.cfg.stream.rtmp_url.trim().trim_end_matches('/'),
            self.cfg.stream.key.trim()
        );
        match FfmpegProcess::spawn_with_active_rule(
            &self.cfg,
            RunMode::Stream {
                rtmp_target: target,
            },
            self.active_rule_exe.as_deref(),
        ) {
            Ok(p) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Start);
                self.log(format!("Streaming -> {}", self.cfg.stream.rtmp_url));
                self.active_output = None;
                self.active_output_canon = None;
                self.proc = Some(p);
                self.kind = ActiveKind::Streaming;
                self.reset_session_monitors();
            }
            Err(e) => {
                let safe_err = crate::config::redact_secret(&e.to_string(), &self.cfg.stream.key);
                let msg = format!("Failed to start stream: {safe_err}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
            }
        }
    }

    pub(crate) fn stop_active(&mut self) {
        self.pending_clip_at = None;
        let rule_exes: Vec<String> = self
            .cfg
            .capture
            .profile_rules
            .iter()
            .filter(|r| {
                !r.exe.trim().is_empty() && self.resolve_profile_rule_path(&r.profile).is_some()
            })
            .map(|r| r.exe.clone())
            .collect();
        if self.auto_armed
            || self.active_rule_exe.is_some()
            || (!rule_exes.is_empty() && self.telemetry.any_process_running(&rule_exes))
            || (!self.cfg.capture.watch_exes.is_empty()
                && self
                    .telemetry
                    .any_process_running(&self.cfg.capture.watch_exes))
        {
            self.auto_armed = false;
            self.auto_arm_suppressed = true;
        }
        if let Some(mut p) = self.proc.take() {
            tray::play_cue(self.cfg.output.audio_cues, CueKind::Stop);
            if let Some(t) = &self.tray {
                t.show_toast(self.cfg.output.visual_toast, "rec", "Stopped");
            }
            let prev_kind = self.kind;
            let started_at = self.started_at;
            let out_path = self.active_output.take();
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
            self.stopping = true;
            self.stop_rx = Some(rx);
            thread::spawn(move || {
                let _ = p.stop(Duration::from_secs(5));
                let stats = p.stats();
                let wall_ms = started_at.elapsed().as_millis() as u64;
                let file_bytes = out_path
                    .as_deref()
                    .and_then(|path| fs::metadata(path).ok())
                    .map(|m| m.len());
                let (pruned, over_cap_pinned) =
                    if prev_kind == ActiveKind::Recording && max_gb.is_finite() && max_gb > 0.0 {
                        replay::enforce_storage_cap_with_status(
                            &rec_dir,
                            &clip_dir,
                            Some(&replay_dir),
                            out_path.as_deref(),
                            &protected,
                            max_gb,
                        )
                    } else {
                        (0, false)
                    };
                let _ = tx.send(StopResult {
                    out_path,
                    pruned,
                    over_cap_pinned,
                    kind: prev_kind,
                    stats,
                    wall_ms,
                    file_bytes,
                });
                wake();
            });
        } else if !self.stopping {
            self.active_output_canon = None;
        }
        self.kind = ActiveKind::Idle;
        self.last_stats = ProgressStats::default();
        self.last_audio_db = None;
        self.last_mic_db = None;
        self.overload_since = None;
        self.overload_alerted = false;
        self.overload_last_drop_frames = 0;
        self.last_overload_alert = None;
    }

    fn reset_session_monitors(&mut self) {
        let now = Instant::now();
        self.session_id = self.session_id.wrapping_add(1);
        self.started_at = now;
        self.last_frame_progress = now;
        self.last_out_time_ms = 0;
        self.stall_alerted = false;
        self.overload_since = None;
        self.overload_alerted = false;
        self.overload_last_drop_frames = 0;
        self.last_overload_alert = None;
    }

    pub(crate) fn queue_clip(&mut self) {
        if !matches!(self.kind, ActiveKind::Recording | ActiveKind::Replay)
            || self.clip_rx.is_some()
            || self.pending_clip_at.is_some()
        {
            return;
        }
        let delay = self.cfg.output.post_clip_seconds;
        if delay == 0 {
            self.save_clip();
        } else {
            self.pending_clip_at = Some(Instant::now() + Duration::from_secs(delay as u64));
            let msg = format!("Clip queued — capturing {delay}s more...");
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Info);
            self.flash_hud(&format!("CLIP IN {delay}S"));
        }
    }

    pub(super) fn save_clip(&mut self) {
        if self.clip_rx.is_some() {
            return;
        }
        let replay_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.replay_dir, "replay_buffer");
        let (clip_dir, prefix) = session::resolve_clip_target(&self.cfg);
        let cap_clip_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.clip_dir, "clips");
        let kind = self.kind;
        let active_out = self.active_output.clone();
        let buf_secs = self.cfg.output.replay_buffer_seconds;
        let seg_secs = self.cfg.output.replay_segment_seconds;
        let elapsed_ms = if self.last_stats.out_time_ms > 0 {
            Some(self.last_stats.out_time_ms)
        } else {
            let wall = self.started_at.elapsed().as_millis() as u64;
            (wall > 0).then_some(wall)
        };
        let rec_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.record_dir, "recordings");
        let max_gb = self.cfg.output.max_storage_gb;
        let protected = self.pinned_media.clone();
        let wake = Arc::clone(&self.wakeup);
        let (tx, rx) = mpsc::channel();
        self.clip_rx = Some(rx);

        thread::spawn(move || {
            let exclude_file = active_out.clone();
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
            }
            .map(|path| {
                let mut exclude_files: Vec<&Path> = Vec::with_capacity(2);
                if let Some(ex) = exclude_file.as_deref() {
                    exclude_files.push(ex);
                }
                exclude_files.push(path.as_path());
                let (pruned, over_cap_pinned) = if max_gb.is_finite() && max_gb > 0.0 {
                    replay::enforce_storage_cap_excluding(
                        &rec_dir,
                        &cap_clip_dir,
                        Some(&replay_dir),
                        &exclude_files,
                        &protected,
                        max_gb,
                    )
                } else {
                    (0, false)
                };
                (path, pruned, over_cap_pinned)
            });
            let _ = tx.send(res);
            wake();
        });
    }

    pub(super) fn add_bookmark(&mut self) {
        if self.kind != ActiveKind::Recording {
            return;
        }
        let Some(active_path) = &self.active_output else {
            return;
        };
        let ts_ms = if self.last_stats.out_time_ms > 0 {
            self.last_stats.out_time_ms
        } else {
            self.started_at.elapsed().as_millis() as u64
        };
        match session::append_bookmark(active_path, ts_ms) {
            Ok((ts, sidecar)) => {
                tray::play_cue(self.cfg.output.audio_cues, CueKind::Clip);
                self.flash_hud("BOOKMARKED");
                self.log(format!("Bookmarked {ts} -> {}", sidecar.display()));
            }
            Err(e) => self.log(format!("Bookmark failed: {e}")),
        }
    }

    pub(crate) fn take_screenshot(&mut self) {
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

    pub(crate) fn refresh_audio_devices_async(&mut self) {
        if self.devices_rx.is_some() {
            return;
        }
        let wake = Arc::clone(&self.wakeup);
        let (tx, rx) = mpsc::channel();
        self.devices_rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send((
                crate::audio::list_capture_devices(),
                crate::audio::list_playback_devices(),
            ));
            wake();
        });
    }

    pub(crate) fn open_recordings_folder(&self) {
        open_in_shell(
            &self
                .cfg
                .resolve_output_dir(&self.cfg.output.record_dir, "recordings"),
            true,
        );
    }

    pub(crate) fn open_clips_folder(&self) {
        open_in_shell(
            &self
                .cfg
                .resolve_output_dir(&self.cfg.output.clip_dir, "clips"),
            true,
        );
    }

    pub(crate) fn open_screenshots_folder(&self) {
        open_in_shell(
            &self
                .cfg
                .resolve_output_dir(&self.cfg.output.screenshot_dir, "screenshots"),
            true,
        );
    }

    pub(crate) fn open_media_file(&mut self, path: &Path) {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let is_image = ext.eq_ignore_ascii_case("png");
        let parts = parse_command_args(&self.cfg.output.media_player);
        if !is_image && let Some((exe, extra_args)) = parts.split_first() {
            let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let clean = crate::config::clean_windows_path_string(&abs);
            #[cfg(windows)]
            let clean = clean.replace('/', "\\");
            let mut cmd = Command::new(exe);
            cmd.args(extra_args).arg(&clean);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            match cmd.spawn() {
                Ok(_) => return,
                Err(e) => {
                    self.log(format!(
                        "Failed to launch media player '{exe}': {e} — using system default"
                    ));
                }
            }
        }
        open_in_shell(path, false);
    }

    pub(crate) fn reveal_in_explorer(&mut self, path: &Path) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let clean = crate::config::clean_windows_path_string(&abs)
                .replace('/', "\\")
                .replace('"', "");
            if clean.is_empty() {
                return;
            }
            match Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{clean}\""))
                .spawn()
            {
                Ok(_) => return,
                Err(e) => {
                    let msg = format!("Reveal in Explorer failed: {e}");
                    self.log(msg.clone());
                    self.push_toast(msg, ToastKind::Error);
                }
            }
        }
        let folder = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        open_in_shell(folder, true);
    }

    pub(crate) fn rename_media_file(&mut self, path: &Path, new_stem_raw: &str) -> Option<PathBuf> {
        let old_canon = normalize_media_key(path);
        if self.active_output_canon.as_ref() == Some(&old_canon) {
            let msg = "Cannot rename an active recording";
            self.log(msg);
            self.push_toast(msg, ToastKind::Warning);
            return None;
        }
        let stem = match validate_rename_stem(new_stem_raw) {
            Ok(s) => s,
            Err(msg) => {
                self.log(msg);
                self.push_toast(msg, ToastKind::Warning);
                return None;
            }
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let new_name = if ext.is_empty() {
            stem
        } else {
            format!("{stem}.{ext}")
        };
        let new_path = parent.join(&new_name);
        if new_path == path {
            return Some(new_path);
        }
        let is_case_only = normalize_media_key(&new_path) == old_canon;
        if !is_case_only && new_path.exists() {
            let msg = format!("Cannot rename: '{new_name}' already exists");
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Warning);
            return None;
        }
        match fs::rename(path, &new_path) {
            Ok(()) => {
                let is_video = ext.eq_ignore_ascii_case("mkv") || ext.eq_ignore_ascii_case("mp4");
                if is_video {
                    let old_sidecar = crate::session::bookmark_sidecar_path(path);
                    if old_sidecar.exists() {
                        let new_sidecar = crate::session::bookmark_sidecar_path(&new_path);
                        if new_sidecar != old_sidecar
                            && (normalize_media_key(&new_sidecar)
                                == normalize_media_key(&old_sidecar)
                                || !new_sidecar.exists())
                        {
                            if !is_case_only && replay::has_counterpart_video_sibling(path) {
                                let _ = fs::copy(&old_sidecar, &new_sidecar);
                            } else {
                                let _ = fs::rename(old_sidecar, new_sidecar);
                            }
                        }
                    }
                }
                let new_canon = normalize_media_key(&new_path);
                if old_canon != new_canon && self.pinned_media.remove(&old_canon) {
                    self.pinned_media.insert(new_canon.clone());
                    if let Err(e) = replay::save_pinned_keys(&self.app_root(), &self.pinned_media) {
                        self.log(format!("Warning: failed to save pinned.toml: {e}"));
                    }
                }
                for item in &mut self.media_files {
                    if item.canon_path == old_canon {
                        item.path = new_path.clone();
                        item.canon_path = new_canon.clone();
                        item.name = new_name.clone();
                    }
                }
                if self.library_cache.rename_entry(&old_canon, &new_canon) {
                    let _ = self.library_cache.save(&self.app_root());
                }
                self.rewrite_queued_jobs_for_rename(&old_canon, &new_path, &new_name);
                self.library_rev = self.library_rev.wrapping_add(1);
                let msg = format!("Renamed -> {new_name}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Success);
                self.refresh_library();
                Some(new_path)
            }
            Err(e) => {
                let msg = format!("Rename failed: {e}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
                None
            }
        }
    }

    pub(crate) fn ptt_owns_mute(&self) -> bool {
        self.cfg.audio.mic_key_mode != crate::config::MicKeyMode::Toggle
            && session::has_mic_configured(&self.cfg)
            && crate::hotkeys::parse_hold_key(&self.cfg.hotkeys.ptt).is_ok()
    }

    pub(crate) fn start_mic_check(&mut self) -> bool {
        if self.kind != ActiveKind::Idle
            || self.stopping
            || self.mic_check_rx.is_some()
            || !session::has_mic_configured(&self.cfg)
        {
            return false;
        }
        let Some(mic_target) = ffmpeg::mic_device_target(&self.cfg.audio.device) else {
            return false;
        };

        self.stop_idle_monitors();
        static MIC_CHECK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = MIC_CHECK_SEQ.fetch_add(1, Ordering::Relaxed);
        let wav_path =
            std::env::temp_dir().join(format!("rec_mic_check_{}_{seq}.wav", std::process::id()));

        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let wake = Arc::clone(&self.wakeup);
        let cfg = self.cfg.clone();
        let active_rule_exe = self.active_rule_exe.clone();
        let wav_worker = wav_path.clone();

        self.mic_check_gen = self.mic_check_gen.wrapping_add(1);
        let check_gen = self.mic_check_gen;

        self.mic_check_rx = Some(rx);
        self.mic_check_stage = Some(MicCheckStage::Recording);
        self.mic_check_cancel = Some(cancel);
        self.mic_check_wav = Some(wav_path);
        self.status_banner = "Recording 5s mic check...".into();
        self.log("Starting 5s mic check...");

        thread::spawn(move || {
            struct TempWavGuard<'a>(&'a Path);
            impl Drop for TempWavGuard<'_> {
                fn drop(&mut self) {
                    let _ = fs::remove_file(self.0);
                }
            }
            let _wav_guard = TempWavGuard(&wav_worker);

            let res = run_mic_check_worker(
                &cfg,
                active_rule_exe.as_deref(),
                mic_target,
                &wav_worker,
                &cancel_worker,
                &tx,
                &wake,
                check_gen,
            );
            let _ = tx.send(MicCheckEvent::Done(check_gen, res));
            wake();
        });
        true
    }

    fn cancel_mic_check_for_capture(&mut self) {
        let Some(rx) = self.mic_check_rx.as_ref() else {
            return;
        };
        if let Some(cancel) = &self.mic_check_cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        crate::audio::stop_wav_playback();
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut finished = false;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining) {
                Ok(super::MicCheckEvent::Phase(_, _, _)) => {}
                Ok(super::MicCheckEvent::Done(check_gen, _)) => {
                    if check_gen == self.mic_check_gen {
                        finished = true;
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    finished = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
        if finished {
            self.mic_check_rx = None;
            self.mic_check_stage = None;
            self.mic_check_cancel = None;
            if let Some(wav) = self.mic_check_wav.take() {
                let _ = fs::remove_file(wav);
            }
        } else {
            self.mic_check_wav = None;
        }
    }

    pub(crate) fn cancel_mic_check(&mut self) {
        if let Some(cancel) = &self.mic_check_cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        crate::audio::stop_wav_playback();
        self.mic_check_wav = None;
        if self.mic_check_rx.is_some() {
            self.status_banner = "Stopping mic check...".into();
        }
    }

    pub(crate) fn toggle_mic_mute(&mut self) {
        if !session::has_mic_configured(&self.cfg) {
            let msg = "No microphone configured";
            self.log(msg);
            self.push_toast(msg, ToastKind::Info);
            return;
        }
        if self.ptt_owns_mute() {
            let msg = "Mic mute is controlled by Push-to-Talk / Push-to-Mute";
            self.log(msg);
            self.push_toast(msg, ToastKind::Info);
            return;
        }
        self.set_mic_muted(!self.cfg.audio.mic_muted);
        let state_str = if self.cfg.audio.mic_muted {
            "muted"
        } else {
            "unmuted"
        };
        self.flash_hud(if self.cfg.audio.mic_muted {
            "MIC MUTED"
        } else {
            "MIC UNMUTED"
        });
        let msg = format!("Mic {state_str}");
        self.log(msg.clone());
        self.push_toast(msg, ToastKind::Info);
    }

    pub(crate) fn check_low_disk_space(&mut self) {
        let threshold = self.cfg.output.low_disk_warning_gb;
        if !threshold.is_finite() || threshold <= 0.0 {
            return;
        }
        let now = Instant::now();
        if self
            .last_low_disk_warn
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(300))
        {
            return;
        }
        let dirs = [
            self.cfg
                .resolve_output_dir(&self.cfg.output.record_dir, "recordings"),
            self.cfg
                .resolve_output_dir(&self.cfg.output.replay_dir, "replay_buffer"),
            self.cfg
                .resolve_output_dir(&self.cfg.output.clip_dir, "clips"),
        ];
        let mut seen = std::collections::HashSet::new();
        for dir in dirs {
            if !seen.insert(normalize_media_key(&dir)) {
                continue;
            }
            if let Some(free_gb) = available_disk_space_gb(&dir)
                && is_low_disk(free_gb, threshold)
            {
                self.last_low_disk_warn = Some(now);
                let msg = format!(
                    "Low disk space on {}: {free_gb:.1} GB free (threshold {threshold:.1} GB)",
                    dir.display()
                );
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Warning);
                self.flash_hud("LOW DISK");
                break;
            }
        }
    }

    pub(crate) fn poll_ptt_step(&mut self) -> bool {
        if !self.ptt_owns_mute() {
            self.ptt_tracker.reset();
            if let Some(prev) = self.pre_ptt_mic_muted.take() {
                let changed = self.cfg.audio.mic_muted != prev;
                self.set_mic_muted(prev);
                self.sync_hud();
                return changed;
            }
            return false;
        }
        if self.hotkeys_suspended {
            self.ptt_tracker.reset();
            if self.pre_ptt_mic_muted.is_none() {
                self.pre_ptt_mic_muted = Some(self.cfg.audio.mic_muted);
            }
            let idle_muted = self.cfg.audio.mic_key_mode == crate::config::MicKeyMode::PushToTalk;
            if self.cfg.audio.mic_muted != idle_muted {
                self.set_mic_muted(idle_muted);
                self.sync_hud();
                return true;
            }
            return false;
        }
        let Ok(vk) = crate::hotkeys::parse_hold_key(&self.cfg.hotkeys.ptt) else {
            self.ptt_tracker.reset();
            return false;
        };
        let mode = self.cfg.audio.mic_key_mode;
        let pressed = crate::hotkeys::is_vk_pressed(vk);
        let delay = Duration::from_millis(self.cfg.audio.ptt_release_delay_ms as u64);
        let Some(target_muted) = self
            .ptt_tracker
            .evaluate(mode, pressed, delay, Instant::now())
        else {
            return false;
        };
        if self.pre_ptt_mic_muted.is_none() {
            self.pre_ptt_mic_muted = Some(self.cfg.audio.mic_muted);
        }
        if self.cfg.audio.mic_muted != target_muted {
            self.set_mic_muted(target_muted);
            self.sync_hud();
            return true;
        }
        false
    }

    pub(crate) fn set_mic_muted(&mut self, muted: bool) {
        self.cfg.audio.mic_muted = muted;
        if let Some(p) = &self.proc {
            p.set_mic_muted(muted);
        } else if let Some(m) = &self.idle_mic_mon {
            m.set_muted(muted);
        }
    }

    pub(crate) fn set_mic_gain_db(&self, db: f32) {
        if let Some(p) = &self.proc {
            p.set_mic_gain_db(db);
        } else if let Some(m) = &self.idle_mic_mon {
            m.set_gain_db(db);
        }
    }

    pub(crate) fn set_mic_gate_db(&self, db: f32) {
        if let Some(p) = &self.proc {
            p.set_mic_gate_db(db);
        } else if let Some(m) = &self.idle_mic_mon {
            m.set_gate_db(db);
        }
    }

    pub(crate) fn set_desktop_gain_db(&self, db: f32) {
        if let Some(p) = &self.proc {
            p.set_desktop_gain_db(db);
        } else if let Some(m) = &self.idle_desktop_mon {
            m.set_gain_db(db);
        }
    }

    pub(crate) fn update_watch_exes_from_text(&mut self) {
        let next: Vec<String> = self
            .watch_exes_text
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if next != self.cfg.capture.watch_exes {
            self.cfg.capture.watch_exes = next;
            self.auto_arm_suppressed = false;
            self.auto_arm_fast_failures = 0;
            if self.cfg.capture.watch_exes.is_empty() {
                self.auto_armed = false;
            }
        }
    }

    pub(crate) fn apply_startup_with_windows(&mut self, enabled: bool) {
        self.set_startup_with_windows_with(enabled, true, crate::instance::set_run_at_startup);
    }

    pub(crate) fn reset_output_settings(&mut self) {
        self.reset_output_settings_with(crate::instance::set_run_at_startup);
    }

    pub(crate) fn reset_output_settings_with(
        &mut self,
        apply_fn: impl FnOnce(bool, &Path) -> Result<(), String>,
    ) {
        let was_startup = self.cfg.output.start_with_windows;
        self.cfg.output = crate::config::OutputConfig::default();
        if was_startup {
            self.set_startup_with_windows_with(false, false, apply_fn);
        }
    }

    fn set_startup_with_windows_with(
        &mut self,
        enabled: bool,
        save_to_disk: bool,
        apply_fn: impl FnOnce(bool, &Path) -> Result<(), String>,
    ) {
        let target_cfg = self.default_config_path();
        match apply_fn(enabled, &target_cfg) {
            Ok(()) => {
                self.cfg.output.start_with_windows = enabled;
                self.saved_cfg.output.start_with_windows = enabled;
                if save_to_disk {
                    let _ = self.saved_cfg.save(&self.config_path);
                    if normalize_media_key(&self.config_path) != normalize_media_key(&target_cfg)
                        && let Ok(mut root_cfg) = Config::load(&target_cfg)
                    {
                        root_cfg.output.start_with_windows = enabled;
                        let _ = root_cfg.save(&target_cfg);
                    }
                }
            }
            Err(e) => {
                self.cfg.output.start_with_windows = !enabled;
                let msg = format!("Startup error: {e}");
                self.log(format!("Startup setting failed: {e}"));
                self.status_banner = msg.clone();
                self.push_toast(msg, ToastKind::Error);
            }
        }
    }

    pub(crate) fn set_ui_layout_prefs(&mut self, nav_expanded: bool, log_open: bool) {
        if self.cfg.ui.nav_expanded == nav_expanded && self.cfg.ui.log_open == log_open {
            return;
        }
        self.cfg.ui.nav_expanded = nav_expanded;
        self.cfg.ui.log_open = log_open;
        self.saved_cfg.ui.nav_expanded = nav_expanded;
        self.saved_cfg.ui.log_open = log_open;
        let _ = self.saved_cfg.save(&self.config_path);
    }

    pub(crate) fn reset_appearance(&mut self) {
        self.cfg.ui = crate::config::UiConfig::default();
        self.sync_ui_prefs = true;
    }

    pub(crate) fn recheck_ffmpeg_tools(&mut self) {
        if self.ffmpeg_check_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let wake = Arc::clone(&self.wakeup);
        self.ffmpeg_check_rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(crate::ffmpeg::check_ffmpeg_tools());
            wake();
        });
    }

    pub(crate) fn copy_ffmpeg_command(&mut self, ctx: &egui::Context) {
        let cmd = ffmpeg::format_command_preview(&self.cfg);
        ctx.copy_text(cmd);
        self.status_banner = "Copied FFmpeg command to clipboard".into();
        self.push_toast(self.status_banner.clone(), ToastKind::Info);
    }

    pub(crate) fn copy_diagnostics(&mut self, ctx: &egui::Context) {
        let report = build_diagnostics_report(self);
        ctx.copy_text(report);
        self.status_banner = "Copied diagnostics report to clipboard".into();
        self.push_toast(self.status_banner.clone(), ToastKind::Success);
    }

    pub(crate) fn copy_media_to_clipboard(&mut self, path: &Path, name: &str) {
        let owner = self.tray.as_ref().and_then(|t| t.hwnd()).or_else(|| {
            let h = self.main_hwnd.load(Ordering::Relaxed);
            (h != 0).then_some(h)
        });
        match tray::copy_file_to_clipboard(path, owner) {
            Ok(()) => {
                let msg = format!("Copied {name} to clipboard");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Success);
            }
            Err(e) => {
                let msg = format!("Clipboard copy failed: {e}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
            }
        }
    }

    pub(crate) fn request_thumbnail(&mut self, item: &MediaFile) {
        let key = (item.canon_path.clone(), item.modified);
        if self.thumb_inflight.contains(&key) || self.thumb_inflight.len() >= 16 {
            return;
        }
        if self.thumb_tx.is_none() {
            let (req_tx, req_rx) = mpsc::sync_channel::<ThumbJob>(16);
            let (res_tx, res_rx) = mpsc::channel::<ThumbResult>();
            let wake = Arc::clone(&self.wakeup);
            thread::spawn(move || {
                while let Ok(job) = req_rx.recv() {
                    let rgba =
                        crate::compress::generate_thumbnail_rgba(&job.path, job.is_image).ok();
                    if res_tx
                        .send(ThumbResult {
                            canon_path: job.canon_path,
                            modified: job.modified,
                            rgba,
                        })
                        .is_err()
                    {
                        break;
                    }
                    wake();
                }
            });
            self.thumb_tx = Some(req_tx);
            self.thumb_rx = Some(res_rx);
        }
        let is_image = item.kind == "Screenshot"
            || item
                .path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("gif") || e.eq_ignore_ascii_case("webp"));
        if let Some(tx) = &self.thumb_tx
            && tx
                .try_send(ThumbJob {
                    canon_path: item.canon_path.clone(),
                    path: item.path.clone(),
                    modified: item.modified,
                    is_image,
                })
                .is_ok()
        {
            self.thumb_inflight.insert(key);
        }
    }

    pub(super) fn poll_thumbnail_result(&mut self) -> Option<ThumbResult> {
        let rx = self.thumb_rx.as_ref()?;
        match rx.try_recv() {
            Ok(res) => {
                self.thumb_inflight
                    .remove(&(res.canon_path.clone(), res.modified));
                Some(res)
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.thumb_rx = None;
                self.thumb_tx = None;
                self.thumb_inflight.clear();
                None
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    pub(crate) fn clear_meta_probe_cache(&mut self) {
        self.meta_attempted.clear();
    }

    pub(crate) fn request_media_meta(&mut self, item: &MediaFile) {
        if item.duration_s.is_some() || self.ffmpeg_error.is_some() {
            return;
        }
        let attempt_key = (item.canon_path.clone(), item.file_bytes, item.modified);
        if self.meta_attempted.contains(&attempt_key) {
            return;
        }
        let key = (item.canon_path.clone(), item.modified);
        if self.meta_inflight.contains(&key) || self.meta_inflight.len() >= 16 {
            return;
        }
        if self.meta_tx.is_none() {
            let (req_tx, req_rx) = mpsc::sync_channel::<super::MetaProbeJob>(16);
            let (res_tx, res_rx) = mpsc::channel::<super::MetaProbeResult>();
            let wake = Arc::clone(&self.wakeup);
            thread::spawn(move || {
                while let Ok(job) = req_rx.recv() {
                    let dur_res = crate::compress::probe_duration_secs(&job.path);
                    let missing_ffprobe = dur_res
                        .as_ref()
                        .is_err_and(|e| e.starts_with("failed to run ffprobe"));
                    let duration_s = dur_res.ok();
                    let (width, height, audio_streams) = if missing_ffprobe {
                        (None, None, None)
                    } else {
                        let info = crate::compress::probe_media_stream_info(&job.path).ok();
                        let audio_streams = info
                            .as_ref()
                            .map(|i| i.audio_streams.len())
                            .or_else(|| crate::compress::probe_audio_stream_count(&job.path).ok());
                        (
                            info.as_ref().map(|i| i.width),
                            info.as_ref().map(|i| i.height),
                            audio_streams,
                        )
                    };
                    if res_tx
                        .send(super::MetaProbeResult {
                            canon_path: job.canon_path,
                            file_bytes: job.file_bytes,
                            modified: job.modified,
                            duration_s,
                            width,
                            height,
                            audio_streams,
                        })
                        .is_err()
                    {
                        break;
                    }
                    wake();
                }
            });
            self.meta_tx = Some(req_tx);
            self.meta_rx = Some(res_rx);
        }
        if let Some(tx) = &self.meta_tx
            && tx
                .try_send(super::MetaProbeJob {
                    canon_path: item.canon_path.clone(),
                    path: item.path.clone(),
                    file_bytes: item.file_bytes,
                    modified: item.modified,
                })
                .is_ok()
        {
            self.meta_inflight.insert(key);
        }
    }

    pub(crate) fn clear_trim_probe_state(&mut self) {
        if let Some(cancel) = self.trim_waveform_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.trim_waveform_gen = self.trim_waveform_gen.wrapping_add(1);
        self.trim_probe_target = None;
        self.trim_probe_rx = None;
        self.trim_waveform_rx = None;
        self.probed_trim_meta = None;
        self.probed_trim_waveform = None;
    }

    pub(crate) fn request_trim_probe(&mut self, path: PathBuf, track_select: AudioTrackSelect) {
        let (tx, rx) = mpsc::channel();
        let wake = Arc::clone(&self.wakeup);
        self.clear_trim_probe_state();
        let wave_gen = self.trim_waveform_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.trim_waveform_cancel = Some(Arc::clone(&cancel));
        self.trim_probe_target = Some(path.clone());
        self.trim_probe_rx = Some(rx);
        thread::spawn(move || {
            let duration = crate::compress::probe_duration_secs(&path).ok();
            let info = crate::compress::probe_media_stream_info(&path).ok();
            let audio_streams = info
                .as_ref()
                .map(|i| i.audio_streams.len())
                .or_else(|| crate::compress::probe_audio_stream_count(&path).ok());
            let send_meta = tx.send(TrimProbeEvent::Metadata {
                path: path.clone(),
                duration,
                width: info.as_ref().map(|i| i.width),
                height: info.as_ref().map(|i| i.height),
                audio_streams,
            });
            wake();
            if send_meta.is_ok() && !cancel.load(Ordering::Relaxed) {
                let peaks = crate::compress::extract_waveform_peaks_cancellable(
                    &path,
                    160,
                    track_select,
                    &cancel,
                )
                .unwrap_or_default();
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(TrimProbeEvent::Waveform {
                        path,
                        wave_gen,
                        peaks,
                    });
                    wake();
                }
            }
        });
    }

    pub(crate) fn request_trim_waveform(&mut self, path: PathBuf, track_select: AudioTrackSelect) {
        if let Some(prev_cancel) = self.trim_waveform_cancel.take() {
            prev_cancel.store(true, Ordering::Relaxed);
        }
        self.trim_waveform_gen = self.trim_waveform_gen.wrapping_add(1);
        let wave_gen = self.trim_waveform_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.trim_waveform_cancel = Some(Arc::clone(&cancel));

        let (tx, rx) = mpsc::channel();
        let wake = Arc::clone(&self.wakeup);
        self.trim_probe_target = Some(path.clone());
        self.trim_waveform_rx = Some(rx);
        self.probed_trim_waveform = None;
        if self
            .probed_trim_meta
            .as_ref()
            .is_some_and(|(p, _, _)| p != &path)
        {
            self.probed_trim_meta = None;
        }
        thread::spawn(move || {
            let peaks = crate::compress::extract_waveform_peaks_cancellable(
                &path,
                160,
                track_select,
                &cancel,
            )
            .unwrap_or_default();
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send((path, wave_gen, peaks));
                wake();
            }
        });
    }

    pub(crate) fn request_trim_scrub(&mut self, path: PathBuf, sec: f64, label: &'static str) {
        if self.scrub_slot.is_none() || self.scrub_rx.is_none() {
            let slot = Arc::new((Mutex::new((None::<ScrubJob>, false)), Condvar::new()));
            let worker_slot = Arc::clone(&slot);
            let (res_tx, res_rx) = mpsc::channel::<ScrubResult>();
            let wake = Arc::clone(&self.wakeup);
            thread::spawn(move || {
                let (lock, cvar) = &*worker_slot;
                loop {
                    let job = {
                        let Ok(mut guard) = lock.lock() else {
                            break;
                        };
                        while guard.0.is_none() && !guard.1 {
                            guard = match cvar.wait(guard) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if guard.1 {
                            break;
                        }
                        guard.0.take()
                    };
                    let Some(job) = job else {
                        continue;
                    };
                    let rgba = crate::compress::extract_frame_rgba_at(&job.path, job.sec).ok();
                    if res_tx
                        .send(ScrubResult {
                            path: job.path,
                            sec: job.sec,
                            label: job.label,
                            rgba,
                        })
                        .is_err()
                    {
                        break;
                    }
                    wake();
                }
            });
            self.scrub_slot = Some(slot);
            self.scrub_rx = Some(res_rx);
        }
        if let Some(slot) = &self.scrub_slot
            && let Ok(mut guard) = slot.0.lock()
        {
            guard.0 = Some(ScrubJob { path, sec, label });
            slot.1.notify_one();
        }
    }

    pub(super) fn poll_trim_scrub(&mut self) -> Option<ScrubResult> {
        let rx = self.scrub_rx.as_ref()?;
        match rx.try_recv() {
            Ok(res) => Some(res),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.scrub_rx = None;
                self.scrub_slot = None;
                None
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    pub(crate) fn cancel_media_job(&mut self) {
        self.pending_trim_compress = None;
        if let Some(cancel) = &self.job_cancel {
            cancel.store(true, Ordering::Relaxed);
            self.log("Cancelling media job...");
        }
    }

    pub(crate) fn remove_queued_job(&mut self, index: usize) {
        if let Some(removed) = self.job_queue.remove(index) {
            self.log(format!("Removed from queue: {}", removed.label()));
        }
    }

    pub(crate) fn clear_media_queue(&mut self) {
        let count = self.job_queue.len();
        if count > 0 {
            self.job_queue.clear();
            self.log(format!("Cleared {count} queued media job(s)"));
        }
    }

    fn enqueue_or_launch_media_job(&mut self, job: super::QueuedMediaJob) -> bool {
        if self.job_rx.is_some() {
            let label = job.label();
            self.job_queue.push_back(job);
            self.log(format!("Queued: {label}"));
            self.push_toast(format!("Queued: {label}"), ToastKind::Info);
        } else {
            self.launch_queued_job(job);
        }
        true
    }

    pub(super) fn launch_queued_job(&mut self, job: super::QueuedMediaJob) {
        let (tx, rx) = mpsc::channel();
        let wake = Arc::clone(&self.wakeup);
        let cancel = Arc::new(AtomicBool::new(false));
        let prog = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        self.job_cancel = Some(Arc::clone(&cancel));
        self.job_progress = Some(Arc::clone(&prog));
        self.pending_trim_compress = None;

        match job {
            super::QueuedMediaJob::Trim {
                path,
                start,
                end,
                opts,
                chain_compress,
            } => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("clip")
                    .to_string();
                self.job_label = format!("Trimming {name}");
                self.job_rx = Some((MediaJobKind::Trim, rx));
                self.pending_trim_compress = chain_compress;
                self.log(format!("Trimming {name} ({start:.1}s - {end:.1}s)..."));
                thread::spawn(move || {
                    let _ = tx.send(crate::compress::trim_clip(
                        &path,
                        start,
                        end,
                        opts,
                        &cancel,
                        Some(&prog),
                    ));
                    wake();
                });
            }
            super::QueuedMediaJob::Animated {
                path,
                start,
                end,
                format,
                aspect,
            } => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("clip")
                    .to_string();
                self.job_label = format!("Exporting {name} -> {}", format.label());
                self.job_rx = Some((MediaJobKind::Animated, rx));
                self.log(format!(
                    "Exporting {name} ({start:.1}s - {end:.1}s) as {}...",
                    format.label()
                ));
                thread::spawn(move || {
                    let _ = tx.send(crate::compress::export_animated(
                        &path,
                        start,
                        end,
                        format,
                        aspect,
                        &cancel,
                        Some(&prog),
                    ));
                    wake();
                });
            }
            super::QueuedMediaJob::Stitch { paths } => {
                let count = paths.len();
                self.job_label = format!("Stitching {count} clips");
                self.job_rx = Some((MediaJobKind::Stitch, rx));
                self.log(format!("Stitching {count} clips (-c copy)..."));
                thread::spawn(move || {
                    let _ = tx.send(crate::compress::stitch_clips(&paths, &cancel, Some(&prog)));
                    wake();
                });
            }
            super::QueuedMediaJob::Remux {
                path,
                name,
                track_select,
            } => {
                self.job_label = format!("Remuxing {name} -> MP4");
                self.job_rx = Some((MediaJobKind::Remux, rx));
                self.log(format!("Remuxing {name} to MP4 (-c copy)..."));
                thread::spawn(move || {
                    let _ = tx.send(crate::compress::remux_to_mp4(
                        &path,
                        track_select,
                        &cancel,
                        Some(&prog),
                    ));
                    wake();
                });
            }
            super::QueuedMediaJob::Compress {
                path,
                name,
                mb,
                opts,
            } => {
                let mb_str = crate::compress::format_target_mb(mb);
                self.job_label = format!("Compressing {name} -> {mb_str} MB");
                self.job_rx = Some((MediaJobKind::Compress, rx));
                self.log(format!("Compressing {name} to {mb_str} MB..."));
                thread::spawn(move || {
                    let _ = tx.send(crate::compress::compress_to_target_mb(
                        &path,
                        mb,
                        opts,
                        &cancel,
                        Some(&prog),
                    ));
                    wake();
                });
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn start_trim(
        &mut self,
        path: PathBuf,
        start: f64,
        end: f64,
        export_opts: impl Into<ExportOptions>,
    ) -> bool {
        self.start_trim_with_chain(path, start, end, export_opts, None)
    }

    pub(crate) fn start_trim_with_chain(
        &mut self,
        path: PathBuf,
        start: f64,
        end: f64,
        export_opts: impl Into<ExportOptions>,
        chain_compress: Option<(f64, ExportOptions)>,
    ) -> bool {
        let export_opts = export_opts.into();
        if path.as_os_str().is_empty()
            || crate::compress::validate_trim_range(start, end).is_err()
            || chain_compress.is_some_and(|(mb, _)| !(mb.is_finite() && mb > 0.0))
        {
            return false;
        }
        self.enqueue_or_launch_media_job(super::QueuedMediaJob::Trim {
            path,
            start,
            end,
            opts: export_opts,
            chain_compress,
        })
    }

    pub(crate) fn start_animated(
        &mut self,
        path: PathBuf,
        start: f64,
        end: f64,
        format: AnimatedFormat,
        aspect: ExportAspect,
    ) -> bool {
        if path.as_os_str().is_empty() || crate::compress::validate_trim_range(start, end).is_err()
        {
            return false;
        }
        self.enqueue_or_launch_media_job(super::QueuedMediaJob::Animated {
            path,
            start,
            end,
            format,
            aspect,
        })
    }

    pub(crate) fn start_stitch(&mut self, paths: Vec<PathBuf>) -> bool {
        if paths.len() < 2 || paths.iter().any(|p| p.as_os_str().is_empty()) {
            return false;
        }
        self.enqueue_or_launch_media_job(super::QueuedMediaJob::Stitch { paths })
    }

    pub(crate) fn start_remux(
        &mut self,
        path: PathBuf,
        name: String,
        track_select: AudioTrackSelect,
    ) -> bool {
        if path.as_os_str().is_empty() {
            return false;
        }
        self.enqueue_or_launch_media_job(super::QueuedMediaJob::Remux {
            path,
            name,
            track_select,
        })
    }

    pub(crate) fn start_compress(
        &mut self,
        path: PathBuf,
        name: String,
        mb: f64,
        export_opts: impl Into<ExportOptions>,
    ) -> bool {
        let export_opts = export_opts.into();
        if path.as_os_str().is_empty() || !(mb.is_finite() && mb > 0.0) {
            return false;
        }
        self.enqueue_or_launch_media_job(super::QueuedMediaJob::Compress {
            path,
            name,
            mb,
            opts: export_opts,
        })
    }

    pub(crate) fn toggle_pin_media(&mut self, path: &Path) {
        let canon = normalize_media_key(path);
        let now_pinned = if self.pinned_media.remove(&canon) {
            false
        } else {
            self.pinned_media.insert(canon.clone());
            true
        };
        if let Err(e) = replay::save_pinned_keys(&self.app_root(), &self.pinned_media) {
            self.log(format!("Warning: failed to save pinned.toml: {e}"));
        }
        for item in &mut self.media_files {
            if item.canon_path == canon {
                item.pinned = now_pinned;
            }
        }
        self.library_rev = self.library_rev.wrapping_add(1);
    }

    fn prune_queued_jobs_for_deleted(&mut self, deleted_canon: &Path) {
        let mut removed_labels = Vec::new();
        self.job_queue.retain(|job| {
            let matches = match job {
                super::QueuedMediaJob::Trim { path, .. }
                | super::QueuedMediaJob::Compress { path, .. }
                | super::QueuedMediaJob::Remux { path, .. }
                | super::QueuedMediaJob::Animated { path, .. } => {
                    normalize_media_key(path) == deleted_canon
                }
                super::QueuedMediaJob::Stitch { paths } => paths
                    .iter()
                    .any(|p| normalize_media_key(p) == deleted_canon),
            };
            if matches {
                removed_labels.push(job.label());
                false
            } else {
                true
            }
        });
        for lbl in removed_labels {
            self.log(format!("Removed queued job for deleted file: {lbl}"));
        }
    }

    fn rewrite_queued_jobs_for_rename(
        &mut self,
        old_canon: &Path,
        new_path: &Path,
        new_name: &str,
    ) {
        for job in &mut self.job_queue {
            match job {
                super::QueuedMediaJob::Trim { path, .. }
                | super::QueuedMediaJob::Animated { path, .. } => {
                    if normalize_media_key(path) == old_canon {
                        *path = new_path.to_path_buf();
                    }
                }
                super::QueuedMediaJob::Compress { path, name, .. }
                | super::QueuedMediaJob::Remux { path, name, .. } => {
                    if normalize_media_key(path) == old_canon {
                        *path = new_path.to_path_buf();
                        *name = new_name.to_string();
                    }
                }
                super::QueuedMediaJob::Stitch { paths } => {
                    for p in paths {
                        if normalize_media_key(p) == old_canon {
                            *p = new_path.to_path_buf();
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn delete_media_file(&mut self, path: &Path, name: &str) -> bool {
        let canon = normalize_media_key(path);
        if self.active_output_canon.as_ref() == Some(&canon) {
            let msg = "Cannot delete an active recording";
            self.log(msg);
            self.push_toast(msg, ToastKind::Warning);
            return false;
        }
        match move_to_recycle_bin(path) {
            Ok(()) => {
                replay::remove_bookmark_sidecar(path);
                if self.pinned_media.remove(&canon)
                    && let Err(e) = replay::save_pinned_keys(&self.app_root(), &self.pinned_media)
                {
                    self.log(format!("Warning: failed to save pinned.toml: {e}"));
                }
                self.media_files.retain(|m| m.canon_path != canon);
                self.prune_queued_jobs_for_deleted(&canon);
                self.library_rev = self.library_rev.wrapping_add(1);
                self.log(format!("Deleted {name}"));
                self.refresh_library();
                true
            }
            Err(e) => {
                let msg = format!("Delete failed: {e}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn bulk_delete_media(&mut self, paths: &[PathBuf]) -> usize {
        self.bulk_delete_media_returning(paths).len()
    }

    pub(crate) fn bulk_delete_media_returning(&mut self, paths: &[PathBuf]) -> Vec<PathBuf> {
        let mut deleted_paths = Vec::new();
        let mut deleted_canons = Vec::new();
        let mut skipped_pinned = 0usize;
        let mut first_err: Option<String> = None;
        for path in paths {
            let canon = normalize_media_key(path);
            if self.active_output_canon.as_ref() == Some(&canon) {
                continue;
            }
            if self.pinned_media.contains(&canon) {
                skipped_pinned += 1;
                continue;
            }
            match move_to_recycle_bin(path) {
                Ok(()) => {
                    replay::remove_bookmark_sidecar(path);
                    deleted_paths.push(path.clone());
                    deleted_canons.push(canon);
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !deleted_paths.is_empty() {
            for canon in &deleted_canons {
                self.media_files.retain(|m| &m.canon_path != canon);
                self.prune_queued_jobs_for_deleted(canon);
            }
            self.library_rev = self.library_rev.wrapping_add(1);
            let deleted = deleted_paths.len();
            let msg = if skipped_pinned > 0 {
                format!("Deleted {deleted} item(s) (skipped {skipped_pinned} pinned)")
            } else {
                format!("Deleted {deleted} item(s)")
            };
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Success);
            self.refresh_library();
        } else if skipped_pinned > 0 && first_err.is_none() {
            let msg = format!("Skipped {skipped_pinned} pinned item(s)");
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Info);
        }
        if let Some(err) = first_err {
            let msg = format!("Some deletes failed: {err}");
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Error);
        }
        deleted_paths
    }
}

pub(crate) fn is_low_disk(free_gb: f64, threshold_gb: f64) -> bool {
    threshold_gb.is_finite() && threshold_gb > 0.0 && free_gb.is_finite() && free_gb < threshold_gb
}

#[cfg(windows)]
pub(crate) fn available_disk_space_gb(dir: &Path) -> Option<f64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let abs_input = if dir.is_absolute() {
        dir.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(dir)
    } else {
        dir.to_path_buf()
    };
    let has_drive_or_root = dir.is_absolute()
        || matches!(dir.components().next(), Some(std::path::Component::Prefix(_)));
    let mut probe = abs_input.as_path();
    while !probe.exists() {
        match probe.parent() {
            Some(p) if !p.as_os_str().is_empty() => probe = p,
            _ => {
                if has_drive_or_root {
                    return None;
                }
                probe = Path::new(".");
                break;
            }
        }
    }
    let abs = fs::canonicalize(probe).unwrap_or_else(|_| probe.to_path_buf());
    let clean = crate::config::clean_windows_path_string(&abs).replace('/', "\\");
    let mut wide: Vec<u16> = clean.encode_utf16().collect();
    wide.push(0);
    let mut free_bytes: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Some(free_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        None
    }
}

#[cfg(not(windows))]
pub(crate) fn available_disk_space_gb(_dir: &Path) -> Option<f64> {
    None
}

pub(crate) fn validate_rename_stem(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.trim_matches('.').is_empty() || trimmed.ends_with('.') {
        return Err("Enter a valid filename");
    }
    if trimmed.chars().any(|c| {
        matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
    }) {
        return Err("Filename contains invalid characters");
    }
    let base = trimmed.split('.').next().unwrap_or(trimmed).trim_end();
    let reserved = matches!(
        base.to_ascii_lowercase().as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    );
    if reserved {
        return Err("Filename uses a reserved Windows name");
    }
    Ok(trimmed.to_string())
}

pub(crate) fn parse_command_args(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.contains('"') && Path::new(trimmed).exists() {
        return vec![trimmed.to_string()];
    }
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    for ch in trimmed.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            has_token = true;
        } else if ch.is_whitespace() && !in_quotes {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(ch);
            has_token = true;
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// Format a sanitized diagnostics bundle (environment, redacted `rec.toml`, devices, and logs).
pub(crate) fn build_diagnostics_report(st: &RecState) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# rec v{} Diagnostics Report",
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(
        out,
        "- OS / Arch: {} / {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(
        out,
        "- Process Loopback Supported (Win10 20348+/Win11): {}",
        crate::audio::is_process_loopback_supported()
    );
    let _ = writeln!(out, "- Active State: {:?}", st.kind);
    let _ = writeln!(out, "- Config Path: {}", st.config_path.display());
    let _ = writeln!(
        out,
        "- FFmpeg Check: {}",
        st.ffmpeg_error.as_deref().unwrap_or("OK")
    );

    let _ = writeln!(out, "\n## Monitors ({})", st.monitors.len());
    if st.monitors.is_empty() {
        let _ = writeln!(out, "- (none)");
    } else {
        for m in &st.monitors {
            let _ = writeln!(out, "- {}", m.label());
        }
    }

    let _ = writeln!(
        out,
        "\n## Audio Capture Devices ({})",
        st.audio_devices.len()
    );
    if st.audio_devices.is_empty() {
        let _ = writeln!(out, "- (none)");
    } else {
        for d in &st.audio_devices {
            let _ = writeln!(out, "- {d}");
        }
    }

    let _ = writeln!(
        out,
        "\n## Audio Playback Devices ({})",
        st.playback_devices.len()
    );
    if st.playback_devices.is_empty() {
        let _ = writeln!(out, "- (none)");
    } else {
        for d in &st.playback_devices {
            let _ = writeln!(out, "- {d}");
        }
    }

    let _ = writeln!(out, "\n## Config (redacted)\n```toml");
    let mut safe_cfg = st.cfg.clone();
    if !safe_cfg.stream.key.trim().is_empty() {
        safe_cfg.stream.key = "***".into();
    }
    let toml_raw =
        toml::to_string_pretty(&safe_cfg).unwrap_or_else(|e| format!("# serialize error: {e}"));
    out.push_str(toml_raw.trim_end());
    let _ = writeln!(out, "\n```");

    let start = st.logs.len().saturating_sub(100);
    let _ = writeln!(
        out,
        "\n## Activity Log (last {} lines)\n```text",
        st.logs.len() - start
    );
    for line in st.logs.iter().skip(start) {
        let mut safe = crate::config::redact_secret(line, &st.cfg.stream.key);
        if !st.saved_cfg.stream.key.is_empty() && st.saved_cfg.stream.key != st.cfg.stream.key {
            safe = crate::config::redact_secret(&safe, &st.saved_cfg.stream.key);
        }
        let _ = writeln!(out, "{safe}");
    }
    let _ = writeln!(out, "```");
    out
}

#[allow(clippy::too_many_arguments)]
fn run_mic_check_worker(
    cfg: &Config,
    active_rule_exe: Option<&str>,
    mic_target: Option<String>,
    wav_path: &Path,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<MicCheckEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
    check_gen: u64,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Mic check cancelled".into());
    }
    let use_aec = cfg.audio.desktop_loopback && cfg.audio.mic_aec;
    let aec_ref = if use_aec {
        Some(crate::aec::AecReference::new())
    } else {
        None
    };

    struct MicCheckPipeGuard {
        desk_mon: Option<WasapiPipe>,
        mic_pipe: Option<WasapiPipe>,
    }
    impl Drop for MicCheckPipeGuard {
        fn drop(&mut self) {
            if let Some(p) = &self.mic_pipe {
                p.request_stop();
            }
            if let Some(d) = &self.desk_mon {
                d.request_stop();
            }
        }
    }

    let mut pipes = MicCheckPipeGuard {
        desk_mon: if use_aec {
            let (role, _warn) =
                crate::audio::desktop_loopback_role_for(&cfg.audio, &cfg.capture, active_rule_exe);
            Some(WasapiPipe::start_monitor_with_aec(role, aec_ref.clone())?)
        } else {
            None
        },
        mic_pipe: None,
    };

    let mic_pipe = WasapiPipe::start_role(
        WasapiRole::Microphone {
            device_name: mic_target,
            mono: cfg.audio.mic_mono,
            muted: false,
            gain_db: cfg.audio.mic_gain_db,
            gate_db: cfg.audio.mic_gate_db,
        },
        aec_ref,
    )?;
    pipes.mic_pipe = Some(mic_pipe);

    let args = ffmpeg::build_mic_check_args(
        &pipes.mic_pipe.as_ref().unwrap().input_url,
        cfg.audio.mic_denoise,
        cfg.audio.mic_speaker_gate,
        wav_path,
    );
    if cancel.load(Ordering::SeqCst) {
        return Err("Mic check cancelled".into());
    }
    let mut child = ffmpeg::ffmpeg_command()
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run ffmpeg for mic check: {e}"))?;

    let stderr_handle = child.stderr.take().map(|stderr| {
        thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = stderr.take(16 * 1024).read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"q\n");
                let _ = stdin.flush();
            }
            if let Some(p) = &pipes.mic_pipe {
                p.request_stop();
            }
            if let Some(d) = &pipes.desk_mon {
                d.request_stop();
            }
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            drop(pipes);
            return Err("Mic check cancelled".into());
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    if let Some(p) = &pipes.mic_pipe {
                        p.request_stop();
                    }
                    if let Some(d) = &pipes.desk_mon {
                        d.request_stop();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    let err = stderr_handle
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    drop(pipes);
                    let trimmed = err.trim();
                    return if trimmed.is_empty() {
                        Err("Mic check timed out".into())
                    } else {
                        Err(format!("Mic check timed out: {trimmed}"))
                    };
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                if let Some(p) = &pipes.mic_pipe {
                    p.request_stop();
                }
                if let Some(d) = &pipes.desk_mon {
                    d.request_stop();
                }
                let _ = child.kill();
                let _ = child.wait();
                let err = stderr_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                drop(pipes);
                let trimmed = err.trim();
                return if trimmed.is_empty() {
                    Err(format!("Mic check process error: {e}"))
                } else {
                    Err(format!("Mic check process error: {e} ({trimmed})"))
                };
            }
        }
    };

    if let Some(p) = &pipes.mic_pipe {
        p.request_stop();
    }
    if let Some(d) = &pipes.desk_mon {
        d.request_stop();
    }
    let mic_err = pipes.mic_pipe.as_ref().and_then(|p| p.take_error());
    drop(pipes);

    let err = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status.success() {
        if let Some(m_err) = mic_err {
            return Err(format!("{m_err} (ffmpeg exited {status})"));
        }
        return Err(format!("ffmpeg exited ({status}): {}", err.trim()));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Mic check cancelled".into());
    }
    let wav_len = fs::metadata(wav_path).map(|m| m.len()).unwrap_or(0);
    if wav_len <= 44 {
        if let Some(m_err) = mic_err {
            return Err(m_err);
        }
        return Err("Mic check recorded no audio".into());
    }

    let _ = tx.send(MicCheckEvent::Phase(
        check_gen,
        MicCheckStage::Playing,
        "Playing back mic check...",
    ));
    wake();
    if cancel.load(Ordering::Relaxed) {
        return Err("Mic check cancelled".into());
    }
    crate::audio::play_wav_blocking(wav_path, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("Mic check cancelled".into());
    }
    Ok(())
}
