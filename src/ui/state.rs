use eframe::egui;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Instant, SystemTime};

pub type ThumbKey = (PathBuf, SystemTime);
pub const MAX_CACHED_THUMBNAILS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Recorder,
    Library,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Appearance,
    Profiles,
    Capture,
    Video,
    AudioOutput,
    AudioInput,
    AudioMixing,
    Output,
    StreamHotkeys,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryFilter {
    #[default]
    All,
    Pinned,
    Recordings,
    Clips,
    Screenshots,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibrarySort {
    #[default]
    Newest,
    Size,
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFilter {
    #[default]
    All,
    Warnings,
    Errors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfileScopeFilter {
    #[default]
    All,
    Monitor(u32),
    Window,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileTargetScope {
    Desktop {
        monitor_index: u32,
        hdr_enabled: bool,
    },
    Window {
        label: String,
    },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub expires_at: Instant,
}

#[derive(Debug, Clone)]
pub struct MeterBallistics {
    pub level_db: f32,
    pub peak_db: f32,
    pub peak_until: Instant,
    pub clip_until: Option<Instant>,
    pub last_update: Instant,
}

impl Default for MeterBallistics {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            level_db: -60.0,
            peak_db: -60.0,
            peak_until: now,
            clip_until: None,
            last_update: now,
        }
    }
}

impl MeterBallistics {
    /// Update meter with fast attack, ~20 dB/s decay, 1.5 s peak hold, and 2 s clip latch.
    pub fn update(&mut self, sample_db: f32, now: Instant) {
        let dt = now
            .saturating_duration_since(self.last_update)
            .as_secs_f32()
            .min(0.25);
        self.last_update = now;

        let clamped = if sample_db.is_finite() {
            sample_db.clamp(-60.0, 0.0)
        } else {
            -60.0
        };
        if clamped >= self.level_db {
            self.level_db = clamped;
        } else {
            self.level_db = (self.level_db - 20.0 * dt).max(clamped).max(-60.0);
        }

        if clamped >= self.peak_db || now >= self.peak_until {
            self.peak_db = self.level_db.max(clamped);
            self.peak_until = now + std::time::Duration::from_millis(1500);
        }

        if clamped >= -0.5 {
            self.clip_until = Some(now + std::time::Duration::from_secs(2));
        } else if let Some(until) = self.clip_until
            && now >= until
        {
            self.clip_until = None;
        }
    }

    pub fn is_clipping(&self, now: Instant) -> bool {
        self.clip_until.is_some_and(|u| now < u)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

pub struct UiState {
    pub tab: Tab,
    pub nav_expanded: bool,
    pub log_open: bool,
    pub log_filter: LogFilter,
    pub log_auto_scroll: bool,
    pub library_search: String,
    pub focus_library_search: bool,
    pub library_filter: LibraryFilter,
    pub library_sort: LibrarySort,
    pub audio_track_select: crate::compress::AudioTrackSelect,
    pub export_track_balance_db: f32,
    pub export_normalize_lufs: bool,
    pub selected_media: Vec<PathBuf>,
    pub bulk_delete_confirm: bool,
    pub trim_target: Option<PathBuf>,
    pub trim_duration: Option<f64>,
    pub trim_audio_streams: Option<usize>,
    pub trim_waveform: Vec<f32>,
    pub trim_bookmarks: Vec<crate::session::Bookmark>,
    pub trim_selected_bookmark: Option<usize>,
    pub trim_bookmark_label: String,
    pub trim_cursor_sec: f64,
    pub trim_start: f64,
    pub trim_end: f64,
    pub trim_end_edited: bool,
    pub trim_last_handle: u8,
    pub trim_preview_pending: Option<(PathBuf, f64, &'static str, Instant)>,
    pub trim_preview_tex: Option<(PathBuf, f64, &'static str, egui::TextureHandle)>,
    pub trim_aspect: crate::compress::ExportAspect,
    pub trim_animated: Option<crate::compress::AnimatedFormat>,
    pub trim_compress_mb: Option<f64>,
    pub trim_compress_custom: bool,
    pub trim_compress_custom_mb: f64,
    pub compress_custom_mb: f64,
    pub delete_confirm: Option<PathBuf>,
    pub rename_target: Option<PathBuf>,
    pub rename_text: String,
    pub capturing_hotkey: Option<usize>,
    pub desktop_meter: MeterBallistics,
    pub mic_meter: MeterBallistics,
    pub fps_history: VecDeque<f32>,
    pub bitrate_history: VecDeque<f32>,
    pub toasts: Vec<Toast>,
    pub settings_jump: Option<SettingsSection>,
    pub new_profile_name: String,
    pub profile_scope_filter: ProfileScopeFilter,
    pub profile_scope_cache: HashMap<PathBuf, (Option<SystemTime>, ProfileTargetScope)>,
    pub show_profile_toml: bool,
    pub profile_toml_draft: String,
    pub preview_tex: Option<egui::TextureHandle>,
    pub preview_error: Option<String>,
    pub preview_last_at: Option<std::time::Instant>,
    pub preview_rx: Option<std::sync::mpsc::Receiver<Result<Vec<u8>, String>>>,
    pub test_encode_rx:
        Option<std::sync::mpsc::Receiver<Result<crate::ffmpeg::TestEncodeResult, String>>>,
    pub test_encode_result: Option<crate::ffmpeg::TestEncodeResult>,
    pub test_encode_error: Option<String>,
    pub library_cache_key: Option<(u64, String, LibraryFilter, LibrarySort)>,
    pub library_cached_indices: Vec<usize>,
    pub last_pruned_library_rev: u64,
    pub queue_expanded: bool,
    pub thumbnails: HashMap<ThumbKey, Option<egui::TextureHandle>>,
    pub thumb_order: VecDeque<ThumbKey>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            tab: Tab::Recorder,
            nav_expanded: false,
            log_open: false,
            log_filter: LogFilter::All,
            log_auto_scroll: true,
            library_search: String::new(),
            focus_library_search: false,
            library_filter: LibraryFilter::All,
            library_sort: LibrarySort::Newest,
            audio_track_select: crate::compress::AudioTrackSelect::default(),
            export_track_balance_db: 0.0,
            export_normalize_lufs: false,
            selected_media: Vec::new(),
            bulk_delete_confirm: false,
            trim_target: None,
            trim_duration: None,
            trim_audio_streams: None,
            trim_waveform: Vec::new(),
            trim_bookmarks: Vec::new(),
            trim_selected_bookmark: None,
            trim_bookmark_label: String::new(),
            trim_cursor_sec: 0.0,
            trim_start: 0.0,
            trim_end: 10.0,
            trim_end_edited: false,
            trim_last_handle: 0,
            trim_preview_pending: None,
            trim_preview_tex: None,
            trim_aspect: crate::compress::ExportAspect::Original,
            trim_animated: None,
            trim_compress_mb: None,
            trim_compress_custom: false,
            trim_compress_custom_mb: 15.0,
            compress_custom_mb: 15.0,
            delete_confirm: None,
            rename_target: None,
            rename_text: String::new(),
            capturing_hotkey: None,
            desktop_meter: MeterBallistics::default(),
            mic_meter: MeterBallistics::default(),
            fps_history: VecDeque::with_capacity(64),
            bitrate_history: VecDeque::with_capacity(64),
            toasts: Vec::new(),
            settings_jump: None,
            new_profile_name: String::new(),
            profile_scope_filter: ProfileScopeFilter::All,
            profile_scope_cache: HashMap::new(),
            show_profile_toml: false,
            profile_toml_draft: String::new(),
            preview_tex: None,
            preview_error: None,
            preview_last_at: None,
            preview_rx: None,
            test_encode_rx: None,
            test_encode_result: None,
            test_encode_error: None,
            library_cache_key: None,
            library_cached_indices: Vec::new(),
            last_pruned_library_rev: 0,
            queue_expanded: false,
            thumbnails: HashMap::new(),
            thumb_order: VecDeque::new(),
        }
    }
}

impl UiState {
    #[cfg(test)]
    pub fn push_toast(&mut self, message: impl Into<String>, kind: ToastKind) {
        let now = Instant::now();
        self.push_toast_entry(Toast {
            message: message.into(),
            kind,
            expires_at: now + std::time::Duration::from_secs(4),
        });
    }

    pub fn push_toast_entry(&mut self, toast: Toast) {
        let now = Instant::now();
        self.toasts.retain(|t| t.expires_at > now);
        if toast.expires_at <= now {
            return;
        }
        self.toasts.push(toast);
        if self.toasts.len() > 4 {
            let drop_n = self.toasts.len() - 4;
            self.toasts.drain(..drop_n);
        }
    }

    pub fn push_telemetry_sample(&mut self, fps: f64, bitrate_kbps: f64) {
        if self.fps_history.len() >= 60 {
            self.fps_history.pop_front();
        }
        self.fps_history.push_back(fps as f32);

        if self.bitrate_history.len() >= 60 {
            self.bitrate_history.pop_front();
        }
        self.bitrate_history
            .push_back((bitrate_kbps / 1000.0) as f32);
    }

    pub fn clear_live_telemetry(&mut self) {
        self.desktop_meter.reset();
        self.mic_meter.reset();
        self.fps_history.clear();
        self.bitrate_history.clear();
    }

    pub fn clear_trim_state(&mut self) {
        self.trim_target = None;
        self.trim_duration = None;
        self.trim_audio_streams = None;
        self.trim_waveform.clear();
        self.trim_bookmarks.clear();
        self.trim_selected_bookmark = None;
        self.trim_bookmark_label.clear();
        self.trim_cursor_sec = 0.0;
        self.trim_end_edited = false;
        self.trim_last_handle = 0;
        self.trim_preview_pending = None;
        self.trim_preview_tex = None;
        self.trim_aspect = crate::compress::ExportAspect::Original;
        self.trim_animated = None;
        self.trim_compress_mb = None;
        self.trim_compress_custom = false;
    }

    pub fn schedule_trim_preview(&mut self, path: PathBuf, sec: f64, label: &'static str) {
        self.trim_preview_pending = Some((
            path,
            sec.max(0.0),
            label,
            Instant::now() + std::time::Duration::from_millis(120),
        ));
    }

    pub fn insert_thumbnail(&mut self, key: ThumbKey, tex: Option<egui::TextureHandle>) {
        if let Some(pos) = self.thumb_order.iter().position(|k| k == &key) {
            self.thumb_order.remove(pos);
        }
        if !self.thumbnails.contains_key(&key) {
            while self.thumbnails.len() >= MAX_CACHED_THUMBNAILS {
                if let Some(oldest) = self.thumb_order.pop_front() {
                    self.thumbnails.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        self.thumb_order.push_back(key.clone());
        self.thumbnails.insert(key, tex);
    }

    pub fn clear_failed_thumbnails(&mut self) {
        self.thumbnails.retain(|_, v| v.is_some());
        self.thumb_order.retain(|k| self.thumbnails.contains_key(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_and_classic_toasts_do_not_persist() {
        let mut ui = UiState::default();
        ui.push_toast("hello", ToastKind::Info);
        assert_eq!(ui.toasts.len(), 1);
        ui.toasts[0].expires_at = Instant::now() - std::time::Duration::from_secs(1);
        let now = Instant::now();
        ui.toasts.retain(|t| t.expires_at > now);
        assert!(ui.toasts.is_empty());
    }

    #[test]
    fn meter_ballistics_handles_nan_without_poisoning() {
        let mut m = MeterBallistics::default();
        let t0 = Instant::now();
        m.update(-12.0, t0);
        assert!(m.peak_db.is_finite() && (m.peak_db - (-12.0)).abs() < 1e-4);
        m.update(f32::NAN, t0 + std::time::Duration::from_millis(50));
        assert!(m.level_db.is_finite());
        assert!(m.peak_db.is_finite());
    }

    #[test]
    fn meter_ballistics_keeps_peak_above_level_when_hold_expires() {
        let mut m = MeterBallistics::default();
        let t0 = Instant::now();
        m.update(-6.0, t0);
        // Advance in 200ms steps past the 1500ms peak hold while feeding silence
        let mut t = t0;
        for _ in 0..8 {
            t += std::time::Duration::from_millis(200);
            m.update(-60.0, t);
        }
        assert!(
            m.peak_db >= m.level_db,
            "peak_db ({}) dropped below level_db ({})",
            m.peak_db,
            m.level_db
        );
    }

    #[test]
    fn thumbnail_cache_is_bounded_by_lru_capacity() {
        let mut ui = UiState::default();
        let t0 = SystemTime::UNIX_EPOCH;
        for i in 0..70u64 {
            let key = (
                PathBuf::from(format!("clip_{i}.mkv")),
                t0 + std::time::Duration::from_secs(i),
            );
            ui.insert_thumbnail(key, None);
        }
        assert_eq!(ui.thumbnails.len(), MAX_CACHED_THUMBNAILS);
        assert_eq!(ui.thumb_order.len(), MAX_CACHED_THUMBNAILS);
        assert!(
            !ui.thumbnails
                .contains_key(&(PathBuf::from("clip_0.mkv"), t0))
        );
        assert!(ui.thumbnails.contains_key(&(
            PathBuf::from("clip_69.mkv"),
            t0 + std::time::Duration::from_secs(69)
        )));
    }

    #[test]
    fn updating_existing_thumbnail_at_capacity_does_not_evict_oldest() {
        let mut ui = UiState::default();
        let t0 = SystemTime::UNIX_EPOCH;
        let oldest_key = (PathBuf::from("clip_0.mkv"), t0);
        let existing_key = (
            PathBuf::from("clip_10.mkv"),
            t0 + std::time::Duration::from_secs(10),
        );
        for i in 0..MAX_CACHED_THUMBNAILS as u64 {
            let key = (
                PathBuf::from(format!("clip_{i}.mkv")),
                t0 + std::time::Duration::from_secs(i),
            );
            ui.insert_thumbnail(key, None);
        }
        assert_eq!(ui.thumbnails.len(), MAX_CACHED_THUMBNAILS);

        // Re-inserting an already-cached key must not evict clip_0.
        ui.insert_thumbnail(existing_key.clone(), None);
        assert_eq!(ui.thumbnails.len(), MAX_CACHED_THUMBNAILS);
        assert_eq!(ui.thumb_order.len(), MAX_CACHED_THUMBNAILS);
        assert!(ui.thumbnails.contains_key(&oldest_key));
        assert!(ui.thumbnails.contains_key(&existing_key));
    }

    #[test]
    fn clear_trim_state_resets_trim_end_edited_and_probe_fields() {
        let mut ui = UiState {
            trim_target: Some(PathBuf::from("clip.mkv")),
            trim_duration: Some(42.0),
            trim_audio_streams: Some(2),
            trim_waveform: vec![0.1, 0.5, 0.9],
            trim_bookmarks: vec![
                crate::session::Bookmark {
                    time_s: 3.0,
                    label: "A".into(),
                },
                crate::session::Bookmark {
                    time_s: 12.0,
                    label: String::new(),
                },
            ],
            trim_selected_bookmark: Some(1),
            trim_bookmark_label: "A".into(),
            trim_cursor_sec: 3.0,
            trim_end_edited: true,
            trim_preview_pending: Some((PathBuf::from("clip.mkv"), 1.0, "Start", Instant::now())),
            trim_aspect: crate::compress::ExportAspect::VerticalBlurPillarbox,
            trim_animated: Some(crate::compress::AnimatedFormat::Gif),
            trim_compress_mb: Some(10.0),
            trim_compress_custom: true,
            ..Default::default()
        };

        ui.clear_trim_state();
        assert!(ui.trim_target.is_none());
        assert!(ui.trim_duration.is_none());
        assert!(ui.trim_audio_streams.is_none());
        assert!(ui.trim_waveform.is_empty());
        assert!(ui.trim_bookmarks.is_empty());
        assert!(ui.trim_selected_bookmark.is_none());
        assert!(ui.trim_bookmark_label.is_empty());
        assert_eq!(ui.trim_cursor_sec, 0.0);
        assert!(!ui.trim_end_edited);
        assert!(ui.trim_preview_pending.is_none());
        assert!(ui.trim_preview_tex.is_none());
        assert_eq!(ui.trim_aspect, crate::compress::ExportAspect::Original);
        assert!(ui.trim_animated.is_none());
        assert!(ui.trim_compress_mb.is_none());
        assert!(!ui.trim_compress_custom);
    }

    #[test]
    fn clear_failed_thumbnails_removes_none_entries_from_map_and_order() {
        let mut ui = UiState::default();
        let t0 = SystemTime::UNIX_EPOCH;
        let k1 = (PathBuf::from("fail_1.mkv"), t0);
        let k2 = (
            PathBuf::from("fail_2.mkv"),
            t0 + std::time::Duration::from_secs(1),
        );
        ui.insert_thumbnail(k1.clone(), None);
        ui.insert_thumbnail(k2.clone(), None);
        assert_eq!(ui.thumbnails.len(), 2);
        assert_eq!(ui.thumb_order.len(), 2);

        ui.clear_failed_thumbnails();
        assert!(ui.thumbnails.is_empty());
        assert!(ui.thumb_order.is_empty());
    }
}
