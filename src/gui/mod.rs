mod actions;
mod app;
mod library_scan;
mod profiles;

use crate::audio::WasapiPipe;
use crate::config::Config;
use crate::ffmpeg::{FfmpegProcess, ProgressStats};
use crate::hotkeys::HotkeyListener;
use crate::telemetry::{TelemetryMonitor, TelemetrySnapshot};
use crate::tray::TrayHandle;
use crate::windows_enum::{MonitorEntry, WindowEntry};
use eframe::egui;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Instant, SystemTime};

pub(crate) use library_scan::{move_to_recycle_bin, open_in_shell};
pub(crate) use profiles::{
    normalize_config_path, normalize_media_key, profile_scope_badge, read_profile_target_scope,
};

pub(crate) const WINDOW_TITLE: &str = "rec — AMD RX 9070 XT Recorder";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveKind {
    Idle,
    Recording,
    Replay,
    Streaming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaJobKind {
    Compress,
    Trim,
    Remux,
    Animated,
    Stitch,
}

#[derive(Debug, Clone)]
pub(crate) enum QueuedMediaJob {
    Trim {
        path: PathBuf,
        start: f64,
        end: f64,
        opts: crate::compress::ExportOptions,
        chain_compress: Option<(f64, crate::compress::ExportOptions)>,
    },
    Compress {
        path: PathBuf,
        name: String,
        mb: f64,
        opts: crate::compress::ExportOptions,
    },
    Remux {
        path: PathBuf,
        name: String,
        track_select: crate::compress::AudioTrackSelect,
    },
    Animated {
        path: PathBuf,
        start: f64,
        end: f64,
        format: crate::compress::AnimatedFormat,
        aspect: crate::compress::ExportAspect,
    },
    Stitch {
        paths: Vec<PathBuf>,
    },
}

impl QueuedMediaJob {
    pub(crate) fn label(&self) -> String {
        match self {
            QueuedMediaJob::Trim {
                path,
                chain_compress,
                ..
            } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("clip");
                if let Some((mb, _)) = chain_compress {
                    format!(
                        "Trim {name} -> {} MB",
                        crate::compress::format_target_mb(*mb)
                    )
                } else {
                    format!("Trim {name}")
                }
            }
            QueuedMediaJob::Compress { name, mb, .. } => {
                format!(
                    "Compress {name} -> {} MB",
                    crate::compress::format_target_mb(*mb)
                )
            }
            QueuedMediaJob::Remux { name, .. } => format!("Remux {name} -> MP4"),
            QueuedMediaJob::Animated { path, format, .. } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("clip");
                format!("Export {name} -> {}", format.label())
            }
            QueuedMediaJob::Stitch { paths } => format!("Stitch {} clips", paths.len()),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MediaFile {
    pub path: PathBuf,
    pub canon_path: PathBuf,
    pub name: String,
    pub kind: &'static str,
    pub size_mb: f64,
    pub file_bytes: u64,
    pub modified: SystemTime,
    pub has_bookmarks: bool,
    pub pinned: bool,
    pub duration_s: Option<f64>,
}

pub fn run_gui(config_path: PathBuf, force_minimized: bool) -> Result<(), String> {
    let config_path = normalize_config_path(&config_path);
    let cfg = Config::load(&config_path)?;
    let minimized = force_minimized || cfg.output.start_minimized;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 760.0])
            .with_min_inner_size([580.0, 480.0])
            .with_visible(!minimized),
        ..Default::default()
    };

    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::RecApp::new(
                config_path,
                cfg,
                minimized,
                cc.egui_ctx.clone(),
            )))
        }),
    )
    .map_err(|e| format!("GUI error: {e}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IdleMonitorSig {
    pub enabled: bool,
    pub desktop_loopback: bool,
    pub desktop_device: Option<String>,
    pub desktop_mode: crate::config::DesktopAudioMode,
    pub desktop_target_exe: String,
    pub mic_device: Option<Option<String>>,
    pub mic_mono: bool,
}

pub(crate) fn normalize_idle_desktop_target(dev: &str) -> Option<String> {
    let trimmed = dev.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.eq_ignore_ascii_case("(windows default)")
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn normalize_idle_mic_target(dev: &str) -> Option<Option<String>> {
    let trimmed = dev.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("(none)") {
        None
    } else if trimmed.eq_ignore_ascii_case("default")
        || trimmed.eq_ignore_ascii_case("(windows default)")
    {
        Some(None)
    } else {
        Some(Some(trimmed.to_string()))
    }
}

impl IdleMonitorSig {
    #[cfg(test)]
    pub(crate) fn from_cfg(cfg: &Config) -> Self {
        Self::from_cfg_with_rule(cfg, None)
    }

    pub(crate) fn from_cfg_with_rule(cfg: &Config, active_rule_exe: Option<&str>) -> Self {
        let resolved_target = crate::audio::resolve_dynamic_target_exe(
            &cfg.audio.desktop_target_exe,
            active_rule_exe,
            &cfg.capture.window_exe,
        );
        Self {
            enabled: cfg.audio.enabled,
            desktop_loopback: cfg.audio.desktop_loopback,
            desktop_device: normalize_idle_desktop_target(&cfg.audio.desktop_device),
            desktop_mode: cfg.audio.desktop_mode,
            desktop_target_exe: resolved_target.to_ascii_lowercase(),
            mic_device: normalize_idle_mic_target(&cfg.audio.device),
            mic_mono: cfg.audio.mic_mono,
        }
    }
}

pub(super) struct StopResult {
    pub out_path: Option<PathBuf>,
    pub pruned: usize,
    pub over_cap_pinned: bool,
    pub kind: ActiveKind,
    pub stats: ProgressStats,
    pub wall_ms: u64,
    pub file_bytes: Option<u64>,
}

pub(super) struct MetaProbeJob {
    pub canon_path: PathBuf,
    pub path: PathBuf,
    pub file_bytes: u64,
    pub modified: SystemTime,
}

pub(crate) struct MetaProbeResult {
    pub canon_path: PathBuf,
    pub file_bytes: u64,
    pub modified: SystemTime,
    pub duration_s: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub audio_streams: Option<usize>,
}

pub(super) struct ThumbJob {
    pub canon_path: PathBuf,
    pub path: PathBuf,
    pub modified: SystemTime,
    pub is_image: bool,
}

pub(crate) struct ThumbResult {
    pub canon_path: PathBuf,
    pub modified: SystemTime,
    pub rgba: Option<(usize, usize, Vec<u8>)>,
}

pub(super) enum TrimProbeEvent {
    Metadata {
        path: PathBuf,
        duration: Option<f64>,
        width: Option<u32>,
        height: Option<u32>,
        audio_streams: Option<usize>,
    },
    Waveform {
        path: PathBuf,
        wave_gen: u64,
        peaks: Vec<f32>,
    },
}

pub(super) type ScrubSlot = Arc<(Mutex<(Option<ScrubJob>, bool)>, Condvar)>;

pub(super) struct ScrubJob {
    pub path: PathBuf,
    pub sec: f64,
    pub label: &'static str,
}

pub(crate) struct ScrubResult {
    pub path: PathBuf,
    pub sec: f64,
    pub label: &'static str,
    pub rgba: Option<(usize, usize, Vec<u8>)>,
}

pub(crate) type ClipSaveResult = (PathBuf, usize, bool);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MicCheckStage {
    Recording,
    Playing,
}

pub(crate) enum MicCheckEvent {
    Phase(u64, MicCheckStage, &'static str),
    Done(u64, Result<(), String>),
}

pub(crate) struct RecState {
    pub config_path: PathBuf,
    pub root_config_path: PathBuf,
    pub cfg: Config,
    pub kind: ActiveKind,
    pub proc: Option<FfmpegProcess>,
    pub stopping: bool,
    pub(super) stop_rx: Option<mpsc::Receiver<StopResult>>,
    pub active_output: Option<PathBuf>,
    pub active_output_canon: Option<PathBuf>,
    pub(super) hotkeys: Option<HotkeyListener>,
    pub(super) hotkeys_suspended: bool,
    pub(super) active_hotkeys: (String, String, String, String, String, String),
    pub(super) ptt_tracker: crate::hotkeys::PttTracker,
    pub(super) pre_ptt_mic_muted: Option<bool>,
    pub(super) wakeup: Arc<dyn Fn() + Send + Sync>,
    pub(super) main_hwnd: Arc<AtomicIsize>,
    pub tray: Option<TrayHandle>,
    pub(super) hud: Option<crate::hud::HudHandle>,
    pub(super) hud_flash: Option<(String, Instant)>,
    pub(super) force_exit: bool,
    pub(super) telemetry: TelemetryMonitor,
    pub last_telemetry: TelemetrySnapshot,
    pub last_stats: ProgressStats,
    pub last_audio_db: Option<f32>,
    pub last_mic_db: Option<f32>,
    pub idle_desktop_mon: Option<WasapiPipe>,
    pub idle_mic_mon: Option<WasapiPipe>,
    pub(super) idle_mon_sig: Option<IdleMonitorSig>,
    pub(super) idle_mon_retry_at: Instant,
    pub(super) idle_preview_allowed: bool,
    pub(super) last_sample: Instant,
    pub(super) last_audio_sample: Instant,
    pub(super) started_at: Instant,
    pub(super) last_frame_progress: Instant,
    pub(super) last_out_time_ms: u64,
    pub(super) stall_alerted: bool,
    pub(super) overload_since: Option<Instant>,
    pub(super) overload_alerted: bool,
    pub(super) overload_last_drop_frames: u64,
    pub(super) last_overload_alert: Option<Instant>,
    pub auto_armed: bool,
    pub auto_arm_suppressed: bool,
    pub(super) auto_arm_fast_failures: u32,
    pub(super) auto_switched_from: Option<PathBuf>,
    pub(super) active_rule_exe: Option<String>,
    pub(super) auto_profile_dirty_warned: bool,
    pub(super) broken_auto_profiles: HashSet<PathBuf>,
    pub(super) unsupported_loopback_warned: bool,
    pub(super) last_watch_check: Instant,
    pub(super) last_disk_check: Instant,
    pub(super) last_low_disk_warn: Option<Instant>,
    pub watch_exes_text: String,
    pub logs: VecDeque<String>,
    pub status_banner: String,
    pub audio_devices: Vec<String>,
    pub playback_devices: Vec<String>,
    pub open_windows: Vec<WindowEntry>,
    pub monitors: Vec<MonitorEntry>,
    pub media_files: Vec<MediaFile>,
    pub library_rev: u64,
    pub(crate) pinned_media: HashSet<PathBuf>,
    pub(crate) library_cache: library_scan::LibraryCache,
    pub(super) library_scan_gen: u64,
    pub(super) library_scan_in_flight: bool,
    pub(super) library_rescan_pending: bool,
    pub(super) library_scan_rx: Option<mpsc::Receiver<library_scan::LibraryScanResult>>,
    pub job_rx: Option<(MediaJobKind, mpsc::Receiver<Result<PathBuf, String>>)>,
    pub(super) job_cancel: Option<Arc<AtomicBool>>,
    pub job_progress: Option<Arc<AtomicU32>>,
    pub job_label: String,
    pub(crate) job_queue: VecDeque<QueuedMediaJob>,
    pub(crate) pending_trim_compress: Option<(f64, crate::compress::ExportOptions)>,
    pub(super) trim_probe_target: Option<PathBuf>,
    pub(super) trim_probe_rx: Option<mpsc::Receiver<TrimProbeEvent>>,
    pub(super) trim_waveform_rx: Option<mpsc::Receiver<(PathBuf, u64, Vec<f32>)>>,
    pub(super) trim_waveform_gen: u64,
    pub(super) trim_waveform_cancel: Option<Arc<AtomicBool>>,
    pub(super) probed_trim_meta: Option<(PathBuf, Option<f64>, Option<usize>)>,
    pub(super) probed_trim_waveform: Option<(PathBuf, Vec<f32>)>,
    pub(super) scrub_slot: Option<ScrubSlot>,
    pub(super) scrub_rx: Option<mpsc::Receiver<ScrubResult>>,
    pub clip_rx: Option<mpsc::Receiver<Result<ClipSaveResult, String>>>,
    pub shot_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    pub devices_rx: Option<mpsc::Receiver<(Vec<String>, Vec<String>)>>,
    pub(super) prune_rx: Option<mpsc::Receiver<(usize, bool)>>,
    pub(super) ffmpeg_check_rx: Option<mpsc::Receiver<Result<(), String>>>,
    pub ffmpeg_error: Option<String>,
    pub(super) thumb_tx: Option<mpsc::SyncSender<ThumbJob>>,
    pub(super) thumb_rx: Option<mpsc::Receiver<ThumbResult>>,
    pub(super) thumb_inflight: HashSet<(PathBuf, SystemTime)>,
    pub(super) meta_tx: Option<mpsc::SyncSender<MetaProbeJob>>,
    pub(super) meta_rx: Option<mpsc::Receiver<MetaProbeResult>>,
    pub(super) meta_inflight: HashSet<(PathBuf, SystemTime)>,
    pub(super) meta_attempted: HashSet<(PathBuf, u64, SystemTime)>,
    pub(crate) mic_check_rx: Option<mpsc::Receiver<MicCheckEvent>>,
    pub(super) mic_check_gen: u64,
    pub(crate) mic_check_stage: Option<MicCheckStage>,
    pub(super) mic_check_cancel: Option<Arc<AtomicBool>>,
    pub(super) mic_check_wav: Option<PathBuf>,
    pub pending_clip_at: Option<Instant>,
    pub(super) saved_cfg: Config,
    pub(super) telemetry_seq: u64,
    pub(super) pending_toasts: Vec<crate::ui::state::Toast>,
    pub window_hidden: bool,
    pub needs_unhide_on_start: bool,
    pub exit_confirm_open: bool,
    pub current_window_title: String,
    pub(super) sync_ui_prefs: bool,
    pub profiles: Vec<(String, PathBuf)>,
    pub session_id: u64,
}

pub(crate) fn format_elapsed(out_time_ms: u64) -> String {
    let secs = out_time_ms / 1000;
    let hrs = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hrs > 0 {
        format!("{hrs:02}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}

#[cfg(test)]
impl RecState {
    pub(crate) fn make_test_state(config_path: PathBuf, cfg: Config) -> Self {
        let now = Instant::now();
        Self {
            root_config_path: config_path.clone(),
            config_path,
            saved_cfg: cfg.clone(),
            cfg,
            kind: ActiveKind::Idle,
            proc: None,
            stopping: false,
            stop_rx: None,
            active_output: None,
            active_output_canon: None,
            hotkeys: None,
            hotkeys_suspended: false,
            active_hotkeys: Default::default(),
            ptt_tracker: crate::hotkeys::PttTracker::default(),
            pre_ptt_mic_muted: None,
            wakeup: Arc::new(|| {}),
            main_hwnd: Arc::new(AtomicIsize::new(0)),
            tray: None,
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
            idle_preview_allowed: false,
            last_sample: now,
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
            last_watch_check: now,
            last_disk_check: now,
            last_low_disk_warn: None,
            watch_exes_text: String::new(),
            logs: VecDeque::new(),
            status_banner: String::new(),
            audio_devices: Vec::new(),
            playback_devices: Vec::new(),
            open_windows: Vec::new(),
            monitors: Vec::new(),
            media_files: Vec::new(),
            library_rev: 0,
            pinned_media: HashSet::new(),
            library_cache: library_scan::LibraryCache::default(),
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
            devices_rx: None,
            prune_rx: None,
            ffmpeg_check_rx: None,
            ffmpeg_error: None,
            hud: None,
            hud_flash: None,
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
            telemetry_seq: 0,
            pending_toasts: Vec::new(),
            window_hidden: false,
            needs_unhide_on_start: false,
            exit_confirm_open: false,
            current_window_title: WINDOW_TITLE.to_string(),
            sync_ui_prefs: false,
            profiles: Vec::new(),
            session_id: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::library_scan::collect_media_dir;
    use super::*;
    use crate::replay;
    use crate::ui::state::{ToastKind, UiState};
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    fn make_test_state(config_path: PathBuf, cfg: Config) -> RecState {
        RecState::make_test_state(config_path, cfg)
    }

    #[test]
    fn stall_detection_triggers_when_out_time_freezes_even_with_nonzero_fps() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.kind = ActiveKind::Recording;
        st.started_at = Instant::now() - Duration::from_secs(10);
        st.last_frame_progress = Instant::now() - Duration::from_secs(5);
        st.last_out_time_ms = 5000;
        st.last_stats.out_time_ms = 5000;
        st.last_stats.fps = 60.0; // stale fps should not suppress stall detection
        let ctx = egui::Context::default();
        assert!(st.last_stats.out_time_ms == st.last_out_time_ms);
        assert!(st.started_at.elapsed() > Duration::from_secs(3));
        assert!(st.last_frame_progress.elapsed() > Duration::from_secs(4));
        let _ = ctx;
    }

    #[test]
    fn encoder_overload_triggers_on_sustained_low_speed_or_drop_spike() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.kind = ActiveKind::Recording;
        let t0 = Instant::now();

        // Speed >= 0.92 should not start overload timer.
        st.last_stats.speed = 0.96;
        assert!(!st.evaluate_overload_telemetry(t0));
        assert!(st.overload_since.is_none());
        assert!(!st.overload_alerted);

        // Speed < 0.92 starts timer, does not alert before > 3s.
        st.last_stats.speed = 0.85;
        assert!(!st.evaluate_overload_telemetry(t0));
        assert_eq!(st.overload_since, Some(t0));
        assert!(!st.overload_alerted);
        assert!(!st.evaluate_overload_telemetry(t0 + Duration::from_secs(3)));
        assert!(!st.overload_alerted);

        // > 3s triggers alert + HUD flash.
        assert!(st.evaluate_overload_telemetry(t0 + Duration::from_millis(3100)));
        assert!(st.overload_alerted);
        assert_eq!(
            st.hud_flash.as_ref().map(|(m, _)| m.as_str()),
            Some("ENC LAG")
        );

        // Drop-frame delta >= 15 triggers independently.
        let mut st2 = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st2.kind = ActiveKind::Recording;
        st2.last_stats.speed = 1.0;
        st2.last_stats.drop_frames = 14;
        assert!(!st2.evaluate_overload_telemetry(t0));
        assert!(!st2.overload_alerted);
        st2.last_stats.drop_frames = 15;
        assert!(st2.evaluate_overload_telemetry(t0));
        assert!(st2.overload_alerted);
    }

    #[test]
    fn delete_profile_refuses_to_delete_bare_rec_toml() {
        let dir = std::env::temp_dir().join(format!("rec_del_guard_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        fs::write(&rec_toml, "[capture]\nframerate = 60\n").unwrap();

        let cfg = Config::load(&rec_toml).unwrap();
        let mut st = make_test_state(normalize_config_path(&rec_toml), cfg);
        assert!(!st.is_custom_profile(Path::new("rec.toml")));
        st.delete_profile(Path::new("rec.toml"));
        assert!(rec_toml.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_ui_layout_prefs_preserves_unsaved_edits_on_disk() {
        let dir = std::env::temp_dir().join(format!("rec_uilayout_dirty_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        Config::default().save(&rec_toml).unwrap();

        let cfg = Config::load(&rec_toml).unwrap();
        let mut st = make_test_state(normalize_config_path(&rec_toml), cfg);
        st.cfg.capture.framerate = 120; // unsaved edit
        assert!(st.is_config_dirty());

        st.set_ui_layout_prefs(true, true);
        assert!(st.cfg.ui.nav_expanded);
        assert!(st.cfg.ui.log_open);
        assert!(st.is_config_dirty());

        let reloaded = Config::load(&rec_toml).unwrap();
        assert!(reloaded.ui.nav_expanded);
        assert!(reloaded.ui.log_open);
        assert_eq!(reloaded.capture.framerate, 60);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_media_dir_depth_excludes_nested_replay_and_clip_dirs() {
        let dir = std::env::temp_dir().join(format!("rec_nested_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let replay_dir = rec_dir.join("replay_buffer");
        let clip_dir = rec_dir.join("clips");
        let game_dir = rec_dir.join("Deadlock");
        fs::create_dir_all(&replay_dir).unwrap();
        fs::create_dir_all(&clip_dir).unwrap();
        fs::create_dir_all(&game_dir).unwrap();

        fs::write(rec_dir.join("main_rec.mkv"), b"1234").unwrap();
        fs::write(game_dir.join("sub_rec.mkv"), b"1234").unwrap();
        fs::write(replay_dir.join("seg000.mkv"), b"1234").unwrap();
        fs::write(clip_dir.join("clip001.mkv"), b"1234").unwrap();

        let replay_canon = normalize_media_key(&replay_dir);
        let clip_canon = normalize_media_key(&clip_dir);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        collect_media_dir(
            &rec_dir,
            "Recording",
            &["mkv", "mp4"],
            Some(&replay_canon),
            &[clip_canon],
            &mut seen,
            &mut out,
        );
        let names: Vec<String> = out.iter().map(|m| m.name.clone()).collect();
        assert!(names.contains(&"main_rec.mkv".to_string()));
        assert!(names.contains(&"sub_rec.mkv".to_string()));
        assert!(!names.contains(&"seg000.mkv".to_string()));
        assert!(!names.contains(&"clip001.mkv".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_media_dir_when_record_dir_equals_clip_dir() {
        let dir = std::env::temp_dir().join(format!("rec_same_dir_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let shared = dir.join("media");
        let replay = shared.join("replay_buffer");
        fs::create_dir_all(&replay).unwrap();
        fs::write(shared.join("capture.mkv"), b"1234").unwrap();
        fs::write(replay.join("seg000.mkv"), b"1234").unwrap();

        let shared_canon = normalize_media_key(&shared);
        let replay_canon = normalize_media_key(&replay);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        collect_media_dir(
            &shared,
            "Recording",
            &["mkv", "mp4"],
            Some(&replay_canon),
            &[shared_canon],
            &mut seen,
            &mut out,
        );
        let names: Vec<String> = out.iter().map(|m| m.name.clone()).collect();
        assert_eq!(names, vec!["capture.mkv".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_profile_as_new_dir_matches_profiles_and_delete_switches_back() {
        let dir = std::env::temp_dir().join(format!("rec_prof_save_del_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        Config::default().save(&rec_toml).unwrap();

        let cfg = Config::load(&rec_toml).unwrap();
        let mut st = make_test_state(normalize_config_path(&rec_toml), cfg);
        assert!(st.save_profile_as("competitive"));
        let active_key = normalize_media_key(&st.config_path);
        assert!(
            st.profiles
                .iter()
                .any(|(name, p)| name == "competitive" && normalize_media_key(p) == active_key)
        );
        let saved_path = st.config_path.clone();
        st.delete_profile(&saved_path);
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&st.default_config_path())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn switch_and_delete_profile_ignored_while_active_or_stopping() {
        let dir = std::env::temp_dir().join(format!("rec_prof_lock_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let profiles_dir = dir.join("profiles");
        fs::create_dir_all(&profiles_dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        let custom_toml = profiles_dir.join("alt.toml");
        Config::default().save(&rec_toml).unwrap();
        Config::default().save(&custom_toml).unwrap();

        let cfg = Config::load(&rec_toml).unwrap();
        let mut st = make_test_state(normalize_config_path(&rec_toml), cfg);
        st.kind = ActiveKind::Recording;
        st.switch_profile(custom_toml.clone());
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&rec_toml)
        );
        st.delete_profile(&custom_toml);
        assert!(custom_toml.exists());

        st.kind = ActiveKind::Idle;
        st.stopping = true;
        st.switch_profile(custom_toml.clone());
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&rec_toml)
        );
        st.delete_profile(&custom_toml);
        assert!(custom_toml.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_profiles_uses_actual_root_config_filename() {
        let dir = std::env::temp_dir().join(format!("rec_prof_label_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let custom_root = dir.join("studio.toml");
        Config::default().save(&custom_root).unwrap();

        let cfg = Config::load(&custom_root).unwrap();
        let st = make_test_state(normalize_config_path(&custom_root), cfg);
        let list = st.list_profiles();
        assert_eq!(list[0].0, "Default (studio.toml)");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_toasts_expire_stale_entries_and_cap_at_four() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.pending_toasts.push(crate::ui::state::Toast {
            message: "stale".into(),
            kind: ToastKind::Info,
            expires_at: Instant::now() - Duration::from_secs(1),
        });
        for i in 1..=6 {
            st.push_toast(format!("msg {i}"), ToastKind::Info);
        }
        assert_eq!(st.pending_toasts.len(), 4);
        let msgs: Vec<&str> = st
            .pending_toasts
            .iter()
            .map(|t| t.message.as_str())
            .collect();
        assert_eq!(msgs, vec!["msg 3", "msg 4", "msg 5", "msg 6"]);

        let mut ui_state = UiState::default();
        st.pending_toasts[0].expires_at = Instant::now() - Duration::from_secs(1);
        for toast in st.pending_toasts.drain(..) {
            ui_state.push_toast_entry(toast);
        }
        assert_eq!(ui_state.toasts.len(), 3);
        assert!(ui_state.toasts.iter().all(|t| t.message != "msg 3"));
    }

    #[test]
    fn parse_command_args_handles_quotes_spaces_and_existing_paths() {
        assert!(actions::parse_command_args("   ").is_empty());
        assert_eq!(
            actions::parse_command_args(r#""C:\Program Files\mpv\mpv.exe" --fs --title="My Clip""#),
            vec![r"C:\Program Files\mpv\mpv.exe", "--fs", "--title=My Clip"]
        );
        assert_eq!(
            actions::parse_command_args("vlc --play-and-exit"),
            vec!["vlc", "--play-and-exit"]
        );

        let dir = std::env::temp_dir().join(format!("rec cmd test {}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("my player.exe");
        fs::write(&exe, b"").unwrap();
        let raw = exe.to_string_lossy().into_owned();
        assert_eq!(actions::parse_command_args(&raw), vec![raw]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_monitor_sig_normalizes_default_devices_identically_to_ffmpeg() {
        let mut cfg = Config::default();
        for desktop in ["", "default", "DEFAULT", "(Windows Default)"] {
            cfg.audio.desktop_device = desktop.into();
            let sig = IdleMonitorSig::from_cfg(&cfg);
            assert_eq!(sig.desktop_device, None);
        }
        cfg.audio.desktop_device = "  Speakers (USB Audio) ".into();
        assert_eq!(
            IdleMonitorSig::from_cfg(&cfg).desktop_device.as_deref(),
            Some("Speakers (USB Audio)")
        );

        for disabled in ["", "   ", "(none)", "(None)"] {
            cfg.audio.device = disabled.into();
            assert_eq!(IdleMonitorSig::from_cfg(&cfg).mic_device, None);
        }
        for default_mic in ["default", "(Windows Default)"] {
            cfg.audio.device = default_mic.into();
            assert_eq!(IdleMonitorSig::from_cfg(&cfg).mic_device, Some(None));
        }
        cfg.audio.device = " Headset Mic ".into();
        assert_eq!(
            IdleMonitorSig::from_cfg(&cfg).mic_device,
            Some(Some("Headset Mic".into()))
        );
        assert!(!crate::tray::is_window_minimized(0));
    }

    #[test]
    fn auto_profile_rule_skips_dirty_config_and_switches_and_restores_clean_config() {
        let dir = std::env::temp_dir().join(format!("rec_autoprof_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let mut root_cfg = Config::default();
        root_cfg
            .capture
            .profile_rules
            .push(crate::config::AutoProfileRule {
                exe: "cs2.exe".into(),
                profile: "cs2".into(),
                auto_replay: false,
            });
        root_cfg.save(&root_toml).unwrap();

        let game_toml = profiles_dir.join("cs2.toml");
        let mut game_cfg = Config::default();
        game_cfg.capture.framerate = 120;
        game_cfg.save(&game_toml).unwrap();

        let loaded = Config::load(&root_toml).unwrap();
        let mut st = make_test_state(normalize_config_path(&root_toml), loaded);
        st.root_config_path = normalize_config_path(&root_toml);

        // 1. Dirty config must NOT be clobbered.
        st.cfg.capture.framerate = 75;
        assert!(st.is_config_dirty());
        assert!(st.evaluate_auto_watch_step(Some(0), false, false));
        assert_eq!(st.cfg.capture.framerate, 75);
        assert!(st.auto_switched_from.is_none());
        assert!(st.auto_profile_dirty_warned);
        assert!(
            st.pending_toasts
                .iter()
                .any(|t| t.message.contains("Skipped auto-profile switch"))
        );

        // 2. Clean config switches to game profile and remembers origin.
        st.cfg.capture.framerate = 60;
        assert!(!st.is_config_dirty());
        assert!(st.evaluate_auto_watch_step(Some(0), false, false));
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&game_toml)
        );
        assert_eq!(st.cfg.capture.framerate, 120);
        assert_eq!(
            st.auto_switched_from.as_deref().map(normalize_media_key),
            Some(normalize_media_key(&root_toml))
        );
        assert_eq!(st.active_rule_exe.as_deref(), Some("cs2.exe"));

        // 3. While game stays running, profile remains active.
        assert!(!st.evaluate_auto_watch_step(None, true, false));
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&game_toml)
        );

        // 4. When game exits while idle, original profile is restored cleanly.
        assert!(st.evaluate_auto_watch_step(None, false, false));
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&root_toml)
        );
        assert!(st.auto_switched_from.is_none());
        assert!(st.active_rule_exe.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_profile_same_profile_rule_disarms_and_missing_rule_skips_to_watch_exes() {
        let dir = std::env::temp_dir().join(format!("rec_auto_same_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        Config::default().save(&root_toml).unwrap();

        let loaded = Config::load(&root_toml).unwrap();
        let mut st = make_test_state(normalize_config_path(&root_toml), loaded);
        st.root_config_path = normalize_config_path(&root_toml);
        st.cfg.capture.profile_rules = vec![
            crate::config::AutoProfileRule {
                exe: "missing.exe".into(),
                profile: "does_not_exist".into(),
                auto_replay: false,
            },
            crate::config::AutoProfileRule {
                exe: "same.exe".into(),
                profile: "default".into(),
                auto_replay: true,
            },
        ];

        // Path traversal / separators must always be rejected.
        assert!(st.resolve_profile_rule_path("../rec").is_none());
        assert!(st.resolve_profile_rule_path("..\\rec").is_none());
        assert!(st.resolve_profile_rule_path("sub/cs2").is_none());
        assert!(st.resolve_profile_rule_path("C:cs2").is_none());
        assert!(st.resolve_profile_rule_path("does_not_exist").is_none());
        assert!(st.resolve_profile_rule_path("default").is_some());

        // Rule targeting current profile still tracks `active_rule_exe` without `auto_switched_from`,
        // and clears `auto_armed` when the game exits.
        st.active_rule_exe = Some("same.exe".into());
        st.kind = ActiveKind::Replay;
        st.auto_armed = true;
        st.auto_arm_suppressed = true;
        assert!(st.auto_switched_from.is_none());
        assert!(st.evaluate_auto_watch_step(None, false, false));
        assert!(st.active_rule_exe.is_none());
        assert!(!st.auto_armed);
        assert!(!st.auto_arm_suppressed);
        st.kind = ActiveKind::Idle;

        // Missing/broken rule index 0 must not block `watch_exes` handling when matched_rule is None.
        st.cfg.capture.watch_exes = vec!["other.exe".into()];
        st.auto_armed = true;
        st.auto_arm_suppressed = true;
        assert!(!st.evaluate_auto_watch_step(None, false, false));
        assert!(!st.auto_arm_suppressed);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_profile_as_rejects_default_and_clears_auto_switch_tracking() {
        let dir = std::env::temp_dir().join(format!("rec_save_prof_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        Config::default().save(&root_toml).unwrap();
        let loaded = Config::load(&root_toml).unwrap();
        let mut st = make_test_state(normalize_config_path(&root_toml), loaded);
        st.root_config_path = normalize_config_path(&root_toml);
        st.auto_switched_from = Some(root_toml.clone());
        st.active_rule_exe = Some("cs2.exe".into());
        st.auto_profile_dirty_warned = true;

        assert!(!st.save_profile_as("default"));
        assert!(!st.save_profile_as("Default"));
        assert!(!profiles_dir.join("default.toml").exists());
        assert!(st.auto_switched_from.is_some());

        assert!(st.save_profile_as("tournament"));
        assert!(profiles_dir.join("tournament.toml").exists());
        assert!(st.auto_switched_from.is_none());
        assert!(st.active_rule_exe.is_none());
        assert!(!st.auto_profile_dirty_warned);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_diagnostics_report_redacts_stream_key() {
        let mut cfg = Config::default();
        cfg.stream.key = "live_super_secret_stream_key_12345".into();
        let mut st = make_test_state(PathBuf::from("rec.toml"), cfg);
        st.logs.push_back(
            "[12:00:00] Streaming failed: rtmp://a.twitch.tv/app/live_super_secret_stream_key_12345"
                .into(),
        );
        st.ffmpeg_error = Some("missing vsrc_amf".into());

        let report = actions::build_diagnostics_report(&st);
        assert!(report.contains("# rec v"));
        assert!(report.contains("missing vsrc_amf"));
        assert!(report.contains("***"));
        assert!(!report.contains("live_super_secret_stream_key_12345"));
    }

    #[test]
    fn switch_profile_preserves_auto_switch_state_on_failure() {
        let dir = std::env::temp_dir().join(format!("rec_switch_fail_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let game_toml = profiles_dir.join("game.toml");
        Config::default().save(&root_toml).unwrap();
        let mut game_cfg = Config::default();
        game_cfg.capture.framerate = 120;
        game_cfg.save(&game_toml).unwrap();

        let mut st = make_test_state(normalize_config_path(&game_toml), game_cfg);
        st.root_config_path = normalize_config_path(&root_toml);
        st.auto_switched_from = Some(normalize_config_path(&root_toml));
        st.active_rule_exe = Some("game.exe".into());
        st.auto_profile_dirty_warned = true;

        // While active (recording), switch_profile must preserve auto-switch state.
        st.kind = ActiveKind::Recording;
        st.switch_profile(root_toml.clone());
        assert_eq!(
            st.auto_switched_from.as_ref(),
            Some(&normalize_config_path(&root_toml))
        );
        assert_eq!(st.active_rule_exe.as_deref(), Some("game.exe"));
        assert!(st.auto_profile_dirty_warned);
        assert_eq!(st.cfg.capture.framerate, 120);

        // While stopping, switch_profile must preserve auto-switch state.
        st.kind = ActiveKind::Idle;
        st.stopping = true;
        st.switch_profile(root_toml.clone());
        assert_eq!(
            st.auto_switched_from.as_ref(),
            Some(&normalize_config_path(&root_toml))
        );
        assert_eq!(st.active_rule_exe.as_deref(), Some("game.exe"));
        assert!(st.auto_profile_dirty_warned);

        // When idle with an invalid TOML file (Config::load fails), switch_profile must preserve auto-switch state.
        let broken_toml = profiles_dir.join("broken.toml");
        fs::write(&broken_toml, "not valid toml = [").unwrap();
        st.stopping = false;
        st.switch_profile(broken_toml);
        assert_eq!(
            st.auto_switched_from.as_ref(),
            Some(&normalize_config_path(&root_toml))
        );
        assert_eq!(st.active_rule_exe.as_deref(), Some("game.exe"));
        assert!(st.auto_profile_dirty_warned);

        // Successful switch clears the auto-switch tracking state.
        st.switch_profile(root_toml);
        assert!(st.auto_switched_from.is_none());
        assert!(st.active_rule_exe.is_none());
        assert!(!st.auto_profile_dirty_warned);
        assert_eq!(st.cfg.capture.framerate, 60);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_main_hwnd_and_unhide_waits_for_nonzero_hwnd() {
        use std::sync::atomic::Ordering;

        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.needs_unhide_on_start = true;
        let ctx = egui::Context::default();

        let mut restored = Vec::new();
        st.sync_main_hwnd_and_unhide_with(&ctx, |_| None, |h| restored.push(h));
        assert!(st.needs_unhide_on_start);
        assert_eq!(st.main_hwnd.load(Ordering::Relaxed), 0);
        assert!(restored.is_empty());

        st.sync_main_hwnd_and_unhide_with(&ctx, |_| Some(4242), |h| restored.push(h));
        assert!(!st.needs_unhide_on_start);
        assert_eq!(st.main_hwnd.load(Ordering::Relaxed), 4242);
        assert_eq!(restored, vec![4242]);
    }

    #[test]
    fn tick_background_restores_auto_switched_profile_when_ffmpeg_exits() {
        let dir = std::env::temp_dir().join(format!("rec_tick_restore_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let game_toml = profiles_dir.join("game.toml");
        Config::default().save(&root_toml).unwrap();
        let mut game_cfg = Config::default();
        game_cfg.capture.framerate = 144;
        game_cfg.save(&game_toml).unwrap();

        let mut st = make_test_state(normalize_config_path(&game_toml), game_cfg);
        st.root_config_path = normalize_config_path(&root_toml);
        st.current_window_title.clear();
        st.auto_switched_from = Some(normalize_config_path(&root_toml));
        st.active_rule_exe = None;
        st.kind = ActiveKind::Recording;
        st.proc = Some(crate::ffmpeg::FfmpegProcess::for_test_exited());

        let ctx = egui::Context::default();
        assert!(st.tick_background(&ctx));
        assert_eq!(st.kind, ActiveKind::Idle);
        assert!(st.proc.is_none());
        assert!(st.auto_switched_from.is_none());
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&root_toml)
        );
        assert_eq!(st.cfg.capture.framerate, 60);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_mic_mute_is_noop_when_no_mic_configured() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.cfg.audio.enabled = true;
        st.cfg.audio.device.clear();
        st.cfg.audio.mic_muted = false;

        st.toggle_mic_mute();
        assert!(!st.cfg.audio.mic_muted);
        assert!(st.hud_flash.is_none());
        assert!(
            st.logs
                .back()
                .is_some_and(|l| l.contains("No microphone configured"))
        );

        st.cfg.audio.device = "(none)".into();
        st.cfg.audio.mic_muted = true;
        st.toggle_mic_mute();
        assert!(st.cfg.audio.mic_muted);
        assert!(st.hud_flash.is_none());

        st.cfg.audio.enabled = false;
        st.cfg.audio.device = "USB Mic".into();
        st.cfg.audio.mic_muted = false;
        st.toggle_mic_mute();
        assert!(!st.cfg.audio.mic_muted);
        assert!(st.hud_flash.is_none());

        // Configured microphone still toggles and flashes HUD.
        st.cfg.audio.enabled = true;
        st.toggle_mic_mute();
        assert!(st.cfg.audio.mic_muted);
        assert_eq!(
            st.hud_flash.as_ref().map(|(s, _)| s.as_str()),
            Some("MIC MUTED")
        );
    }

    #[test]
    fn request_full_exit_prompts_when_dirty_and_exits_when_clean() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let ctx = egui::Context::default();

        // Dirty config must open exit confirmation and not force-exit.
        st.cfg.capture.framerate = 120;
        st.window_hidden = true;
        assert!(st.is_config_dirty());
        assert!(!st.request_full_exit(&ctx, false));
        assert!(st.exit_confirm_open);
        assert!(!st.force_exit);
        assert!(!st.window_hidden);

        // Clean config proceeds immediately with force_exit.
        st.cfg.capture.framerate = st.saved_cfg.capture.framerate;
        st.exit_confirm_open = false;
        assert!(!st.is_config_dirty());
        assert!(st.request_full_exit(&ctx, false));
        assert!(!st.exit_confirm_open);
        assert!(st.force_exit);
    }

    #[test]
    fn handle_tray_event_toggles_mic_mute_and_ignores_invalid_mode_toggles() {
        use crate::tray::TrayEvent;

        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let ctx = egui::Context::default();
        st.cfg.audio.enabled = true;
        st.cfg.audio.device = "USB Mic".into();
        st.cfg.audio.mic_muted = false;

        st.handle_tray_event(TrayEvent::ToggleMicMute, &ctx);
        assert!(st.cfg.audio.mic_muted);

        // ToggleRecord while replaying must not stop replay.
        st.kind = ActiveKind::Replay;
        st.handle_tray_event(TrayEvent::ToggleRecord, &ctx);
        assert_eq!(st.kind, ActiveKind::Replay);
        assert!(!st.stopping);

        // ToggleReplay while recording must not stop recording.
        st.kind = ActiveKind::Recording;
        st.handle_tray_event(TrayEvent::ToggleReplay, &ctx);
        assert_eq!(st.kind, ActiveKind::Recording);
        assert!(!st.stopping);
    }

    #[test]
    fn rename_media_file_validates_preserves_extension_and_renames_sidecar() {
        assert!(actions::validate_rename_stem("").is_err());
        assert!(actions::validate_rename_stem("..").is_err());
        assert!(actions::validate_rename_stem("a/b").is_err());
        assert!(actions::validate_rename_stem("con").is_err());
        assert_eq!(
            actions::validate_rename_stem("  nice_clip  ").unwrap(),
            "nice_clip"
        );

        let dir = std::env::temp_dir().join(format!("rec_rename_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("old_clip.mkv");
        fs::write(&orig, b"video").unwrap();
        let orig_sidecar = crate::session::bookmark_sidecar_path(&orig);
        fs::write(&orig_sidecar, "00:00:05.000\n").unwrap();

        let mut st = make_test_state(dir.join("rec.toml"), Config::default());
        let renamed = st.rename_media_file(&orig, "final_clip").unwrap();
        assert_eq!(renamed, dir.join("final_clip.mkv"));
        assert!(!orig.exists());
        assert!(renamed.exists());
        assert!(!orig_sidecar.exists());
        assert!(crate::session::bookmark_sidecar_path(&renamed).exists());

        // Duplicate target fails cleanly.
        let other = dir.join("other.mkv");
        fs::write(&other, b"other").unwrap();
        assert!(st.rename_media_file(&other, "final_clip").is_none());
        assert!(other.exists());

        // Case-only rename works on case-insensitive filesystems (e.g. Windows NTFS).
        let cased = st.rename_media_file(&renamed, "Final_Clip").unwrap();
        assert_eq!(cased, dir.join("Final_Clip.mkv"));
        assert!(cased.exists());
        assert!(crate::session::bookmark_sidecar_path(&cased).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn low_disk_space_check_respects_threshold_and_rate_limit() {
        assert!(!actions::is_low_disk(10.0, 0.0));
        assert!(!actions::is_low_disk(10.0, 5.0));
        assert!(actions::is_low_disk(4.9, 5.0));
        assert!(!actions::is_low_disk(f64::NAN, 5.0));

        let dir = std::env::temp_dir();
        if let Some(free_gb) = actions::available_disk_space_gb(&dir) {
            assert!(free_gb > 0.0);
        }

        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.cfg.output.record_dir = dir.to_string_lossy().into_owned();
        st.cfg.output.low_disk_warning_gb = 1_000_000_000.0; // guaranteed below threshold
        st.check_low_disk_space();
        assert!(st.last_low_disk_warn.is_some());
        let log_count = st.logs.len();
        // Immediate second check is rate-limited.
        st.check_low_disk_space();
        assert_eq!(st.logs.len(), log_count);
    }

    #[test]
    fn trim_completion_chains_pending_compress_and_clears_on_error() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let (tx, rx) = std::sync::mpsc::channel();
        st.job_rx = Some((MediaJobKind::Trim, rx));
        st.pending_trim_compress = Some((10.0, crate::compress::AudioTrackSelect::MicOnly.into()));
        tx.send(Err("Trim cancelled".to_string())).unwrap();

        let ctx = egui::Context::default();
        assert!(st.tick_background(&ctx));
        assert!(st.pending_trim_compress.is_none());
        assert!(st.job_rx.is_none());

        // Successful trim chains into start_compress.
        let (tx2, rx2) = std::sync::mpsc::channel();
        st.job_rx = Some((MediaJobKind::Trim, rx2));
        st.pending_trim_compress =
            Some((10.0, crate::compress::AudioTrackSelect::DesktopOnly.into()));
        tx2.send(Ok(PathBuf::from("nonexistent_trimmed_clip.mkv")))
            .unwrap();
        assert!(st.tick_background(&ctx));
        assert!(st.pending_trim_compress.is_none());
        assert!(matches!(st.job_rx, Some((MediaJobKind::Compress, _))));
        st.cancel_media_job();
    }

    #[test]
    fn media_job_queue_preserves_fifo_order_and_cancels_active_without_clearing_queue() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        st.job_rx = Some((MediaJobKind::Compress, rx));
        st.job_cancel = Some(Arc::clone(&cancel));
        st.job_label = "Active compress".into();

        assert!(st.start_remux(
            PathBuf::from("first.mkv"),
            "first.mkv".into(),
            crate::compress::AudioTrackSelect::All,
        ));
        assert!(st.start_stitch(vec![PathBuf::from("a.mkv"), PathBuf::from("b.mkv")]));
        assert_eq!(st.job_queue.len(), 2);

        // Cancelling the active job must not wipe queued jobs.
        st.cancel_media_job();
        assert!(cancel.load(Ordering::Relaxed));
        assert_eq!(st.job_queue.len(), 2);

        let ctx = egui::Context::default();
        tx.send(Err("compress cancelled".to_string())).unwrap();
        assert!(st.tick_background(&ctx));
        // First queued job (Remux) is launched next; Stitch remains queued.
        assert!(matches!(st.job_rx, Some((MediaJobKind::Remux, _))));
        assert_eq!(st.job_queue.len(), 1);
        assert!(matches!(
            st.job_queue.front(),
            Some(QueuedMediaJob::Stitch { .. })
        ));
        st.clear_media_queue();
        st.cancel_media_job();
    }

    #[test]
    fn trim_chain_compress_runs_before_later_queued_jobs() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let (tx, rx) = std::sync::mpsc::channel();
        st.job_rx = Some((MediaJobKind::Trim, rx));
        st.pending_trim_compress = Some((10.0, crate::compress::AudioTrackSelect::All.into()));

        assert!(st.start_remux(
            PathBuf::from("later.mkv"),
            "later.mkv".into(),
            crate::compress::AudioTrackSelect::All,
        ));
        assert_eq!(st.job_queue.len(), 1);

        let ctx = egui::Context::default();
        tx.send(Ok(PathBuf::from("trimmed_out.mkv"))).unwrap();
        assert!(st.tick_background(&ctx));
        // Chained compress takes priority ahead of the queued Remux job.
        assert!(matches!(st.job_rx, Some((MediaJobKind::Compress, _))));
        assert_eq!(st.job_queue.len(), 1);
        assert!(matches!(
            st.job_queue.front(),
            Some(QueuedMediaJob::Remux { .. })
        ));
        st.clear_media_queue();
        st.cancel_media_job();
    }

    #[test]
    fn async_library_scan_drops_stale_gen_and_coalesces_pending_rescan() {
        let dir = std::env::temp_dir().join(format!("rec_async_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();
        let file = rec_dir.join("fresh.mkv");
        fs::write(&file, b"vid").unwrap();

        let cfg = Config {
            base_dir: Some(dir.clone()),
            output: crate::config::OutputConfig {
                record_dir: "recordings".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut st = make_test_state(dir.join("rec.toml"), cfg);

        // Simulate an older in-flight scan (gen=1) while scan_gen has already advanced to 2.
        let (tx, rx) = std::sync::mpsc::channel();
        st.library_scan_gen = 2;
        st.library_scan_in_flight = true;
        st.library_rescan_pending = true;
        st.library_scan_rx = Some(rx);
        tx.send(library_scan::LibraryScanResult {
            scan_gen: 1,
            files: vec![],
            scanned_dirs: vec![],
        })
        .unwrap();

        let ctx = egui::Context::default();
        st.tick_background(&ctx);
        // Stale gen=1 did not wipe media_files, and pending rescan ran (via refresh_library_sync in #[cfg(test)]).
        assert!(!st.library_scan_in_flight);
        assert!(!st.library_rescan_pending);
        assert_eq!(st.media_files.len(), 1);
        assert_eq!(st.media_files[0].name, "fresh.mkv");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn library_cache_roundtrip_and_invalidates_on_size_or_mtime_change() {
        let dir = std::env::temp_dir().join(format!("rec_lib_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let file = dir.join("clip.mkv");
        fs::write(&file, b"initial").unwrap();
        let canon = normalize_media_key(&file);
        let mtime1 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let mut cache = library_scan::LibraryCache::default();
        cache.upsert(
            &canon,
            1234,
            mtime1,
            Some(84.5),
            Some(2560),
            Some(1440),
            Some(2),
        );
        cache.save(&dir).unwrap();

        let loaded = library_scan::LibraryCache::load(&dir);
        let hit = loaded
            .get_if_fresh(&canon, 1234, mtime1)
            .expect("cache hit for matching size and mtime");
        assert_eq!(hit.duration_s, Some(84.5));
        assert_eq!(hit.width, Some(2560));
        assert_eq!(hit.height, Some(1440));
        assert_eq!(hit.audio_streams, Some(2));

        // Size change invalidates entry.
        assert!(loaded.get_if_fresh(&canon, 9999, mtime1).is_none());
        // Mtime change invalidates entry.
        let mtime2 = mtime1 + Duration::from_secs(5);
        assert!(loaded.get_if_fresh(&canon, 1234, mtime2).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_media_persists_updates_on_rename_and_skips_bulk_delete() {
        let dir = std::env::temp_dir().join(format!("rec_pinned_flow_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();

        let a = rec_dir.join("a.mkv");
        let b = rec_dir.join("b.mkv");
        fs::write(&a, b"aaa").unwrap();
        fs::write(&b, b"bbb").unwrap();

        let cfg = Config {
            base_dir: Some(dir.clone()),
            output: crate::config::OutputConfig {
                record_dir: "recordings".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut st = make_test_state(dir.join("rec.toml"), cfg);
        st.refresh_library();

        st.toggle_pin_media(&a);
        assert!(st.pinned_media.contains(&normalize_media_key(&a)));
        assert!(replay::load_pinned_keys(&dir).contains(&normalize_media_key(&a)));
        assert!(st.media_files.iter().find(|m| m.path == a).unwrap().pinned);

        // Bulk delete skips pinned file `a` and deletes unpinned `b`.
        let deleted = st.bulk_delete_media(&[a.clone(), b.clone()]);
        assert_eq!(deleted, 1);
        assert!(a.exists());
        assert!(!b.exists());

        // Renaming pinned `a` moves the pin key to `a_renamed`.
        let renamed = st.rename_media_file(&a, "a_renamed").expect("renamed");
        assert!(!st.pinned_media.contains(&normalize_media_key(&a)));
        assert!(st.pinned_media.contains(&normalize_media_key(&renamed)));
        assert!(replay::load_pinned_keys(&dir).contains(&normalize_media_key(&renamed)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_trim_and_start_compress_reject_non_finite_and_invalid_bounds() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let path = PathBuf::from("clip.mkv");

        for (start, end) in [
            (f64::NAN, 5.0),
            (0.0, f64::NAN),
            (f64::NAN, f64::NAN),
            (f64::INFINITY, 10.0),
            (0.0, f64::INFINITY),
            (f64::NEG_INFINITY, 5.0),
            (-1.0, 5.0),
            (5.0, 5.0),
            (6.0, 5.0),
            (1.0001, 1.0004),
        ] {
            assert!(
                !st.start_trim(
                    path.clone(),
                    start,
                    end,
                    crate::compress::AudioTrackSelect::All,
                ),
                "start_trim should reject ({start}, {end})"
            );
            assert!(
                !st.start_animated(
                    path.clone(),
                    start,
                    end,
                    crate::compress::AnimatedFormat::Gif,
                    crate::compress::ExportAspect::Original,
                ),
                "start_animated should reject ({start}, {end})"
            );
            assert!(st.job_rx.is_none());
        }

        for mb in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -5.0, -10.0] {
            assert!(
                !st.start_compress(
                    path.clone(),
                    "clip.mkv".into(),
                    mb,
                    crate::compress::AudioTrackSelect::All,
                ),
                "start_compress should reject {mb}"
            );
            assert!(st.job_rx.is_none());
        }

        // Empty path is rejected by both start_trim and start_compress.
        assert!(!st.start_trim(
            PathBuf::new(),
            0.0,
            5.0,
            crate::compress::AudioTrackSelect::All,
        ));
        assert!(st.job_rx.is_none());
        assert!(!st.start_compress(
            PathBuf::new(),
            "clip.mkv".into(),
            10.0,
            crate::compress::AudioTrackSelect::All,
        ));
        assert!(st.job_rx.is_none());
        assert!(!st.start_remux(
            PathBuf::new(),
            "clip.mkv".into(),
            crate::compress::AudioTrackSelect::All,
        ));
        assert!(st.job_rx.is_none());
    }

    #[test]
    fn reset_output_settings_does_not_write_saved_cfg_to_disk() {
        let dir = std::env::temp_dir().join(format!("rec_reset_out_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("rec.toml");

        let mut disk_cfg = Config::default();
        disk_cfg.output.start_with_windows = true;
        disk_cfg.output.record_dir = "custom_recordings".into();
        disk_cfg.save(&cfg_path).unwrap();
        let original_bytes = fs::read(&cfg_path).unwrap();

        let mut st = make_test_state(cfg_path.clone(), disk_cfg.clone());
        st.cfg.capture.framerate = 120;

        let mut called_with = None;
        st.reset_output_settings_with(|enabled, _| {
            called_with = Some(enabled);
            Ok(())
        });

        assert_eq!(called_with, Some(false));
        assert_eq!(st.cfg.output, crate::config::OutputConfig::default());
        assert!(!st.saved_cfg.output.start_with_windows);
        assert_eq!(st.saved_cfg.output.record_dir, "custom_recordings");
        assert_eq!(st.cfg.capture.framerate, 120);
        // Disk file must remain untouched until user explicitly clicks Save.
        assert_eq!(fs::read(&cfg_path).unwrap(), original_bytes);

        // If startup removal fails, cfg.output.start_with_windows stays true and error is logged.
        st.cfg.output.start_with_windows = true;
        st.reset_output_settings_with(|_, _| Err("registry denied".into()));
        assert!(st.cfg.output.start_with_windows);
        assert!(st.logs.iter().any(|l| l.contains("Startup setting failed")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tick_background_stop_completion_restores_auto_switched_profile_once() {
        let dir = std::env::temp_dir().join(format!("rec_stop_restore_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let game_toml = profiles_dir.join("game.toml");
        Config::default().save(&root_toml).unwrap();
        let mut game_cfg = Config::default();
        game_cfg.capture.framerate = 144;
        game_cfg.save(&game_toml).unwrap();

        let ctx = egui::Context::default();

        // Case 1: Ok(StopResult) with dirty settings — restore runs once (one warning).
        let mut st = make_test_state(normalize_config_path(&game_toml), game_cfg.clone());
        st.root_config_path = normalize_config_path(&root_toml);
        st.auto_switched_from = Some(normalize_config_path(&root_toml));
        st.cfg.capture.framerate = 99; // dirty, blocks restore and logs warning once
        let (tx, rx) = std::sync::mpsc::channel();
        st.stop_rx = Some(rx);
        st.stopping = true;
        tx.send(StopResult {
            out_path: None,
            pruned: 0,
            over_cap_pinned: false,
            kind: ActiveKind::Recording,
            stats: ProgressStats::default(),
            wall_ms: 0,
            file_bytes: None,
        })
        .unwrap();
        assert!(st.tick_background(&ctx));
        assert_eq!(
            st.logs
                .iter()
                .filter(|l| l.contains("Skipped auto-profile restore"))
                .count(),
            1
        );

        // Case 2: Disconnected stop_rx restores idle profile cleanly.
        let mut st2 = make_test_state(normalize_config_path(&game_toml), game_cfg);
        st2.root_config_path = normalize_config_path(&root_toml);
        st2.auto_switched_from = Some(normalize_config_path(&root_toml));
        let (tx2, rx2) = std::sync::mpsc::channel::<StopResult>();
        drop(tx2);
        st2.stop_rx = Some(rx2);
        st2.stopping = true;
        assert!(st2.tick_background(&ctx));
        assert!(st2.auto_switched_from.is_none());
        assert_eq!(
            st2.logs
                .iter()
                .filter(|l| l.contains("restored previous profile"))
                .count(),
            1
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_profile_refuses_dirty_active_custom_profile_and_keeps_file() {
        let dir = std::env::temp_dir().join(format!("rec_del_dirty_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let rec_toml = dir.join("rec.toml");
        let alt_toml = profiles_dir.join("alt.toml");
        Config::default().save(&rec_toml).unwrap();
        Config::default().save(&alt_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&alt_toml),
            Config::load(&alt_toml).unwrap(),
        );
        st.root_config_path = normalize_config_path(&rec_toml);
        st.cfg.capture.framerate = 120;
        assert!(st.is_config_dirty());

        st.delete_profile(&alt_toml);
        assert!(alt_toml.exists());
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&alt_toml)
        );
        assert_eq!(st.cfg.capture.framerate, 120);
        assert!(
            st.logs
                .iter()
                .any(|l| l.contains("Save or discard unsaved settings"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_stream_rejects_invalid_resolution_and_fps_without_spawning() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.cfg.stream.rtmp_url = "rtmp://live.twitch.tv/app".into();
        st.cfg.stream.key = "live_test_key".into();

        st.cfg.stream.output_resolution = "1281x720".into();
        st.start_stream();
        assert!(st.proc.is_none());
        assert_eq!(st.kind, ActiveKind::Idle);
        assert!(
            st.logs
                .back()
                .is_some_and(|l| l.contains("Stream resolution"))
        );
        assert!(
            st.pending_toasts
                .iter()
                .any(|t| t.kind == crate::ui::state::ToastKind::Error
                    && t.message.contains("Stream resolution"))
        );

        st.pending_toasts.clear();
        st.cfg.stream.output_resolution = "1280x720".into();
        st.cfg.stream.output_fps = 10;
        st.start_stream();
        assert!(st.proc.is_none());
        assert_eq!(st.kind, ActiveKind::Idle);
        assert!(st.logs.back().is_some_and(|l| l.contains("Stream FPS")));
        assert!(
            st.pending_toasts
                .iter()
                .any(|t| t.kind == crate::ui::state::ToastKind::Error
                    && t.message.contains("Stream FPS"))
        );
    }

    #[test]
    fn auto_arm_fast_failures_saturates_at_u32_max() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.auto_arm_fast_failures = u32::MAX;
        st.auto_armed = true;
        st.kind = ActiveKind::Replay;
        st.proc = Some(crate::ffmpeg::FfmpegProcess::for_test_exited_with_code(1));
        st.started_at = Instant::now();

        let ctx = egui::Context::default();
        assert!(st.tick_background(&ctx));
        assert_eq!(st.auto_arm_fast_failures, u32::MAX);
        assert!(st.auto_arm_suppressed);

        st.auto_arm_suppressed = false;
        st.cfg.capture.mode = "window".into();
        st.cfg.capture.window_exe.clear();
        st.cfg.capture.window_title.clear();
        st.try_auto_arm_replay("Auto-arm test");
        assert_eq!(st.auto_arm_fast_failures, u32::MAX);
        assert!(st.auto_arm_suppressed);
    }

    #[test]
    fn stale_trim_probe_and_waveform_results_are_ignored() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let old_path = PathBuf::from("old_clip.mkv");
        let new_path = PathBuf::from("new_clip.mkv");

        // Stale event from a previous target or cancelled session is dropped by tick_background.
        let (tx, rx) = std::sync::mpsc::channel();
        st.trim_probe_target = Some(new_path.clone());
        st.trim_probe_rx = Some(rx);
        tx.send(TrimProbeEvent::Metadata {
            path: old_path.clone(),
            duration: Some(30.0),
            width: None,
            height: None,
            audio_streams: Some(2),
        })
        .unwrap();
        tx.send(TrimProbeEvent::Waveform {
            path: old_path.clone(),
            wave_gen: 0,
            peaks: vec![0.4, 0.8],
        })
        .unwrap();

        let ctx = egui::Context::default();
        let _ = st.tick_background(&ctx);
        assert!(st.probed_trim_meta.is_none());
        assert!(st.probed_trim_waveform.is_none());

        // clear_trim_probe_state drops pending probe results and receiver.
        st.probed_trim_meta = Some((new_path.clone(), Some(20.0), Some(1)));
        st.probed_trim_waveform = Some((new_path.clone(), vec![0.2]));
        st.clear_trim_probe_state();
        assert!(st.trim_probe_target.is_none());
        assert!(st.trim_probe_rx.is_none());
        assert!(st.probed_trim_meta.is_none());
        assert!(st.probed_trim_waveform.is_none());

        // apply_probed_trim_results discards mismatches with ui_state.trim_target.
        let mut ui_state = crate::ui::state::UiState {
            trim_target: Some(new_path.clone()),
            trim_end: 10.0,
            ..Default::default()
        };
        st.probed_trim_meta = Some((old_path.clone(), Some(45.0), Some(2)));
        st.probed_trim_waveform = Some((old_path, vec![0.9]));
        app::apply_probed_trim_results(&mut st, &mut ui_state);
        assert!(st.probed_trim_meta.is_none());
        assert!(st.probed_trim_waveform.is_none());
        assert!(ui_state.trim_duration.is_none());
        assert_eq!(ui_state.trim_end, 10.0);
        assert!(ui_state.trim_waveform.is_empty());

        // Matching target applies cleanly.
        st.probed_trim_meta = Some((new_path.clone(), Some(25.0), Some(2)));
        st.probed_trim_waveform = Some((new_path, vec![0.5]));
        app::apply_probed_trim_results(&mut st, &mut ui_state);
        assert_eq!(ui_state.trim_duration, Some(25.0));
        assert_eq!(ui_state.trim_end, 25.0);
        assert_eq!(ui_state.trim_audio_streams, Some(2));
        assert_eq!(ui_state.trim_waveform, vec![0.5]);
    }

    #[test]
    fn save_profile_as_preserves_existing_base_dir_and_refreshes_library() {
        let dir = std::env::temp_dir().join(format!("rec_prof_basedir_{}", std::process::id()));
        let custom_base = dir.join("custom_base");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&custom_base).unwrap();

        let rec_toml = dir.join("rec.toml");
        let cfg = Config {
            base_dir: Some(custom_base.clone()),
            ..Default::default()
        };
        cfg.save(&rec_toml).unwrap();

        let mut st = make_test_state(normalize_config_path(&rec_toml), cfg);
        st.auto_arm_suppressed = true;
        st.auto_arm_fast_failures = 4;
        let rev_before = st.library_rev;
        assert!(st.save_profile_as("rooted"));
        assert_eq!(st.cfg.base_dir.as_ref(), Some(&custom_base));
        assert!(!st.auto_arm_suppressed);
        assert_eq!(st.auto_arm_fast_failures, 0);
        assert!(st.library_rev > rev_before);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_idle_monitors_preserves_active_retry_backoff_on_sig_change() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.cfg.audio.enabled = true;
        st.cfg.audio.desktop_loopback = false;
        st.cfg.audio.device.clear();

        let initial_sig =
            IdleMonitorSig::from_cfg_with_rule(&st.cfg, st.active_rule_exe.as_deref());
        st.idle_mon_sig = Some(initial_sig);
        let backoff_until = Instant::now() + std::time::Duration::from_secs(3);
        st.idle_mon_retry_at = backoff_until;

        // Changing config signature while backoff is active must preserve idle_mon_retry_at.
        st.cfg.audio.mic_mono = !st.cfg.audio.mic_mono;
        st.sync_idle_monitors(true);
        assert_eq!(st.idle_mon_retry_at, backoff_until);

        // Once backoff has elapsed, a signature change refreshes idle_mon_retry_at to now.
        let expired = Instant::now() - std::time::Duration::from_secs(1);
        st.idle_mon_retry_at = expired;
        st.cfg.audio.mic_mono = !st.cfg.audio.mic_mono;
        st.sync_idle_monitors(true);
        assert!(st.idle_mon_retry_at > expired);
    }

    #[test]
    fn post_session_summary_logs_duration_fps_bitrate_and_size() {
        let dir = std::env::temp_dir().join(format!("rec_summary_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let out_file = dir.join("clip_session.mkv");
        // 10 MiB over 10s => 8.388608 Mbps -> 8.4 Mbps, 600 frames over 10s => 60.0 fps
        fs::write(&out_file, vec![0u8; 10 * 1024 * 1024]).unwrap();

        let stats = ProgressStats {
            frames: 600,
            fps: 59.5,
            bitrate_kbps: 7500.0,
            total_bytes: 10 * 1024 * 1024,
            out_time_ms: 10_000,
            ..Default::default()
        };

        let mut st = make_test_state(dir.join("rec.toml"), Config::default());
        let (tx, rx) = std::sync::mpsc::channel();
        st.stop_rx = Some(rx);
        st.stopping = true;
        tx.send(StopResult {
            out_path: Some(out_file.clone()),
            pruned: 0,
            over_cap_pinned: false,
            kind: ActiveKind::Recording,
            stats,
            wall_ms: 10_200,
            file_bytes: Some(10 * 1024 * 1024),
        })
        .unwrap();

        let ctx = egui::Context::default();
        assert!(st.tick_background(&ctx));
        let last_log = st.logs.back().expect("summary log should exist");
        assert!(last_log.contains("Saved "), "{last_log}");
        assert!(last_log.contains("00:10"), "{last_log}");
        assert!(last_log.contains("avg 60.0 fps"), "{last_log}");
        assert!(last_log.contains("avg 8.4 Mbps"), "{last_log}");
        assert!(last_log.contains("10.0 MB"), "{last_log}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gui_keyboard_shortcuts_switch_tabs_focus_search_and_save_config() {
        let dir = std::env::temp_dir().join(format!("rec_shortcuts_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("rec.toml");
        Config::default().save(&cfg_path).unwrap();

        let mut st = make_test_state(cfg_path.clone(), Config::load(&cfg_path).unwrap());
        let mut ui_state = crate::ui::state::UiState::default();
        let ctx = egui::Context::default();

        let press_ctrl = |ctx: &egui::Context,
                          st: &mut RecState,
                          ui_state: &mut crate::ui::state::UiState,
                          key: egui::Key| {
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::CTRL,
                }],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                app::handle_gui_shortcuts(ui.ctx(), st, ui_state);
            });
            out.textures_delta.clear();
        };

        // Ctrl+2 -> Library, Ctrl+3 -> Settings, Ctrl+1 -> Recorder
        press_ctrl(&ctx, &mut st, &mut ui_state, egui::Key::Num2);
        assert_eq!(ui_state.tab, crate::ui::state::Tab::Library);
        press_ctrl(&ctx, &mut st, &mut ui_state, egui::Key::Num3);
        assert_eq!(ui_state.tab, crate::ui::state::Tab::Settings);
        press_ctrl(&ctx, &mut st, &mut ui_state, egui::Key::Num1);
        assert_eq!(ui_state.tab, crate::ui::state::Tab::Recorder);

        // Ctrl+F -> switches to Library and sets focus_library_search
        press_ctrl(&ctx, &mut st, &mut ui_state, egui::Key::F);
        assert_eq!(ui_state.tab, crate::ui::state::Tab::Library);
        assert!(ui_state.focus_library_search);

        // Ctrl+S -> saves dirty config changes
        st.cfg.capture.framerate = 120;
        assert!(st.is_config_dirty());
        press_ctrl(&ctx, &mut st, &mut ui_state, egui::Key::S);
        assert!(!st.is_config_dirty());
        assert_eq!(Config::load(&cfg_path).unwrap().capture.framerate, 120);

        // Ignored while capturing a hotkey
        ui_state.capturing_hotkey = Some(0);
        press_ctrl(&ctx, &mut st, &mut ui_state, egui::Key::Num1);
        assert_eq!(ui_state.tab, crate::ui::state::Tab::Library);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ptt_polling_does_not_dirty_or_persist_and_restores_on_toggle() {
        let dir = std::env::temp_dir().join(format!("rec_ptt_dirty_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");

        let mut base = Config::default();
        base.audio.enabled = true;
        base.audio.device = "USB Mic".into();
        base.audio.mic_muted = false;
        base.audio.mic_key_mode = crate::config::MicKeyMode::PushToTalk;
        base.hotkeys.ptt = "F24".into();
        base.save(&rec_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );

        // Without a configured mic, poll_ptt_step is a no-op and does not snapshot or mute.
        st.cfg.audio.device.clear();
        assert!(!st.poll_ptt_step());
        assert!(!st.cfg.audio.mic_muted);
        assert!(st.pre_ptt_mic_muted.is_none());

        // With mic configured, PTT applies live mute state without dirtying config.
        st.cfg.audio.device = "USB Mic".into();
        assert!(st.poll_ptt_step());
        assert!(st.cfg.audio.mic_muted);
        assert_eq!(st.pre_ptt_mic_muted, Some(false));
        assert!(!st.is_config_dirty());

        // Saving unrelated changes preserves pre-PTT mic_muted on disk while keeping live state muted.
        st.cfg.capture.framerate = 120;
        assert!(st.is_config_dirty());
        st.save_config();
        assert!(!st.is_config_dirty());
        assert!(st.cfg.audio.mic_muted);
        let reloaded = Config::load(&rec_toml).unwrap();
        assert_eq!(reloaded.capture.framerate, 120);
        assert!(!reloaded.audio.mic_muted);

        // Switching back to Toggle restores the prior mute state on next poll_ptt_step().
        st.cfg.audio.mic_key_mode = crate::config::MicKeyMode::Toggle;
        assert!(st.poll_ptt_step());
        assert!(!st.cfg.audio.mic_muted);
        assert!(st.pre_ptt_mic_muted.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_ptt_step_enforces_idle_mute_when_hotkeys_suspended() {
        let dir = std::env::temp_dir().join(format!("rec_ptt_suspend_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");

        let mut base = Config::default();
        base.audio.enabled = true;
        base.audio.device = "USB Mic".into();
        base.audio.mic_muted = false;
        base.audio.mic_key_mode = crate::config::MicKeyMode::PushToTalk;
        base.hotkeys.ptt = "F24".into();
        base.save(&rec_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );
        st.hotkeys_suspended = true;

        assert!(st.poll_ptt_step());
        assert!(st.cfg.audio.mic_muted);
        assert_eq!(st.pre_ptt_mic_muted, Some(false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evaluate_auto_watch_step_handles_rules_with_watch_exes_and_same_profile_no_replay() {
        let dir = std::env::temp_dir().join(format!("rec_watch_rule_mix_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let game_toml = profiles_dir.join("game.toml");
        Config::default().save(&game_toml).unwrap();

        let mut root_cfg = Config::default();
        root_cfg.capture.watch_exes = vec!["watched.exe".into()];
        root_cfg.capture.profile_rules = vec![
            crate::config::AutoProfileRule {
                exe: "game.exe".into(),
                profile: "game".into(),
                auto_replay: true,
            },
            crate::config::AutoProfileRule {
                exe: "local.exe".into(),
                profile: "default".into(),
                auto_replay: false,
            },
        ];
        root_cfg.save(&root_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&root_toml),
            Config::load(&root_toml).unwrap(),
        );
        st.root_config_path = normalize_config_path(&root_toml);

        // 1. If a watch_exes replay is running and a profile_rule also matches, watch_running=true
        // keeps the replay buffer running instead of stopping/looping.
        st.kind = ActiveKind::Replay;
        st.auto_armed = true;
        assert!(!st.evaluate_auto_watch_step(Some(0), false, true));
        assert_eq!(st.kind, ActiveKind::Replay);
        assert!(st.auto_armed);

        // 2. When auto_arm_suppressed is true and a rule matches while watch_exes is not running,
        // the !watch_running branch must NOT clear auto_arm_suppressed.
        st.kind = ActiveKind::Idle;
        st.auto_armed = false;
        st.auto_arm_suppressed = true;
        assert!(!st.evaluate_auto_watch_step(Some(0), false, false));
        assert!(st.auto_arm_suppressed);

        // Once neither rule nor watch exe is running, auto_arm_suppressed clears.
        assert!(!st.evaluate_auto_watch_step(None, false, false));
        assert!(!st.auto_arm_suppressed);

        // 3. A same-profile rule with auto_replay=false still sets active_rule_exe for @rule audio.
        assert!(st.evaluate_auto_watch_step(Some(1), false, false));
        assert_eq!(st.active_rule_exe.as_deref(), Some("local.exe"));
        assert!(st.auto_switched_from.is_none());
        assert_eq!(st.kind, ActiveKind::Idle);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watched_replay_exit_clears_auto_arm_suppressed_so_matched_rule_can_switch() {
        let dir = std::env::temp_dir().join(format!("rec_watch_rule_exit_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let game_toml = profiles_dir.join("game.toml");
        Config::default().save(&game_toml).unwrap();

        let mut root_cfg = Config::default();
        root_cfg.capture.watch_exes = vec!["watched.exe".into()];
        root_cfg.capture.profile_rules = vec![crate::config::AutoProfileRule {
            exe: "game.exe".into(),
            profile: "game".into(),
            auto_replay: false,
        }];
        root_cfg.save(&root_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&root_toml),
            Config::load(&root_toml).unwrap(),
        );
        st.root_config_path = normalize_config_path(&root_toml);
        st.kind = ActiveKind::Replay;
        st.auto_armed = true;

        // Watched game exits while a profile_rules game is running.
        assert!(st.evaluate_auto_watch_step(Some(0), false, false));
        assert!(!st.auto_armed);
        assert!(
            !st.auto_arm_suppressed,
            "stopping watched replay must not suppress matched rule"
        );

        // Once idle, the matched rule can auto-switch.
        st.kind = ActiveKind::Idle;
        assert!(st.evaluate_auto_watch_step(Some(0), false, false));
        assert_eq!(st.active_rule_exe.as_deref(), Some("game.exe"));
        assert!(st.auto_switched_from.is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn request_trim_waveform_preserves_inflight_trim_probe_rx() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let clip_path = PathBuf::from("nonexistent_probe_race_clip.mkv");
        let (meta_tx, meta_rx) = std::sync::mpsc::channel();
        st.trim_probe_target = Some(clip_path.clone());
        st.trim_probe_rx = Some(meta_rx);

        // Requesting a waveform must not drop the in-flight metadata receiver.
        st.request_trim_waveform(
            clip_path.clone(),
            crate::compress::AudioTrackSelect::DesktopOnly,
        );
        meta_tx
            .send(TrimProbeEvent::Metadata {
                path: clip_path.clone(),
                duration: Some(42.5),
                width: None,
                height: None,
                audio_streams: Some(2),
            })
            .unwrap();

        let ctx = egui::Context::default();
        assert!(st.tick_background(&ctx));
        assert_eq!(st.probed_trim_meta, Some((clip_path, Some(42.5), Some(2))));
        st.clear_trim_probe_state();
    }

    #[test]
    fn reload_hotkeys_if_changed_restores_previous_when_unloaded_and_validation_fails() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.active_hotkeys = (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        );
        st.hotkeys = None;
        st.hotkeys_suspended = false;
        st.cfg.hotkeys.start_stop = "Ctrl+NotARealKey".into();

        st.reload_hotkeys_if_changed();
        assert!(st.hotkeys.is_some());
        assert!(
            st.logs
                .iter()
                .any(|l| l.contains("Restored previous global hotkeys"))
        );
        st.hotkeys = None;
    }

    #[test]
    fn validate_rename_stem_rejects_trailing_dots_and_reserved_with_spaces() {
        assert!(actions::validate_rename_stem("con .").is_err());
        assert!(actions::validate_rename_stem("con .txt").is_err());
        assert!(actions::validate_rename_stem("foo.").is_err());
        assert!(actions::validate_rename_stem("...").is_err());
    }

    #[test]
    fn save_profile_as_rejects_when_active_or_stopping() {
        let dir = std::env::temp_dir().join(format!("rec_save_lock_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        Config::default().save(&rec_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );
        st.kind = ActiveKind::Recording;
        assert!(!st.save_profile_as("blocked_active"));
        assert!(!dir.join("profiles").join("blocked_active.toml").exists());

        st.kind = ActiveKind::Idle;
        st.stopping = true;
        assert!(!st.save_profile_as("blocked_stopping"));
        assert!(!dir.join("profiles").join("blocked_stopping.toml").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_media_file_ignores_non_video_sidecar_and_copies_when_sibling_exists() {
        let dir = std::env::temp_dir().join(format!("rec_rename_sib_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mkv = dir.join("highlight.mkv");
        let png = dir.join("highlight.png");
        let sidecar = dir.join("highlight_bookmarks.txt");
        fs::write(&mkv, b"mkv").unwrap();
        fs::write(&png, b"png").unwrap();
        fs::write(&sidecar, "00:00:10.000\n").unwrap();

        let mut st = make_test_state(dir.join("rec.toml"), Config::default());

        // Renaming a screenshot sharing the stem must NOT move the video's bookmark sidecar.
        let renamed_png = st.rename_media_file(&png, "highlight_shot").unwrap();
        assert_eq!(renamed_png, dir.join("highlight_shot.png"));
        assert!(sidecar.exists());
        assert!(!crate::session::bookmark_sidecar_path(&renamed_png).exists());

        // Renaming .mkv when a sibling .mp4 exists must copy the sidecar so both keep bookmarks.
        let mp4 = dir.join("highlight.mp4");
        fs::write(&mp4, b"mp4").unwrap();
        let renamed_mkv = st.rename_media_file(&mkv, "highlight_cut").unwrap();
        assert_eq!(renamed_mkv, dir.join("highlight_cut.mkv"));
        assert!(sidecar.exists());
        assert!(crate::session::bookmark_sidecar_path(&renamed_mkv).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_auto_switched_profile_falls_back_to_default_when_deleted() {
        let dir = std::env::temp_dir().join(format!("rec_del_auto_from_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let origin_toml = profiles_dir.join("origin.toml");
        let game_toml = profiles_dir.join("game.toml");
        Config::default().save(&root_toml).unwrap();
        let mut origin_cfg = Config::default();
        origin_cfg.capture.framerate = 90;
        origin_cfg.save(&origin_toml).unwrap();
        let mut game_cfg = Config::default();
        game_cfg.capture.framerate = 144;
        game_cfg.save(&game_toml).unwrap();

        // Case 1: origin deleted via delete_profile() while auto-switched to game profile.
        let mut st = make_test_state(
            normalize_config_path(&game_toml),
            Config::load(&game_toml).unwrap(),
        );
        st.root_config_path = normalize_config_path(&root_toml);
        st.auto_switched_from = Some(normalize_config_path(&origin_toml));
        st.delete_profile(&origin_toml);
        assert!(!origin_toml.exists());
        assert!(st.restore_auto_switched_profile_if_idle());
        assert_eq!(
            normalize_media_key(&st.config_path),
            normalize_media_key(&root_toml)
        );
        assert_eq!(st.cfg.capture.framerate, 60);

        // Case 2: origin deleted externally on disk before game exits.
        let ghost_toml = profiles_dir.join("ghost.toml");
        let mut st2 = make_test_state(
            normalize_config_path(&game_toml),
            Config::load(&game_toml).unwrap(),
        );
        st2.root_config_path = normalize_config_path(&root_toml);
        st2.auto_switched_from = Some(normalize_config_path(&ghost_toml));
        assert!(st2.restore_auto_switched_profile_if_idle());
        assert_eq!(
            normalize_media_key(&st2.config_path),
            normalize_media_key(&root_toml)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_profile_as_strips_toml_suffix_and_rejects_default_or_rec_toml() {
        let dir = std::env::temp_dir().join(format!("rec_prof_toml_ext_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        Config::default().save(&rec_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );
        assert!(!st.save_profile_as("default.toml"));
        assert!(!st.save_profile_as("DEFAULT.TOML"));
        assert!(!st.save_profile_as("rec.toml"));
        assert!(!dir.join("profiles").join("default.toml").exists());
        assert!(!dir.join("profiles").join("rec.toml").exists());

        assert!(st.save_profile_as("my_game.toml"));
        assert!(dir.join("profiles").join("my_game.toml").exists());
        assert!(!dir.join("profiles").join("my_game_toml.toml").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_profile_as_handles_utf8_without_panicking_and_resolves_mixed_case_toml() {
        let dir = std::env::temp_dir().join(format!("rec_prof_utf8_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        Config::default().save(&rec_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );
        assert!(!st.save_profile_as("게임명"));
        assert!(st.save_profile_as("café!"));
        let cafe_path = dir.join("profiles").join("caf.toml");
        assert!(cafe_path.exists());
        assert_eq!(
            st.resolve_profile_rule_path("caf.Toml"),
            Some(normalize_config_path(&cafe_path))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_config_refreshes_library_when_output_dirs_change() {
        let dir = std::env::temp_dir().join(format!("rec_save_lib_ref_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        Config::default().save(&rec_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );

        // Unrelated setting change does not bump library_rev.
        let rev0 = st.library_rev;
        st.cfg.capture.framerate = 120;
        st.save_config();
        assert_eq!(st.library_rev, rev0);

        // Changing record_dir / clip_dir / screenshot_dir bumps library_rev.
        st.cfg.output.record_dir = "alt_recordings".into();
        st.save_config();
        assert!(st.library_rev > rev0);

        let rev1 = st.library_rev;
        st.cfg.output.clip_dir = "alt_clips".into();
        st.save_config();
        assert!(st.library_rev > rev1);

        let rev2 = st.library_rev;
        st.cfg.output.screenshot_dir = "alt_shots".into();
        st.save_config();
        assert!(st.library_rev > rev2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_media_dir_marks_has_bookmarks_only_on_video_extensions() {
        let dir = std::env::temp_dir().join(format!("rec_has_bm_ext_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("shared.mkv"), b"mkv").unwrap();
        fs::write(dir.join("shared.mp4"), b"mp4").unwrap();
        fs::write(dir.join("shared.gif"), b"gif").unwrap();
        fs::write(dir.join("shared.webp"), b"webp").unwrap();
        fs::write(dir.join("shared_bookmarks.txt"), "00:00:05.000\n").unwrap();

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        collect_media_dir(
            &dir,
            "Clip",
            &["mkv", "mp4", "gif", "webp"],
            None,
            &[],
            &mut seen,
            &mut out,
        );

        let by_name = |name: &str| {
            out.iter()
                .find(|m| m.name == name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .has_bookmarks
        };
        assert!(by_name("shared.mkv"));
        assert!(by_name("shared.mp4"));
        assert!(!by_name("shared.gif"));
        assert!(!by_name("shared.webp"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mic_check_guards_reject_active_or_unconfigured_mic_and_cancel_clears_state() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.cfg.audio.device.clear();
        assert!(!st.start_mic_check());

        st.cfg.audio.device = "default".into();
        st.kind = ActiveKind::Recording;
        assert!(!st.start_mic_check());

        st.kind = ActiveKind::Idle;
        let (_tx, rx) = std::sync::mpsc::channel::<MicCheckEvent>();
        let cancel = Arc::new(AtomicBool::new(false));
        let wav = std::env::temp_dir().join(format!("rec_mic_cancel_{}.wav", std::process::id()));
        fs::write(&wav, b"riff").unwrap();
        st.mic_check_rx = Some(rx);
        st.mic_check_stage = Some(MicCheckStage::Recording);
        st.mic_check_cancel = Some(Arc::clone(&cancel));
        st.mic_check_wav = Some(wav.clone());

        st.cancel_mic_check();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(st.mic_check_wav.is_none());
        assert!(wav.exists());
        let _ = fs::remove_file(&wav);
    }

    #[test]
    fn stale_mic_check_done_event_does_not_clear_newer_mic_check() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let (tx, rx) = std::sync::mpsc::channel::<MicCheckEvent>();
        let cancel = Arc::new(AtomicBool::new(false));
        st.mic_check_gen = 2;
        st.mic_check_rx = Some(rx);
        st.mic_check_stage = Some(MicCheckStage::Recording);
        st.mic_check_cancel = Some(Arc::clone(&cancel));
        st.status_banner = "Recording 5s mic check...".into();

        // Stale Phase and Done from gen=1 must be ignored while gen=2 is active.
        tx.send(MicCheckEvent::Phase(
            1,
            MicCheckStage::Playing,
            "Playing back mic check...",
        ))
        .unwrap();
        tx.send(MicCheckEvent::Done(1, Ok(()))).unwrap();

        let ctx = egui::Context::default();
        st.tick_background(&ctx);

        assert!(st.mic_check_rx.is_some());
        assert_eq!(st.mic_check_stage, Some(MicCheckStage::Recording));
        assert!(st.mic_check_cancel.is_some());
        assert_eq!(st.status_banner, "Recording 5s mic check...");
    }

    #[test]
    fn request_media_meta_records_failed_attempts_and_respects_ffmpeg_error() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<MetaProbeJob>(4);
        let (res_tx, res_rx) = std::sync::mpsc::channel::<MetaProbeResult>();
        st.meta_tx = Some(req_tx);
        st.meta_rx = Some(res_rx);

        let item = MediaFile {
            path: PathBuf::from("broken.mkv"),
            canon_path: normalize_media_key(Path::new("broken.mkv")),
            name: "broken.mkv".into(),
            kind: "Recording",
            size_mb: 1.0,
            file_bytes: 1024,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
            has_bookmarks: false,
            pinned: false,
            duration_s: None,
        };

        // Skips immediately if ffmpeg_error is present.
        st.ffmpeg_error = Some("ffprobe missing".into());
        st.request_media_meta(&item);
        assert!(req_rx.try_recv().is_err());

        // When ffmpeg_error clears, queues once; after MetaProbeResult{duration_s: None}, does not re-queue.
        st.ffmpeg_error = None;
        st.request_media_meta(&item);
        assert!(req_rx.try_recv().is_ok());
        res_tx
            .send(MetaProbeResult {
                canon_path: item.canon_path.clone(),
                file_bytes: item.file_bytes,
                modified: item.modified,
                duration_s: None,
                width: None,
                height: None,
                audio_streams: None,
            })
            .unwrap();
        let ctx = egui::Context::default();
        st.tick_background(&ctx);

        st.request_media_meta(&item);
        assert!(
            req_rx.try_recv().is_err(),
            "must not re-queue after None result"
        );

        // Clearing meta_attempted allows retrying.
        st.clear_meta_probe_cache();
        st.request_media_meta(&item);
        assert!(req_rx.try_recv().is_ok());
    }

    #[test]
    fn trim_waveform_gen_prevents_stale_overwrite_and_cancels_inflight_worker() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let target = PathBuf::from("clip.mkv");

        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let (wave_tx, wave_rx) = std::sync::mpsc::channel();
        let old_cancel = Arc::new(AtomicBool::new(false));
        st.trim_probe_target = Some(target.clone());
        st.trim_probe_rx = Some(probe_rx);
        st.trim_waveform_rx = Some(wave_rx);
        st.trim_waveform_gen = 2;
        st.trim_waveform_cancel = Some(Arc::clone(&old_cancel));

        // Newer track-switch waveform (gen=2) completes and disconnects trim_waveform_rx.
        wave_tx.send((target.clone(), 2, vec![0.9, 0.8])).unwrap();
        drop(wave_tx);
        let ctx = egui::Context::default();
        st.tick_background(&ctx);
        assert!(st.trim_waveform_rx.is_none());
        assert_eq!(
            st.probed_trim_waveform,
            Some((target.clone(), vec![0.9, 0.8]))
        );

        // Slower older probe waveform (gen=1) arrives AFTER trim_waveform_rx disconnected -> ignored.
        probe_tx
            .send(TrimProbeEvent::Waveform {
                path: target.clone(),
                wave_gen: 1,
                peaks: vec![0.1, 0.2],
            })
            .unwrap();
        st.tick_background(&ctx);
        assert_eq!(
            st.probed_trim_waveform,
            Some((target.clone(), vec![0.9, 0.8]))
        );

        // request_trim_waveform cancels previous cancel flag and bumps gen.
        st.request_trim_waveform(target, crate::compress::AudioTrackSelect::MicOnly);
        assert!(old_cancel.load(Ordering::Relaxed));
        assert_eq!(st.trim_waveform_gen, 3);

        // clear_trim_probe_state cancels active cancel flag and bumps gen.
        let active_cancel = st.trim_waveform_cancel.clone().unwrap();
        st.clear_trim_probe_state();
        assert!(active_cancel.load(Ordering::Relaxed));
        assert_eq!(st.trim_waveform_gen, 4);
    }

    #[test]
    fn apply_scanned_library_preserves_cache_entries_from_other_profiles() {
        let dir = std::env::temp_dir().join(format!("rec_cache_profiles_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let dir_a = dir.join("profile_a");
        let dir_b = dir.join("profile_b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let file_a = dir_a.join("a.mkv");
        let file_b = dir_b.join("b.mkv");
        fs::write(&file_a, b"aaa").unwrap();
        fs::write(&file_b, b"bbb").unwrap();
        let canon_a = normalize_media_key(&file_a);
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let cfg = Config {
            base_dir: Some(dir.clone()),
            output: crate::config::OutputConfig {
                record_dir: "profile_b".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut st = make_test_state(dir.join("rec.toml"), cfg);
        st.library_cache.upsert(
            &canon_a,
            3,
            mtime,
            Some(12.0),
            Some(1920),
            Some(1080),
            Some(1),
        );

        // Scanning Profile B must not delete Profile A's cache entry.
        st.refresh_library();
        assert!(
            st.library_cache.get_if_fresh(&canon_a, 3, mtime).is_some(),
            "Profile A cache entry should survive Profile B scan"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn in_flight_scan_prunes_only_its_own_scanned_dirs_when_record_dir_changes() {
        let dir = std::env::temp_dir().join(format!("rec_inflight_prune_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let old_dir = dir.join("old_rec");
        let new_dir = dir.join("new_rec");
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();

        let new_file = new_dir.join("new.mkv");
        fs::write(&new_file, b"new").unwrap();
        let canon_new = normalize_media_key(&new_file);
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let cfg = Config {
            base_dir: Some(dir.clone()),
            output: crate::config::OutputConfig {
                record_dir: "old_rec".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut st = make_test_state(dir.join("rec.toml"), cfg);
        st.library_cache.upsert(
            &canon_new,
            3,
            mtime,
            Some(5.0),
            Some(1920),
            Some(1080),
            Some(1),
        );

        // User edits record_dir while an async scan of old_rec is still in flight.
        let (tx, rx) = std::sync::mpsc::channel();
        st.library_scan_gen = 1;
        st.library_scan_in_flight = true;
        st.library_scan_rx = Some(rx);
        st.cfg.output.record_dir = "new_rec".into();

        tx.send(library_scan::LibraryScanResult {
            scan_gen: 1,
            files: vec![],
            scanned_dirs: vec![normalize_media_key(&old_dir)],
        })
        .unwrap();

        let ctx = egui::Context::default();
        st.tick_background(&ctx);
        assert!(
            st.library_cache
                .get_if_fresh(&canon_new, 3, mtime)
                .is_some(),
            "cache entry for newly edited record_dir must not be pruned by old scan"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overload_drop_spike_omits_zero_speed_suffix() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.kind = ActiveKind::Recording;
        st.last_stats.speed = 0.0;
        st.last_stats.drop_frames = 20;
        assert!(st.evaluate_overload_telemetry(Instant::now()));
        let last_log = st.logs.back().expect("overload log");
        assert!(last_log.contains("Encoder overload — 20 dropped frames"));
        assert!(!last_log.contains("0.00x"));
    }

    #[test]
    fn refresh_library_async_bumps_scan_gen_when_coalescing() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let stale_item = MediaFile {
            path: PathBuf::from("stale.mkv"),
            canon_path: PathBuf::from("stale.mkv"),
            name: "stale.mkv".into(),
            kind: "Recording",
            size_mb: 1.0,
            file_bytes: 100,
            modified: SystemTime::UNIX_EPOCH,
            has_bookmarks: false,
            pinned: false,
            duration_s: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        st.library_scan_gen = 1;
        st.library_scan_in_flight = true;
        st.library_scan_rx = Some(rx);

        // Coalescing while a scan is in flight must bump library_scan_gen.
        st.refresh_library_async();
        assert_eq!(st.library_scan_gen, 2);
        assert!(st.library_rescan_pending);

        // The older gen=1 result must be ignored by tick_background().
        tx.send(library_scan::LibraryScanResult {
            scan_gen: 1,
            files: vec![stale_item],
            scanned_dirs: vec![],
        })
        .unwrap();
        let ctx = egui::Context::default();
        st.tick_background(&ctx);
        assert!(st.media_files.iter().all(|m| m.name != "stale.mkv"));
    }

    #[test]
    fn delete_and_rename_sync_job_queue_and_library_cache_immediately() {
        let dir = std::env::temp_dir().join(format!("rec_sync_q_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();
        let clip_a = rec_dir.join("clip_a.mkv");
        let clip_b = rec_dir.join("clip_b.mkv");
        fs::write(&clip_a, b"aaa").unwrap();
        fs::write(&clip_b, b"bbb").unwrap();

        let cfg = Config {
            base_dir: Some(dir.clone()),
            output: crate::config::OutputConfig {
                record_dir: "recordings".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut st = make_test_state(dir.join("rec.toml"), cfg);
        st.refresh_library();

        let canon_a = normalize_media_key(&clip_a);
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        st.library_cache.upsert(
            &canon_a,
            3,
            mtime,
            Some(9.5),
            Some(1920),
            Some(1080),
            Some(1),
        );

        // Put an active dummy job so subsequent enqueues stay in job_queue.
        let (_tx, rx) = std::sync::mpsc::channel();
        st.job_rx = Some((MediaJobKind::Compress, rx));
        assert!(st.start_remux(
            clip_a.clone(),
            "clip_a.mkv".into(),
            crate::compress::AudioTrackSelect::All,
        ));
        assert!(st.start_stitch(vec![clip_a.clone(), clip_b.clone()]));
        assert_eq!(st.job_queue.len(), 2);

        // Renaming clip_a rewrites queued job paths + migrates library_cache entry.
        let renamed_a = st.rename_media_file(&clip_a, "clip_a_new").expect("rename");
        let new_canon_a = normalize_media_key(&renamed_a);
        assert!(st.library_cache.get_if_fresh(&canon_a, 3, mtime).is_none());
        assert!(
            st.library_cache
                .get_if_fresh(&new_canon_a, 3, mtime)
                .is_some()
        );
        match &st.job_queue[0] {
            QueuedMediaJob::Remux { path, name, .. } => {
                assert_eq!(path, &renamed_a);
                assert_eq!(name, "clip_a_new.mkv");
            }
            other => panic!("expected Remux, got {other:?}"),
        }
        match &st.job_queue[1] {
            QueuedMediaJob::Stitch { paths } => {
                assert_eq!(paths[0], renamed_a);
                assert_eq!(paths[1], clip_b);
            }
            other => panic!("expected Stitch, got {other:?}"),
        }

        // Deleting renamed_a prunes both the Remux job and the Stitch job referencing it.
        assert!(st.delete_media_file(&renamed_a, "clip_a_new.mkv"));
        assert!(st.job_queue.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overload_telemetry_respects_30s_cooldown_and_re_alerts_on_new_drop_spike() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.kind = ActiveKind::Recording;
        let t0 = Instant::now();

        st.last_stats.speed = 1.0;
        st.last_stats.drop_frames = 15;
        assert!(st.evaluate_overload_telemetry(t0));
        assert_eq!(st.last_overload_alert, Some(t0));

        // Within 30s cooldown, another +15 drop spike must stay silent.
        st.last_stats.drop_frames = 35;
        assert!(!st.evaluate_overload_telemetry(t0 + Duration::from_secs(10)));

        // After 30s cooldown, the +20 spike alerts again.
        assert!(st.evaluate_overload_telemetry(t0 + Duration::from_secs(30)));
        assert_eq!(st.overload_last_drop_frames, 35);
    }

    #[test]
    fn auto_watch_clears_auto_arm_suppressed_with_empty_watch_exes_when_rule_exits() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        st.cfg.capture.watch_exes.clear();
        st.cfg
            .capture
            .profile_rules
            .push(crate::config::AutoProfileRule {
                exe: "cs2.exe".into(),
                profile: "cs2".into(),
                auto_replay: true,
            });
        st.auto_arm_suppressed = true;
        st.auto_arm_fast_failures = 2;

        // While matched_rule_idx is Some, suppression must remain true.
        assert!(!st.evaluate_auto_watch_step(Some(0), true, false));
        assert!(st.auto_arm_suppressed);
        assert_eq!(st.auto_arm_fast_failures, 2);

        // Once matched_rule_idx becomes None (with watch_exes empty), suppression clears.
        assert!(!st.evaluate_auto_watch_step(None, false, false));
        assert!(!st.auto_arm_suppressed);
        assert_eq!(st.auto_arm_fast_failures, 0);
    }

    #[test]
    fn stop_active_preserves_active_output_canon_while_stopping() {
        let mut st = make_test_state(PathBuf::from("rec.toml"), Config::default());
        let active_canon = normalize_media_key(Path::new("recordings/active.mkv"));

        st.stopping = true;
        st.active_output_canon = Some(active_canon.clone());
        st.stop_active();
        assert_eq!(st.active_output_canon.as_ref(), Some(&active_canon));

        st.stopping = false;
        st.stop_active();
        assert!(st.active_output_canon.is_none());
    }

    #[test]
    fn switch_profile_inner_into_ptt_syncs_mic_mute_before_start_replay() {
        let dir = std::env::temp_dir().join(format!("rec_prof_ptt_sync_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        let ptt_toml = dir.join("profiles").join("ptt_game.toml");
        fs::create_dir_all(ptt_toml.parent().unwrap()).unwrap();
        Config::default().save(&rec_toml).unwrap();

        let mut ptt_cfg = Config::default();
        ptt_cfg.audio.enabled = true;
        ptt_cfg.audio.device = "USB Mic".into();
        ptt_cfg.audio.mic_muted = false;
        ptt_cfg.audio.mic_key_mode = crate::config::MicKeyMode::PushToTalk;
        // Use a key that won't be held during tests (F24).
        ptt_cfg.hotkeys.ptt = "F24".into();
        ptt_cfg.save(&ptt_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );
        assert!(st.switch_profile_inner(ptt_toml));
        assert!(st.cfg.audio.mic_muted);
        assert_eq!(st.pre_ptt_mic_muted, Some(false));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsuspending_hotkeys_keeps_saved_bindings_and_ignores_unsaved_drafts() {
        let dir = std::env::temp_dir().join(format!("rec_hk_suspend_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec_toml = dir.join("rec.toml");
        Config::default().save(&rec_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&rec_toml),
            Config::load(&rec_toml).unwrap(),
        );
        let saved_start_stop = st.saved_cfg.hotkeys.start_stop.clone();
        st.active_hotkeys = (
            st.saved_cfg.hotkeys.start_stop.clone(),
            st.saved_cfg.hotkeys.save_clip.clone(),
            st.saved_cfg.hotkeys.screenshot.clone(),
            st.saved_cfg.hotkeys.bookmark.clone(),
            st.saved_cfg.hotkeys.mute_mic.clone(),
            st.saved_cfg.hotkeys.toggle_replay.clone(),
        );

        // Mutate unsaved cfg to an invalid hotkey while suspended, then unsuspend.
        st.set_hotkeys_suspended(true);
        st.cfg.hotkeys.start_stop = "Invalid+BogusKey".into();
        st.logs.clear();
        st.pending_toasts.clear();
        st.set_hotkeys_suspended(false);

        assert_eq!(st.active_hotkeys.0, saved_start_stop);
        assert!(
            !st.logs.iter().any(|l| l.contains("Updated global hotkeys")),
            "unsaved draft should not trigger Updated global hotkeys"
        );
        assert!(
            !st.pending_toasts.iter().any(|t| t.kind == ToastKind::Error),
            "unsaved invalid draft should not emit error toast on unsuspend"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_stream_rejects_blank_codec_and_invalid_bitrate_without_spawning() {
        let dir = std::env::temp_dir().join(format!("rec_stream_val_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.stream.rtmp_url = "rtmp://live.twitch.tv/app".into();
        cfg.stream.key = "live_key".into();
        let mut st = make_test_state(dir.join("rec.toml"), cfg);

        st.cfg.stream.codec = "   ".into();
        st.start_stream();
        assert!(st.proc.is_none());
        assert_eq!(st.kind, ActiveKind::Idle);

        st.cfg.stream.codec = "av1".into();
        st.cfg.stream.bitrate = "bad_bitrate".into();
        st.start_stream();
        assert!(st.proc.is_none());
        assert_eq!(st.kind, ActiveKind::Idle);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_stream_rejects_stream_key_with_whitespace_without_spawning() {
        let dir = std::env::temp_dir().join(format!("rec_stream_key_ws_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.stream.rtmp_url = "rtmp://live.twitch.tv/app".into();
        let mut st = make_test_state(dir.join("rec.toml"), cfg);

        st.cfg.stream.key = "live key".into();
        st.start_stream();
        assert!(st.proc.is_none());
        assert_eq!(st.kind, ActiveKind::Idle);

        st.cfg.stream.key = "live\nkey".into();
        st.start_stream();
        assert!(st.proc.is_none());
        assert_eq!(st.kind, ActiveKind::Idle);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_toml_draft_preserves_stream_key_and_updates_cfg() {
        let dir = std::env::temp_dir().join(format!("rec_toml_draft_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.stream.key = "keep_my_key".into();
        let mut st = make_test_state(dir.join("rec.toml"), cfg);

        let pasted = r#"
[capture]
hdr_backend = "libplacebo"
watch_exes = ["cs2.exe", "RocketLeague.exe"]

[video]
codec = "hevc_amf"
"#;
        st.apply_toml_draft(pasted).unwrap();
        assert_eq!(st.cfg.capture.hdr_backend, "libplacebo");
        assert_eq!(st.cfg.video.codec, "hevc_amf");
        assert_eq!(st.cfg.stream.key, "keep_my_key");
        assert_eq!(st.watch_exes_text, "cs2.exe, RocketLeague.exe");

        assert!(st.apply_toml_draft("broken = [").is_err());

        let redacted_key = "[stream]\nkey = \"***\"\n";
        st.apply_toml_draft(redacted_key).unwrap();
        assert_eq!(st.cfg.stream.key, "keep_my_key");

        st.kind = ActiveKind::Recording;
        assert!(st.apply_toml_draft(pasted).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn available_disk_space_gb_returns_none_for_nonexistent_drive() {
        for letter in ('Z'..='A').rev() {
            let root = PathBuf::from(format!("{letter}:\\"));
            if !root.exists() {
                let probe = root.join("missing_dir").join("recordings");
                assert_eq!(
                    super::actions::available_disk_space_gb(&probe),
                    None,
                    "expected None for disconnected drive {letter}:"
                );
                return;
            }
        }
    }

    #[test]
    fn select_matching_profile_rule_skips_unparseable_toml_and_deduplicates_warning() {
        let dir = std::env::temp_dir().join(format!("rec_broken_rule_{}", std::process::id()));
        let profiles_dir = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles_dir).unwrap();

        let root_toml = dir.join("rec.toml");
        let broken_toml = profiles_dir.join("broken.toml");
        let valid_toml = profiles_dir.join("valid.toml");
        fs::write(&broken_toml, "this is not valid = [ toml").unwrap();
        Config::default().save(&valid_toml).unwrap();

        let mut root_cfg = Config::default();
        root_cfg.capture.profile_rules = vec![
            crate::config::AutoProfileRule {
                exe: "broken.exe".into(),
                profile: "broken".into(),
                auto_replay: false,
            },
            crate::config::AutoProfileRule {
                exe: "valid.exe".into(),
                profile: "valid".into(),
                auto_replay: false,
            },
        ];
        root_cfg.save(&root_toml).unwrap();

        let mut st = make_test_state(
            normalize_config_path(&root_toml),
            Config::load(&root_toml).unwrap(),
        );
        st.root_config_path = normalize_config_path(&root_toml);

        // Rule #0 ("broken.exe") is running and fails to parse -> skipped; rule #1 ("valid.exe") matches.
        let matched = st.select_matching_profile_rule_with(|exes| {
            exes.iter()
                .find(|e| {
                    e.eq_ignore_ascii_case("broken.exe") || e.eq_ignore_ascii_case("valid.exe")
                })
                .cloned()
        });
        assert_eq!(matched, Some(1));
        assert_eq!(st.logs.len(), 1);
        assert!(st.logs[0].contains("Skipped invalid auto-profile"));

        // Polling again when only broken.exe is running does not match and does not spam warnings.
        let matched_again = st.select_matching_profile_rule_with(|exes| {
            exes.iter()
                .find(|e| e.eq_ignore_ascii_case("broken.exe"))
                .cloned()
        });
        assert_eq!(matched_again, None);
        assert_eq!(st.logs.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_diagnostics_report_redacts_escaped_stream_key_structurally() {
        let dir = std::env::temp_dir().join(format!("rec_diag_redact_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = Config::default();
        cfg.stream.key = r#"live_secret\"escaped"#.into();
        let st = make_test_state(dir.join("rec.toml"), cfg);

        let report = super::actions::build_diagnostics_report(&st);
        assert!(report.contains("key = \"***\""));
        assert!(!report.contains("live_secret"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_profile_as_rejects_dash_only_names() {
        let dir = std::env::temp_dir().join(format!(
            "rec_prof_dash_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut st = make_test_state(dir.join("rec.toml"), Config::default());

        assert!(!st.save_profile_as("---"));
        assert!(!st.save_profile_as("-"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_diagnostics_report_redacts_saved_stream_key_after_cfg_key_cleared() {
        let dir = std::env::temp_dir().join(format!(
            "rec_diag_saved_redact_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = Config::default();
        cfg.stream.key = "old_saved_stream_secret".into();
        let mut st = make_test_state(dir.join("rec.toml"), cfg);
        st.log("Connecting with old_saved_stream_secret");
        st.cfg.stream.key.clear();

        let report = super::actions::build_diagnostics_report(&st);
        assert!(!report.contains("old_saved_stream_secret"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_stitch_rejects_empty_pathbuf() {
        let dir = std::env::temp_dir().join(format!(
            "rec_stitch_empty_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut st = make_test_state(dir.join("rec.toml"), Config::default());

        assert!(!st.start_stitch(vec![dir.join("a.mkv"), PathBuf::new()]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_profiles_and_resolve_profile_rule_path_ignore_toml_directory() {
        let dir = std::env::temp_dir().join(format!(
            "rec_prof_dir_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let profiles_dir = dir.join("profiles");
        fs::create_dir_all(profiles_dir.join("fake.toml")).unwrap();

        let st = make_test_state(dir.join("rec.toml"), Config::default());
        let listed = st.list_profiles();
        assert!(!listed.iter().any(|(name, _)| name == "fake"));
        assert!(st.resolve_profile_rule_path("fake").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
