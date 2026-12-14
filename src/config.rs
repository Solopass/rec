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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub capture: CaptureConfig,
    pub video: VideoConfig,
    pub audio: AudioConfig,
    pub output: OutputConfig,
    pub stream: StreamConfig,
    pub hotkeys: HotkeysConfig,
    #[serde(skip)]
    pub base_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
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
    pub watch_exes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AudioConfig {
    pub enabled: bool,
    pub desktop_loopback: bool,
    pub desktop_device: String,
    pub desktop_gain_db: f32,
    pub separate_tracks: bool,
    pub mix_limiter: bool,
    pub device: String,
    pub bitrate: String,
    pub mic_denoise: bool,
    pub mic_speaker_gate: bool,
    pub mic_muted: bool,
    pub mic_gain_db: f32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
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
}

#[derive(Debug, Clone, Deserialize, Serialize)]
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
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub start_stop: String,
    pub save_clip: String,
    pub screenshot: String,
    pub bookmark: String,
    pub mute_mic: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            capture: CaptureConfig::default(),
            video: VideoConfig::default(),
            audio: AudioConfig::default(),
            output: OutputConfig::default(),
            stream: StreamConfig::default(),
            hotkeys: HotkeysConfig::default(),
            base_dir: None,
        }
    }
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
            watch_exes: Vec::new(),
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
            desktop_gain_db: 0.0,
            separate_tracks: true,
            mix_limiter: true,
            device: String::new(),
            bitrate: "192k".into(),
            mic_denoise: false,
            mic_speaker_gate: false,
            mic_muted: false,
            mic_gain_db: 0.0,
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
        }
    }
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
        cfg.capture.framerate = cfg.capture.framerate.max(1);
        cfg.video.gop = cfg.video.gop.max(1);
        cfg.stream.gop = cfg.stream.gop.max(1);
        cfg.output.replay_segment_seconds = cfg.output.replay_segment_seconds.max(1);
        cfg.output.replay_buffer_seconds = cfg.output.replay_buffer_seconds.max(1);
        cfg.base_dir = base_dir;
        Ok(cfg)
    }

    /// Resolve a configured directory path (relative paths are anchored to the config file's directory).
    pub fn resolve_dir(&self, raw: &str) -> PathBuf {
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(base) = &self.base_dir {
            base.join(p)
        } else {
            p.to_path_buf()
        }
    }

    /// Save configuration to a TOML file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let body =
            toml::to_string_pretty(self).map_err(|e| format!("failed to serialize config: {e}"))?;
        fs::write(path, body).map_err(|e| format!("failed to write {}: {e}", path.display()))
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
    }
}

fn resolve_base_dir(config_path: &Path) -> Option<PathBuf> {
    if let Some(parent) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        return Some(
            fs::canonicalize(parent)
                .map(|p| PathBuf::from(clean_windows_path_string(&p)))
                .unwrap_or_else(|_| parent.to_path_buf()),
        );
    }
    if let Ok(cwd) = std::env::current_dir() {
        return Some(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return Some(parent.to_path_buf());
        }
    }
    None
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
}
