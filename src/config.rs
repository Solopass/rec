use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Replace non-empty `secret.trim()` occurrences with `"***"`.
pub fn redact_secret(text: &str, secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        text.to_string()
    } else {
        text.replace(trimmed, "***")
    }
}

/// Strip Windows extended-length `\\?\` prefix while preserving UNC `\\server\share` paths.
pub fn clean_windows_path_string(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

/// Parse a bitrate string like `"6M"`, `"128k"`, `"1.5G"`, or raw bps into Mbps.
pub(crate) fn parse_bitrate_mbps(spec: &str) -> Option<f64> {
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
    if num.chars().any(char::is_whitespace) {
        return None;
    }
    num.parse::<f64>()
        .ok()
        .map(|v| v * mult)
        .filter(|v| v.is_finite() && *v > 0.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiAccent {
    #[default]
    Crimson,
    Teal,
    Violet,
    Amber,
    Emerald,
}

impl<'de> Deserialize<'de> for UiAccent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "crimson" => Ok(UiAccent::Crimson),
            "teal" => Ok(UiAccent::Teal),
            "violet" => Ok(UiAccent::Violet),
            "amber" => Ok(UiAccent::Amber),
            "emerald" => Ok(UiAccent::Emerald),
            other => {
                eprintln!("warning: unknown ui.accent '{other}', falling back to crimson");
                Ok(UiAccent::Crimson)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HudCorner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

impl<'de> Deserialize<'de> for HudCorner {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "top_left" | "topleft" => Ok(HudCorner::TopLeft),
            "top_right" | "topright" => Ok(HudCorner::TopRight),
            "bottom_left" | "bottomleft" => Ok(HudCorner::BottomLeft),
            "bottom_right" | "bottomright" => Ok(HudCorner::BottomRight),
            other => {
                eprintln!("warning: unknown ui.hud_corner '{other}', falling back to top_right");
                Ok(HudCorner::TopRight)
            }
        }
    }
}

fn serialize_scale<S: serde::Serializer>(v: &f32, s: S) -> Result<S::Ok, S::Error> {
    let rounded = ((*v as f64) * 100.0).round() / 100.0;
    s.serialize_f64(rounded)
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct UiConfig {
    pub nav_expanded: bool,
    pub log_open: bool,
    #[serde(serialize_with = "serialize_scale")]
    pub scale: f32,
    pub compact: bool,
    pub light_mode: bool,
    pub accent: UiAccent,
    pub show_sparklines: bool,
    pub confirm_delete: bool,
    pub title_stats: bool,
    pub hud_enabled: bool,
    pub hud_corner: HudCorner,
    #[serde(serialize_with = "serialize_scale")]
    pub hud_opacity: f32,
    pub hud_monitor_index: u32,
    pub hud_show_when_idle: bool,
    pub preview_enabled: bool,
    pub preview_fps: u32,
    pub preview_width: u32,
    pub test_encode_secs: u32,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            nav_expanded: false,
            log_open: false,
            scale: 1.0,
            compact: false,
            light_mode: false,
            accent: UiAccent::default(),
            show_sparklines: true,
            confirm_delete: true,
            title_stats: false,
            hud_enabled: false,
            hud_corner: HudCorner::default(),
            hud_opacity: 0.85,
            hud_monitor_index: 0,
            hud_show_when_idle: false,
            preview_enabled: false,
            preview_fps: 1,
            preview_width: 640,
            test_encode_secs: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
#[derive(Default)]
pub struct Config {
    pub ui: UiConfig,
    pub capture: CaptureConfig,
    pub video: VideoConfig,
    pub audio: AudioConfig,
    pub output: OutputConfig,
    pub stream: StreamConfig,
    pub hotkeys: HotkeysConfig,
    #[serde(skip)]
    pub base_dir: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

/// Rule mapping a running executable to a profile in `profiles/` with optional auto-replay.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AutoProfileRule {
    pub exe: String,
    pub profile: String,
    #[serde(default = "default_true")]
    pub auto_replay: bool,
}

/// Parse a `WxH` stream output resolution (even dimensions, 160x90..=7680x4320).
pub fn parse_resolution(spec: &str) -> Option<(u32, u32)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (w_str, h_str) = trimmed.split_once(['x', 'X'])?;
    let w = w_str.trim().parse::<u32>().ok()?;
    let h = h_str.trim().parse::<u32>().ok()?;
    if (160..=7680).contains(&w) && (90..=4320).contains(&h) && w % 2 == 0 && h % 2 == 0 {
        Some((w, h))
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct CaptureConfig {
    pub mode: String,
    pub monitor_index: u32,
    pub capture_mode: String,
    pub window_exe: String,
    pub window_title: String,
    pub capture_cursor: bool,
    pub framerate: u32,
    pub hdr_tonemap: bool,
    pub hdr_passthrough: bool,
    pub hdr_backend: String,
    pub watch_exes: Vec<String>,
    pub profile_rules: Vec<AutoProfileRule>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct VideoConfig {
    pub codec: String,
    pub rate_control: String,
    pub qp_i: u32,
    pub qp_p: u32,
    pub qp_b: u32,
    pub bitrate: String,
    pub max_bitrate: String,
    pub bufsize: String,
    pub gop: u32,
    pub b_frames: u32,
    pub bf_pattern: u32,
    pub aq_mode: String,
    pub pa_paq_mode: String,
    pub pa_taq_mode: u32,
    pub high_motion_boost: bool,
    pub preencode: bool,
    pub preanalysis: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DesktopAudioMode {
    #[default]
    AllDesktop,
    IncludeProcess,
    ExcludeProcess,
}

impl<'de> Deserialize<'de> for DesktopAudioMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "all_desktop" | "alldesktop" | "all" => Ok(DesktopAudioMode::AllDesktop),
            "include_process" | "includeprocess" | "include" => {
                Ok(DesktopAudioMode::IncludeProcess)
            }
            "exclude_process" | "excludeprocess" | "exclude" => {
                Ok(DesktopAudioMode::ExcludeProcess)
            }
            other => {
                eprintln!(
                    "warning: unknown audio.desktop_mode '{other}', falling back to all_desktop"
                );
                Ok(DesktopAudioMode::AllDesktop)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MicKeyMode {
    #[default]
    Toggle,
    PushToTalk,
    PushToMute,
}

impl<'de> serde::Deserialize<'de> for MicKeyMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "toggle" => Ok(MicKeyMode::Toggle),
            "push_to_talk" | "pushtotalk" | "ptt" => Ok(MicKeyMode::PushToTalk),
            "push_to_mute" | "pushtomute" | "ptm" => Ok(MicKeyMode::PushToMute),
            other => {
                eprintln!("warning: unknown audio.mic_key_mode '{other}', falling back to toggle");
                Ok(MicKeyMode::Toggle)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct AudioConfig {
    pub enabled: bool,
    pub desktop_loopback: bool,
    pub desktop_device: String,
    pub desktop_mode: DesktopAudioMode,
    pub desktop_target_exe: String,
    pub desktop_gain_db: f32,
    pub separate_tracks: bool,
    pub mix_limiter: bool,
    pub device: String,
    pub bitrate: String,
    pub mic_denoise: bool,
    pub mic_speaker_gate: bool,
    pub mic_aec: bool,
    pub mic_mono: bool,
    pub mic_gate_db: f32,
    pub mic_muted: bool,
    pub mic_gain_db: f32,
    pub mic_key_mode: MicKeyMode,
    pub ptt_release_delay_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct OutputConfig {
    pub record_dir: String,
    pub replay_dir: String,
    pub clip_dir: String,
    pub screenshot_dir: String,
    pub replay_buffer_seconds: u32,
    pub replay_segment_seconds: u32,
    pub post_clip_seconds: u32,
    pub auto_name_by_app: bool,
    pub auto_folder_by_app: bool,
    pub start_with_windows: bool,
    pub audio_cues: bool,
    pub visual_toast: bool,
    pub start_minimized: bool,
    pub max_storage_gb: f64,
    pub low_disk_warning_gb: f64,
    pub media_player: String,
    pub auto_copy_compressed: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct StreamConfig {
    pub codec: String,
    pub rtmp_url: String,
    pub key: String,
    pub gop: u32,
    pub bitrate: String,
    pub max_bitrate: String,
    pub bufsize: String,
    pub audio_bitrate: String,
    pub output_resolution: String,
    pub output_fps: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub start_stop: String,
    pub save_clip: String,
    pub screenshot: String,
    pub bookmark: String,
    pub mute_mic: String,
    pub toggle_replay: String,
    pub ptt: String,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            mode: "desktop".into(),
            monitor_index: 0,
            capture_mode: "keep_framerate".into(),
            window_exe: String::new(),
            window_title: String::new(),
            capture_cursor: true,
            framerate: 60,
            hdr_tonemap: false,
            hdr_passthrough: false,
            hdr_backend: "zscale".into(),
            watch_exes: Vec::new(),
            profile_rules: Vec::new(),
        }
    }
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            codec: "av1_amf".into(),
            rate_control: "cqp".into(),
            qp_i: 90,
            qp_p: 100,
            qp_b: 110,
            bitrate: "6M".into(),
            max_bitrate: "10M".into(),
            bufsize: "10M".into(),
            gop: 600,
            b_frames: 3,
            bf_pattern: 2,
            aq_mode: "caq".into(),
            pa_paq_mode: "caq".into(),
            pa_taq_mode: 2,
            high_motion_boost: true,
            preencode: false,
            preanalysis: false,
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            desktop_loopback: true,
            desktop_device: String::new(),
            desktop_mode: DesktopAudioMode::AllDesktop,
            desktop_target_exe: String::new(),
            desktop_gain_db: 0.0,
            separate_tracks: true,
            mix_limiter: true,
            device: String::new(),
            bitrate: "192k".into(),
            mic_denoise: false,
            mic_speaker_gate: false,
            mic_aec: false,
            mic_mono: true,
            mic_gate_db: -80.0,
            mic_muted: false,
            mic_gain_db: 0.0,
            mic_key_mode: MicKeyMode::default(),
            ptt_release_delay_ms: 250,
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            record_dir: "recordings".into(),
            replay_dir: "replay_buffer".into(),
            clip_dir: "clips".into(),
            screenshot_dir: "screenshots".into(),
            replay_buffer_seconds: 30,
            replay_segment_seconds: 5,
            post_clip_seconds: 0,
            auto_name_by_app: true,
            auto_folder_by_app: false,
            start_with_windows: false,
            audio_cues: true,
            visual_toast: false,
            start_minimized: false,
            max_storage_gb: 0.0,
            low_disk_warning_gb: 5.0,
            media_player: String::new(),
            auto_copy_compressed: false,
        }
    }
}

/// Validate an ingest URL as `rtmp://` or `rtmps://` with a non-empty host.
pub fn is_valid_rtmp_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("rtmp://") {
        r
    } else if let Some(r) = lower.strip_prefix("rtmps://") {
        r
    } else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    !host.is_empty() && !rest.chars().any(char::is_whitespace)
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            codec: "h264_amf".into(),
            rtmp_url: "rtmp://a.twitch.tv/app/".into(),
            key: String::new(),
            gop: 120,
            bitrate: "6M".into(),
            max_bitrate: "10M".into(),
            bufsize: "10M".into(),
            audio_bitrate: "128k".into(),
            output_resolution: String::new(),
            output_fps: 0,
        }
    }
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            start_stop: "Ctrl+Shift+R".into(),
            save_clip: "Ctrl+Shift+C".into(),
            screenshot: "Ctrl+Shift+S".into(),
            bookmark: "Ctrl+Shift+B".into(),
            mute_mic: "Ctrl+Shift+M".into(),
            toggle_replay: String::new(),
            ptt: String::new(),
        }
    }
}

impl Config {
    /// Load configuration from a TOML file, or return defaults if missing.
    pub fn load(path: &Path) -> Result<Self, String> {
        let base_dir = resolve_base_dir(path);
        let mut cfg = if !path.exists() {
            Self::default()
        } else {
            let raw = fs::read_to_string(path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            toml::from_str(&raw).map_err(|e| format!("failed to parse {}: {e}", path.display()))?
        };
        cfg.normalize();
        cfg.base_dir = base_dir;
        Ok(cfg)
    }

    pub fn normalize(&mut self) {
        self.capture.framerate = self.capture.framerate.max(1);
        if self.capture.hdr_tonemap && self.capture.hdr_passthrough {
            self.capture.hdr_passthrough = false;
        }
        self.capture.hdr_backend = if self
            .capture
            .hdr_backend
            .trim()
            .eq_ignore_ascii_case("libplacebo")
        {
            "libplacebo".into()
        } else {
            "zscale".into()
        };
        if self.stream.output_fps > 0 {
            self.stream.output_fps = self.stream.output_fps.clamp(15, 120);
        }
        self.video.gop = self.video.gop.max(1);
        self.stream.gop = self.stream.gop.max(1);
        self.output.replay_segment_seconds = self.output.replay_segment_seconds.max(1);
        self.output.replay_buffer_seconds = self.output.replay_buffer_seconds.max(1);
        self.output.post_clip_seconds = self.output.post_clip_seconds.min(30);
        self.ui.scale = if self.ui.scale.is_finite() {
            ((self.ui.scale * 100.0).round() / 100.0).clamp(0.80, 1.75)
        } else {
            1.0
        };
        self.ui.hud_opacity = if self.ui.hud_opacity.is_finite() {
            ((self.ui.hud_opacity * 100.0).round() / 100.0).clamp(0.30, 1.0)
        } else {
            0.85
        };
        self.ui.preview_fps = match self.ui.preview_fps {
            0 | 1 | 2 | 5 => self.ui.preview_fps,
            n if n < 2 => 1,
            n if n < 5 => 2,
            _ => 5,
        };
        self.ui.preview_width = self.ui.preview_width.clamp(320, 1280);
        self.ui.test_encode_secs = self.ui.test_encode_secs.clamp(1, 30);
        self.audio.desktop_gain_db = if self.audio.desktop_gain_db.is_finite() {
            self.audio.desktop_gain_db.clamp(-20.0, 20.0)
        } else {
            0.0
        };
        self.audio.mic_gain_db = if self.audio.mic_gain_db.is_finite() {
            self.audio.mic_gain_db.clamp(-20.0, 20.0)
        } else {
            0.0
        };
        self.audio.mic_gate_db = if self.audio.mic_gate_db.is_finite() {
            self.audio.mic_gate_db.clamp(-80.0, -20.0)
        } else {
            -80.0
        };
        self.audio.ptt_release_delay_ms = self.audio.ptt_release_delay_ms.min(2000);
        self.output.max_storage_gb = if self.output.max_storage_gb.is_finite() {
            self.output.max_storage_gb.clamp(0.0, 2000.0)
        } else {
            0.0
        };
        self.output.low_disk_warning_gb = if self.output.low_disk_warning_gb.is_finite() {
            self.output.low_disk_warning_gb.clamp(0.0, 500.0)
        } else {
            5.0
        };
        self.video.qp_i = self.video.qp_i.min(255);
        self.video.qp_p = self.video.qp_p.min(255);
        self.video.qp_b = self.video.qp_b.min(255);
        self.video.b_frames = self.video.b_frames.min(3);
        self.video.pa_taq_mode = self.video.pa_taq_mode.min(2);
        if !self.audio.desktop_loopback {
            self.audio.mic_aec = false;
        }
        let trim_or_default = |field: &mut String, default: String| {
            let trimmed = field.trim();
            if trimmed.is_empty() {
                *field = default;
            } else if trimmed.len() != field.len() {
                *field = trimmed.to_string();
            }
        };
        let default_capture = CaptureConfig::default();
        trim_or_default(&mut self.capture.mode, default_capture.mode);
        if self.capture.capture_mode.trim().is_empty()
            || self
                .capture
                .capture_mode
                .chars()
                .any(|c| matches!(c, ':' | ',' | ';' | '[' | ']') || c.is_whitespace())
        {
            self.capture.capture_mode = default_capture.capture_mode;
        }
        let default_video = VideoConfig::default();
        trim_or_default(&mut self.video.codec, default_video.codec);
        trim_or_default(&mut self.video.rate_control, default_video.rate_control);
        if self.video.rate_control.eq_ignore_ascii_case("cqp") {
            self.video.preencode = false;
            self.video.preanalysis = false;
        }
        trim_or_default(&mut self.video.bitrate, default_video.bitrate);
        trim_or_default(&mut self.video.max_bitrate, default_video.max_bitrate);
        trim_or_default(&mut self.video.bufsize, self.video.max_bitrate.clone());
        trim_or_default(&mut self.video.aq_mode, default_video.aq_mode);
        trim_or_default(&mut self.video.pa_paq_mode, default_video.pa_paq_mode);
        clamp_qp_for_codec(&mut self.video);
        let default_audio = AudioConfig::default();
        trim_or_default(&mut self.audio.bitrate, default_audio.bitrate);
        let default_out = OutputConfig::default();
        if self.output.record_dir.trim().is_empty() {
            self.output.record_dir = default_out.record_dir;
        }
        if self.output.replay_dir.trim().is_empty() {
            self.output.replay_dir = default_out.replay_dir;
        }
        if self.output.clip_dir.trim().is_empty() {
            self.output.clip_dir = default_out.clip_dir;
        }
        if self.output.screenshot_dir.trim().is_empty() {
            self.output.screenshot_dir = default_out.screenshot_dir;
        }
        let default_stream = StreamConfig::default();
        trim_or_default(&mut self.stream.codec, default_stream.codec);
        trim_or_default(&mut self.stream.bitrate, default_stream.bitrate);
        trim_or_default(&mut self.stream.max_bitrate, default_stream.max_bitrate);
        trim_or_default(&mut self.stream.bufsize, self.stream.max_bitrate.clone());
        trim_or_default(&mut self.stream.audio_bitrate, default_stream.audio_bitrate);
    }

    /// Serialize this config to pretty TOML with `stream.key` cleared so it is safe to paste into an AI or share.
    pub fn to_shareable_toml(&self) -> Result<String, String> {
        let mut copy = self.clone();
        copy.stream.key.clear();
        toml::to_string_pretty(&copy).map_err(|e| format!("failed to serialize TOML: {e}"))
    }

    /// Parse a pasted preset TOML string (optionally wrapped in a markdown code fence)
    /// and normalize all values without silently defaulting on syntax errors.
    pub fn parse_preset_toml(raw: &str) -> Result<Self, String> {
        let mut trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("```") {
            let after_lang = rest.find('\n').map_or(rest, |idx| &rest[idx + 1..]);
            if let Some(stripped) = after_lang.trim_end().strip_suffix("```") {
                trimmed = stripped.trim();
            }
        }
        if trimmed.is_empty() {
            return Err("TOML input is empty".into());
        }
        let mut cfg: Self =
            toml::from_str(trimmed).map_err(|e| format!("failed to parse TOML: {e}"))?;
        cfg.normalize();
        Ok(cfg)
    }

    /// Build a copy-paste prompt for creating or tweaking a `rec` TOML preset with an AI.
    pub fn ai_preset_prompt(&self) -> String {
        let current = self.to_shareable_toml().unwrap_or_default();
        format!(
            "Create or update a preset TOML file for `rec` (Windows AMD GPU screen recorder using FFmpeg AMF).\n\
Return ONLY valid TOML in a single code block—no prose before or after. Keep `stream.key = \"\"` empty.\n\
\n\
Key valid values:\n\
- `[capture] mode`: \"desktop\" | \"window\" | \"region\"\n\
- `[capture] hdr_backend`: \"zscale\" (CPU, default) | \"libplacebo\" (GPU/Vulkan)\n\
- `[capture] hdr_tonemap` / `hdr_passthrough`: booleans (mutually exclusive)\n\
- `[video] codec`: \"av1_amf\" (RX 7000+) | \"hevc_amf\" | \"h264_amf\"\n\
- `[video] rate_control`: \"cqp\" | \"cbr\" | \"vbr_latency\" | \"vbr_peak\" (cqp disables preencode/preanalysis)\n\
- `[video] qp_i/qp_p/qp_b`: 0..=255 (AV1) or 0..=51 (HEVC/H.264), `b_frames`: 0..=3, `pa_taq_mode`: 0..=2\n\
- `[audio] desktop_mode`: \"all_desktop\" | \"include_process\" | \"exclude_process\", gains: -20.0..=20.0 dB, `mic_gate_db`: -80.0..=-20.0\n\
- `[stream] output_fps`: 0 or 15..=120, `output_resolution`: \"\" or even \"WxH\" (e.g. \"1920x1080\")\n\
\n\
Goal: <describe the preset you want here, e.g. 1440p60 low-size game clips or HDR passthrough>\n\
\n\
Current config (stream.key redacted):\n\
```toml\n\
{current}```\n"
        )
    }

    /// Resolve a configured directory path (relative paths are anchored to the config file's directory).
    pub fn resolve_dir(&self, raw: &str) -> PathBuf {
        let p = Path::new(raw.trim());
        if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(base) = &self.base_dir {
            base.join(p)
        } else {
            p.to_path_buf()
        }
    }

    /// Resolve a configured output directory path, falling back to `fallback` if `raw` is blank.
    pub fn resolve_output_dir(&self, raw: &str, fallback: &str) -> PathBuf {
        let trimmed = raw.trim();
        let effective = if trimmed.is_empty() {
            fallback
        } else {
            trimmed
        };
        self.resolve_dir(effective)
    }

    /// Save configuration to a TOML file atomically via a sibling temp file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        static SAVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

        let parent = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(p) => {
                fs::create_dir_all(p)
                    .map_err(|e| format!("failed to create {}: {e}", p.display()))?;
                p
            }
            None => Path::new("."),
        };
        let body =
            toml::to_string_pretty(self).map_err(|e| format!("failed to serialize config: {e}"))?;
        let pid = std::process::id();
        let seq = SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let tmp_path = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
        if let Err(e) = fs::write(&tmp_path, body) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to write {}: {e}", tmp_path.display()));
        }
        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to replace {}: {e}", path.display()));
        }
        Ok(())
    }

    /// Apply a named encoder preset to `video`.
    pub fn apply_preset(&mut self, name: &str) {
        match name {
            "rx9070xt" => {
                self.video.codec = "av1_amf".into();
                self.video.rate_control = "cqp".into();
                self.video.qp_i = 85;
                self.video.qp_p = 95;
                self.video.qp_b = 105;
                self.video.gop = 600;
                self.video.b_frames = 3;
                self.video.bf_pattern = 2;
                self.video.aq_mode = "caq".into();
                self.video.pa_paq_mode = "caq".into();
                self.video.pa_taq_mode = 2;
                self.video.high_motion_boost = true;
                self.video.preencode = false;
                self.video.preanalysis = false;
            }
            "high_quality" => {
                self.video.codec = "av1_amf".into();
                self.video.rate_control = "cqp".into();
                self.video.qp_i = 75;
                self.video.qp_p = 85;
                self.video.qp_b = 95;
                self.video.gop = 600;
                self.video.high_motion_boost = true;
            }
            "balanced" => {
                self.video.codec = "av1_amf".into();
                self.video.rate_control = "cqp".into();
                self.video.qp_i = 90;
                self.video.qp_p = 100;
                self.video.qp_b = 110;
                self.video.gop = 600;
                self.video.high_motion_boost = true;
            }
            "compact" => {
                self.video.codec = "av1_amf".into();
                self.video.rate_control = "vbr_peak".into();
                self.video.bitrate = "12M".into();
                self.video.max_bitrate = "20M".into();
                self.video.bufsize = "20M".into();
                self.video.gop = 600;
                self.video.high_motion_boost = true;
            }
            "stream" => {
                self.video.codec = "h264_amf".into();
                self.video.rate_control = "vbr_peak".into();
                self.video.bitrate = "6M".into();
                self.video.max_bitrate = "8M".into();
                self.video.bufsize = "8M".into();
                self.video.gop = 120;
            }
            _ => {}
        }
        clamp_qp_for_codec(&mut self.video);
    }

    /// Apply a named stream preset to `stream`.
    pub fn apply_stream_preset(&mut self, name: &str) {
        match name {
            "twitch_1080p60" => {
                self.stream.codec = "h264_amf".into();
                self.stream.output_resolution = "1920x1080".into();
                self.stream.output_fps = 60;
                self.stream.bitrate = "6M".into();
                self.stream.max_bitrate = "6M".into();
                self.stream.bufsize = "6M".into();
                self.stream.gop = 120;
                self.stream.audio_bitrate = "160k".into();
            }
            "twitch_720p60" => {
                self.stream.codec = "h264_amf".into();
                self.stream.output_resolution = "1280x720".into();
                self.stream.output_fps = 60;
                self.stream.bitrate = "4500k".into();
                self.stream.max_bitrate = "4500k".into();
                self.stream.bufsize = "4500k".into();
                self.stream.gop = 120;
                self.stream.audio_bitrate = "160k".into();
            }
            "youtube_1440p60" => {
                self.stream.codec = "h264_amf".into();
                self.stream.output_resolution = "2560x1440".into();
                self.stream.output_fps = 60;
                self.stream.bitrate = "18M".into();
                self.stream.max_bitrate = "22M".into();
                self.stream.bufsize = "22M".into();
                self.stream.gop = 120;
                self.stream.audio_bitrate = "192k".into();
            }
            _ => {}
        }
    }
}

pub(crate) fn clamp_qp_for_codec(video: &mut VideoConfig) {
    if !video.codec.trim().eq_ignore_ascii_case("av1_amf")
        && (video.qp_i > 51 || video.qp_p > 51 || video.qp_b > 51)
    {
        video.qp_i = 20;
        video.qp_p = 22;
        video.qp_b = 24;
    }
}

pub(crate) fn resolve_base_dir(config_path: &Path) -> Option<PathBuf> {
    let dir = if let Some(parent) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::canonicalize(parent)
            .map(|p| PathBuf::from(clean_windows_path_string(&p)))
            .unwrap_or_else(|_| parent.to_path_buf())
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd
    } else if let Ok(exe) = std::env::current_exe() {
        exe.parent()?.to_path_buf()
    } else {
        return None;
    };

    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("profiles"))
        && let Some(app_root) = dir.parent()
    {
        return Some(app_root.to_path_buf());
    }
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_clamps_zero_values_to_one() {
        let dir = std::env::temp_dir().join(format!("rec_cfg_zero_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("rec.toml");
        fs::write(
            &cfg_path,
            "[capture]\nframerate = 0\n[video]\ngop = 0\n[stream]\ngop = 0\n[output]\nreplay_segment_seconds = 0\nreplay_buffer_seconds = 0\n",
        )
        .unwrap();
        let cfg = Config::load(&cfg_path).unwrap();
        assert_eq!(cfg.capture.framerate, 1);
        assert_eq!(cfg.video.gop, 1);
        assert_eq!(cfg.stream.gop, 1);
        assert_eq!(cfg.output.replay_segment_seconds, 1);
        assert_eq!(cfg.output.replay_buffer_seconds, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_clamps_post_clip_seconds_to_thirty() {
        let dir = std::env::temp_dir().join(format!("rec_cfg_post_clip_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("rec.toml");
        fs::write(&cfg_path, "[output]\npost_clip_seconds = 120\n").unwrap();
        let cfg = Config::load(&cfg_path).unwrap();
        assert_eq!(cfg.output.post_clip_seconds, 30);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ui_config_handles_missing_invalid_and_roundtrip() {
        // Missing [ui] uses clean defaults.
        let cfg: Config = toml::from_str("[capture]\nframerate = 60\n").unwrap();
        assert!(!cfg.ui.nav_expanded);
        assert!(!cfg.ui.log_open);
        assert!((cfg.ui.scale - 1.0).abs() < 1e-6);
        assert!(cfg.ui.show_sparklines);
        assert!(cfg.ui.confirm_delete);

        // Legacy ui.mode fields ("classic", "material", or unknown) deserialize cleanly and are ignored.
        let cfg_classic: Config =
            toml::from_str("[ui]\nmode = \"classic\"\nnav_expanded = true\n").unwrap();
        assert!(cfg_classic.ui.nav_expanded);
        let cfg_material: Config = toml::from_str("[ui]\nmode = \"material\"\n").unwrap();
        assert!(!cfg_material.ui.nav_expanded);
        let ui_toml = toml::to_string_pretty(&cfg_classic.ui).unwrap();
        assert!(
            !ui_toml
                .lines()
                .any(|l| l.trim_start().starts_with("mode ="))
        );
        let ser = toml::to_string_pretty(&cfg_classic).unwrap();
        let parsed: Config = toml::from_str(&ser).unwrap();
        assert!(parsed.ui.nav_expanded);

        // Unknown ui.accent falls back safely to Crimson.
        let cfg_accent: Config = toml::from_str("[ui]\naccent = \"neonpink\"\n").unwrap();
        assert_eq!(cfg_accent.ui.accent, UiAccent::Crimson);

        // ui.scale serializes cleanly without f32 drift.
        let mut cfg_scale = Config::default();
        cfg_scale.ui.scale = 0.9f32;
        let scale_toml = toml::to_string_pretty(&cfg_scale).unwrap();
        assert!(scale_toml.contains("scale = 0.9\n") || scale_toml.contains("scale = 0.9\r\n"));

        // Switching preset to stream resets AV1 QPs (> 51) to sensible H.264 defaults.
        let mut cfg_stream = Config::default();
        assert!(cfg_stream.video.qp_i > 51);
        cfg_stream.apply_preset("stream");
        assert_eq!(
            (
                cfg_stream.video.qp_i,
                cfg_stream.video.qp_p,
                cfg_stream.video.qp_b
            ),
            (20, 22, 24)
        );
    }

    #[test]
    fn resolve_base_dir_anchors_profiles_to_app_root() {
        let dir = std::env::temp_dir().join(format!("rec_prof_base_{}", std::process::id()));
        let profiles = dir.join("profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles).unwrap();
        let custom = profiles.join("custom.toml");
        fs::write(&custom, "[capture]\nframerate = 60\n").unwrap();

        let cfg = Config::load(&custom).unwrap();
        let rec_dir = cfg.resolve_dir(&cfg.output.record_dir);
        assert_eq!(
            rec_dir,
            PathBuf::from(clean_windows_path_string(&fs::canonicalize(&dir).unwrap()))
                .join("recordings")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_sanitizes_nan_inf_and_out_of_range_floats() {
        let dir = std::env::temp_dir().join(format!("rec_float_san_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(
            &path,
            "[audio]\ndesktop_gain_db = nan\nmic_gain_db = 99.0\nmic_gate_db = -inf\n\n[output]\nmax_storage_gb = -5.0\n",
        )
        .unwrap();

        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.audio.desktop_gain_db, 0.0);
        assert_eq!(cfg.audio.mic_gain_db, 20.0);
        assert_eq!(cfg.audio.mic_gate_db, -80.0);
        assert_eq!(cfg.output.max_storage_gb, 0.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_clamps_video_qps_b_frames_and_mic_aec() {
        let dir = std::env::temp_dir().join(format!("rec_vid_san_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let h264 = dir.join("h264.toml");
        fs::write(
            &h264,
            "[video]\ncodec = \"h264_amf\"\nqp_i = 90\nqp_p = 95\nqp_b = 100\nb_frames = 9\n[audio]\ndesktop_loopback = false\nmic_aec = true\n",
        )
        .unwrap();
        let c1 = Config::load(&h264).unwrap();
        assert_eq!((c1.video.qp_i, c1.video.qp_p, c1.video.qp_b), (20, 22, 24));
        assert_eq!(c1.video.b_frames, 3);
        assert!(!c1.audio.mic_aec);

        let av1 = dir.join("av1.toml");
        fs::write(
            &av1,
            "[video]\ncodec = \"av1_amf\"\nqp_i = 400\nqp_p = 300\nqp_b = 260\n",
        )
        .unwrap();
        let c2 = Config::load(&av1).unwrap();
        assert_eq!(
            (c2.video.qp_i, c2.video.qp_p, c2.video.qp_b),
            (255, 255, 255)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_base_dir_handles_profiles_case_insensitively() {
        let dir = std::env::temp_dir().join(format!("rec_prof_case_{}", std::process::id()));
        let profiles = dir.join("Profiles");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&profiles).unwrap();
        let custom = profiles.join("custom.toml");
        fs::write(&custom, "[capture]\nframerate = 60\n").unwrap();

        let base = resolve_base_dir(&custom).unwrap();
        assert_eq!(
            base,
            PathBuf::from(clean_windows_path_string(&fs::canonicalize(&dir).unwrap()))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_restores_blank_output_dirs_to_defaults() {
        let dir = std::env::temp_dir().join(format!("rec_blank_dirs_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(
            &path,
            "[output]\nrecord_dir = \"\"\nreplay_dir = \"   \"\nclip_dir = \"\\t\"\nscreenshot_dir = \"\"\n",
        )
        .unwrap();

        let cfg = Config::load(&path).unwrap();
        let def = OutputConfig::default();
        assert_eq!(cfg.output.record_dir, def.record_dir);
        assert_eq!(cfg.output.replay_dir, def.replay_dir);
        assert_eq!(cfg.output.clip_dir, def.clip_dir);
        assert_eq!(cfg.output.screenshot_dir, def.screenshot_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_dir_guards_blank_and_whitespace_paths() {
        let cfg = Config {
            base_dir: Some(PathBuf::from(r"D:\AppRoot")),
            ..Default::default()
        };
        assert_eq!(
            cfg.resolve_output_dir("", "recordings"),
            PathBuf::from(r"D:\AppRoot").join("recordings")
        );
        assert_eq!(
            cfg.resolve_output_dir("   \t ", "clips"),
            PathBuf::from(r"D:\AppRoot").join("clips")
        );
        assert_eq!(
            cfg.resolve_output_dir("  custom_shots  ", "screenshots"),
            PathBuf::from(r"D:\AppRoot").join("custom_shots")
        );
    }

    #[test]
    fn parse_resolution_and_profile_rules_roundtrip() {
        assert_eq!(parse_resolution(""), None);
        assert_eq!(parse_resolution("1280x720"), Some((1280, 720)));
        assert_eq!(parse_resolution("1920X1080"), Some((1920, 1080)));
        assert_eq!(parse_resolution("1281x720"), None);
        assert_eq!(parse_resolution("bad"), None);

        let raw = r#"
[stream]
output_resolution = "1664x936"
output_fps = 5

[[capture.profile_rules]]
exe = "cs2.exe"
profile = "cs2"
auto_replay = true
"#;
        let dir = std::env::temp_dir().join(format!("rec_p1_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(&path, raw).unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.stream.output_resolution, "1664x936");
        assert_eq!(cfg.stream.output_fps, 15);
        assert_eq!(cfg.capture.profile_rules.len(), 1);
        assert_eq!(cfg.capture.profile_rules[0].exe, "cs2.exe");
        assert!(cfg.capture.profile_rules[0].auto_replay);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_audio_mode_roundtrips_and_defaults_to_all_desktop() {
        let def = AudioConfig::default();
        assert_eq!(def.desktop_mode, DesktopAudioMode::AllDesktop);
        assert!(def.desktop_target_exe.is_empty());

        let raw = r#"
[audio]
enabled = true
desktop_loopback = true
desktop_mode = "include_process"
desktop_target_exe = "cs2.exe"
"#;
        let dir = std::env::temp_dir().join(format!("rec_p3_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(&path, raw).unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.audio.desktop_mode, DesktopAudioMode::IncludeProcess);
        assert_eq!(cfg.audio.desktop_target_exe, "cs2.exe");

        let ser = toml::to_string_pretty(&cfg).unwrap();
        assert!(ser.contains("desktop_mode = \"include_process\""));
        assert!(ser.contains("desktop_target_exe = \"cs2.exe\""));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_valid_rtmp_url_accepts_valid_and_rejects_empty_or_wrong_scheme() {
        assert!(!is_valid_rtmp_url(""));
        assert!(!is_valid_rtmp_url("   "));
        assert!(!is_valid_rtmp_url("rtmp://"));
        assert!(!is_valid_rtmp_url("rtmps:///app"));
        assert!(!is_valid_rtmp_url("http://example.com"));
        assert!(!is_valid_rtmp_url("rtmp://bad host/app"));
        assert!(!is_valid_rtmp_url("rtmp://a.twitch.tv/my app"));
        assert!(is_valid_rtmp_url("rtmp://a.twitch.tv/app/"));
        assert!(is_valid_rtmp_url("RTMPS://live.example/app"));
    }

    #[test]
    fn hdr_tonemap_and_hdr_passthrough_are_mutually_exclusive_on_load() {
        let raw = r#"
[capture]
hdr_tonemap = true
hdr_passthrough = true
"#;
        let dir = std::env::temp_dir().join(format!("rec_hdr_excl_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(&path, raw).unwrap();
        let cfg = Config::load(&path).unwrap();
        assert!(cfg.capture.hdr_tonemap);
        assert!(!cfg.capture.hdr_passthrough);

        let raw_pass = r#"
[capture]
hdr_tonemap = false
hdr_passthrough = true
"#;
        fs::write(&path, raw_pass).unwrap();
        let cfg_pass = Config::load(&path).unwrap();
        assert!(!cfg_pass.capture.hdr_tonemap);
        assert!(cfg_pass.capture.hdr_passthrough);
        assert_eq!(cfg_pass.capture.hdr_backend, "zscale");

        let raw_lp = r#"
[capture]
hdr_backend = " LibPlacebo "
"#;
        fs::write(&path, raw_lp).unwrap();
        let cfg_lp = Config::load(&path).unwrap();
        assert_eq!(cfg_lp.capture.hdr_backend, "libplacebo");

        let raw_bad = r#"
[capture]
hdr_backend = "unknown_backend"
"#;
        fs::write(&path, raw_bad).unwrap();
        let cfg_bad = Config::load(&path).unwrap();
        assert_eq!(cfg_bad.capture.hdr_backend, "zscale");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_config_defaults_and_sanitizes_low_disk_and_auto_copy() {
        let def = Config::default();
        assert!(!def.output.auto_copy_compressed);
        assert_eq!(def.output.low_disk_warning_gb, 5.0);
        assert!(def.hotkeys.toggle_replay.is_empty());

        let dir = std::env::temp_dir().join(format!("rec_out_san_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(
            &path,
            "[output]\nlow_disk_warning_gb = nan\nauto_copy_compressed = true\n",
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert!(cfg.output.auto_copy_compressed);
        assert_eq!(cfg.output.low_disk_warning_gb, 5.0);

        fs::write(&path, "[output]\nlow_disk_warning_gb = -3.0\n").unwrap();
        let cfg_neg = Config::load(&path).unwrap();
        assert_eq!(cfg_neg.output.low_disk_warning_gb, 0.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_bitrate_mbps_rejects_internal_whitespace() {
        assert_eq!(parse_bitrate_mbps("6M"), Some(6.0));
        assert_eq!(parse_bitrate_mbps(" 6M "), Some(6.0));
        assert!((parse_bitrate_mbps("128k").unwrap() - 0.128).abs() < 1e-9);
        assert_eq!(parse_bitrate_mbps("6 M"), None);
        assert_eq!(parse_bitrate_mbps("128 k"), None);
        assert_eq!(parse_bitrate_mbps(" 10 M "), None);
        assert_eq!(parse_bitrate_mbps("6\tM"), None);
    }

    #[test]
    fn config_save_is_atomic_and_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("rec_atomic_save_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");

        let mut cfg = Config::default();
        cfg.capture.framerate = 90;
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap().capture.framerate, 90);

        cfg.capture.framerate = 144;
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap().capture.framerate, 144);

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mic_key_mode_deserializes_aliases_and_unknown_safely() {
        #[derive(Deserialize)]
        struct Wrap {
            mode: MicKeyMode,
        }

        for (raw, expected) in [
            ("ptt", MicKeyMode::PushToTalk),
            ("PushToTalk", MicKeyMode::PushToTalk),
            ("push_to_talk", MicKeyMode::PushToTalk),
            ("ptm", MicKeyMode::PushToMute),
            ("PushToMute", MicKeyMode::PushToMute),
            ("push_to_mute", MicKeyMode::PushToMute),
            ("toggle", MicKeyMode::Toggle),
            ("  Toggle  ", MicKeyMode::Toggle),
            ("unknown_value", MicKeyMode::Toggle),
        ] {
            let parsed: Wrap = toml::from_str(&format!("mode = \"{raw}\"")).unwrap();
            assert_eq!(parsed.mode, expected, "raw={raw}");
        }
    }

    #[test]
    fn load_restores_blank_codec_and_bitrate_fields_to_defaults() {
        let dir = std::env::temp_dir().join(format!("rec_blank_fields_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(
            &path,
            r#"
[video]
codec = "  "
rate_control = ""
bitrate = ""
max_bitrate = ""
bufsize = ""

[audio]
bitrate = " "

[stream]
codec = ""
"#,
        )
        .unwrap();

        let cfg = Config::load(&path).unwrap();
        let def_v = VideoConfig::default();
        let def_a = AudioConfig::default();
        let def_s = StreamConfig::default();
        assert_eq!(cfg.video.codec, def_v.codec);
        assert_eq!(cfg.video.rate_control, def_v.rate_control);
        assert_eq!(cfg.video.bitrate, def_v.bitrate);
        assert_eq!(cfg.video.max_bitrate, def_v.max_bitrate);
        assert_eq!(cfg.video.bufsize, cfg.video.max_bitrate);
        assert_eq!(cfg.audio.bitrate, def_a.bitrate);
        assert_eq!(cfg.stream.codec, def_s.codec);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_sanitizes_capture_mode_aq_modes_and_pa_taq_mode() {
        let dir = std::env::temp_dir().join(format!("rec_sanitize_modes_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        let def_c = CaptureConfig::default();
        let def_v = VideoConfig::default();

        fs::write(
            &path,
            r#"
[capture]
capture_mode = "  "

[video]
aq_mode = " "
pa_paq_mode = ""
pa_taq_mode = 9
"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.capture.capture_mode, def_c.capture_mode);
        assert_eq!(cfg.video.aq_mode, def_v.aq_mode);
        assert_eq!(cfg.video.pa_paq_mode, def_v.pa_paq_mode);
        assert_eq!(cfg.video.pa_taq_mode, 2);

        for bad_mode in [
            "keep_framerate:foo",
            "keep_framerate,scale=1:1",
            "keep_framerate;null",
            "keep_framerate[0]",
            "keep_framerate]0",
            "keep framerate",
        ] {
            fs::write(
                &path,
                format!(
                    r#"
[capture]
capture_mode = "{bad_mode}"
"#
                ),
            )
            .unwrap();
            let cfg = Config::load(&path).unwrap();
            assert_eq!(
                cfg.capture.capture_mode, def_c.capture_mode,
                "bad_mode={bad_mode}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_trims_padded_strings_and_preserves_av1_qps() {
        let dir = std::env::temp_dir().join(format!("rec_trim_padded_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.toml");
        fs::write(
            &path,
            r#"
[capture]
mode = " window "

[video]
codec = " av1_amf "
rate_control = " cqp "
bitrate = " 6M "
max_bitrate = " 8M "
bufsize = "   "
aq_mode = " none "
pa_paq_mode = " caq "
qp_i = 120
qp_p = 130
qp_b = 140

[audio]
bitrate = " 192k "

[stream]
codec = " h264_amf "
bitrate = " 6M "
max_bitrate = " 6M "
bufsize = ""
audio_bitrate = " 128k "
"#,
        )
        .unwrap();

        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.capture.mode, "window");
        assert_eq!(cfg.video.codec, "av1_amf");
        assert_eq!(cfg.video.rate_control, "cqp");
        assert_eq!(cfg.video.bitrate, "6M");
        assert_eq!(cfg.video.max_bitrate, "8M");
        assert_eq!(cfg.video.bufsize, "8M");
        assert_eq!(cfg.video.aq_mode, "none");
        assert_eq!(cfg.video.pa_paq_mode, "caq");
        assert_eq!(cfg.video.qp_i, 120);
        assert_eq!(cfg.video.qp_p, 130);
        assert_eq!(cfg.video.qp_b, 140);
        assert_eq!(cfg.audio.bitrate, "192k");
        assert_eq!(cfg.stream.codec, "h264_amf");
        assert_eq!(cfg.stream.bitrate, "6M");
        assert_eq!(cfg.stream.max_bitrate, "6M");
        assert_eq!(cfg.stream.bufsize, "6M");
        assert_eq!(cfg.stream.audio_bitrate, "128k");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redact_secret_handles_whitespace_padded_secret() {
        assert_eq!(
            redact_secret("rtmp://a.twitch.tv/app/live_123456", "  live_123456  "),
            "rtmp://a.twitch.tv/app/***"
        );
        assert_eq!(
            redact_secret("rtmp://a.twitch.tv/app/live_123456", "   "),
            "rtmp://a.twitch.tv/app/live_123456"
        );
    }

    #[test]
    fn load_clears_preencode_and_preanalysis_for_incompatible_modes() {
        let dir = std::env::temp_dir().join(format!(
            "rec_cfg_preanalysis_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cqp_path = dir.join("cqp.toml");
        fs::write(
            &cqp_path,
            "[video]\ncodec = \"av1_amf\"\nrate_control = \"cqp\"\npreencode = true\npreanalysis = true\n",
        )
        .unwrap();
        let cqp_cfg = Config::load(&cqp_path).unwrap();
        assert!(!cqp_cfg.video.preencode);
        assert!(!cqp_cfg.video.preanalysis);

        for codec in ["h264_amf", "hevc_amf"] {
            let path = dir.join(format!("{codec}.toml"));
            fs::write(
                &path,
                format!(
                    "[video]\ncodec = \"{codec}\"\nrate_control = \"vbr_peak\"\npreencode = true\npreanalysis = true\n"
                ),
            )
            .unwrap();
            let cfg = Config::load(&path).unwrap();
            assert!(cfg.video.preencode);
            assert!(cfg.video.preanalysis);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preset_toml_roundtrip_redacts_secret_and_normalizes_values() {
        let mut cfg = Config::default();
        cfg.stream.key = "live_super_secret_123".into();
        cfg.capture.hdr_backend = "libplacebo".into();

        let exported = cfg.to_shareable_toml().unwrap();
        assert!(!exported.contains("live_super_secret_123"));
        assert!(exported.contains("libplacebo"));

        let prompt = cfg.ai_preset_prompt();
        assert!(prompt.contains("libplacebo"));
        assert!(prompt.contains("Return ONLY valid TOML"));
        assert!(!prompt.contains("live_super_secret_123"));

        let raw = r#"
[capture]
hdr_backend = "LIBPLACEBO"
hdr_tonemap = true
hdr_passthrough = true

[video]
codec = "hevc_amf"
rate_control = "cqp"
qp_i = 99
"#;
        let parsed = Config::parse_preset_toml(raw).unwrap();
        assert_eq!(parsed.capture.hdr_backend, "libplacebo");
        assert!(parsed.capture.hdr_tonemap);
        assert!(!parsed.capture.hdr_passthrough);
        assert_eq!(parsed.video.codec, "hevc_amf");
        assert!(parsed.video.qp_i <= 51);

        assert!(Config::parse_preset_toml("").is_err());
        assert!(Config::parse_preset_toml("not valid [toml").is_err());

        let fenced = format!("```toml\n{raw}\n```");
        let parsed_fenced = Config::parse_preset_toml(&fenced).unwrap();
        assert_eq!(parsed_fenced.capture.hdr_backend, "libplacebo");
        assert_eq!(parsed_fenced.video.codec, "hevc_amf");
    }
}
