use crate::audio::{WasapiPipe, WasapiRole};
use crate::config::{CaptureConfig, Config, VideoConfig};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct ProgressStats {
    pub frames: u64,
    pub fps: f64,
    pub bitrate_kbps: f64,
    pub total_bytes: u64,
    pub out_time_ms: u64,
    pub drop_frames: u64,
    pub dup_frames: u64,
    pub speed: f64,
}

/// Apply one `key=value` line from FFmpeg `-progress pipe:1`, returning `true` when a progress block ends.
pub(crate) fn apply_progress_kv(current: &mut ProgressStats, key: &str, val: &str) -> bool {
    match key.trim() {
        "frame" => {
            if let Ok(v) = val.trim().parse::<u64>() {
                current.frames = v;
            }
        }
        "fps" => {
            if let Ok(v) = val.trim().parse::<f64>()
                && v.is_finite()
                && v >= 0.0
            {
                current.fps = v;
            }
        }
        "total_size" => {
            if let Ok(v) = val.trim().parse::<u64>() {
                current.total_bytes = v;
            }
        }
        "out_time_us" => {
            if let Ok(v) = val.trim().parse::<u64>() {
                current.out_time_ms = v / 1000;
            }
        }
        "bitrate" => {
            let cleaned = val.trim().trim_end_matches("kbits/s").trim();
            if let Ok(v) = cleaned.parse::<f64>()
                && v.is_finite()
                && v >= 0.0
            {
                current.bitrate_kbps = v;
            }
        }
        "drop_frames" => {
            if let Ok(v) = val.trim().parse::<u64>() {
                current.drop_frames = v;
            }
        }
        "dup_frames" => {
            if let Ok(v) = val.trim().parse::<u64>() {
                current.dup_frames = v;
            }
        }
        "speed" => {
            let cleaned = val.trim().trim_end_matches(['x', 'X']).trim();
            if let Ok(v) = cleaned.parse::<f64>()
                && v.is_finite()
                && v >= 0.0
            {
                current.speed = v;
            }
        }
        "progress" => return true,
        _ => {}
    }
    false
}

impl ProgressStats {
    /// Format a compact single-line status string.
    pub fn format_line(&self, label: &str) -> String {
        let secs = self.out_time_ms / 1000;
        let mins = secs / 60;
        let rem_secs = secs % 60;
        let mb = self.total_bytes as f64 / (1024.0 * 1024.0);
        let mbps = self.bitrate_kbps / 1000.0;
        format!(
            "[{label} {mins:02}:{rem_secs:02}] {:>5.1} fps | {:>5.1} Mbps | {:>6.1} MB",
            self.fps, mbps, mb
        )
    }
}

#[derive(Debug, Clone)]
pub enum RunMode {
    Record {
        output_path: PathBuf,
    },
    Replay {
        segment_pattern: PathBuf,
        segment_seconds: u32,
        wrap_count: u32,
    },
    Stream {
        rtmp_target: String,
    },
}

/// Create a `Command` for `ffmpeg` with `CREATE_NO_WINDOW` on Windows.
pub fn ffmpeg_command() -> Command {
    tool_command("ffmpeg")
}

fn tool_command(bin: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

fn has_ffmpeg_capability(list_output: &str, name: &str) -> bool {
    list_output
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}

/// Return any required capture/encoder capabilities missing from
/// `ffmpeg -hide_banner -filters` and `ffmpeg -hide_banner -encoders`.
pub(crate) fn missing_ffmpeg_capabilities(
    filters_out: &str,
    encoders_out: &str,
) -> Vec<&'static str> {
    let mut missing = Vec::new();
    for filter in ["vsrc_amf", "gfxcapture"] {
        if !has_ffmpeg_capability(filters_out, filter) {
            missing.push(filter);
        }
    }
    if !has_ffmpeg_capability(encoders_out, "av1_amf") {
        missing.push("av1_amf");
    }
    missing
}

/// Verify that `ffmpeg` and `ffprobe` are executable from `PATH` and that
/// FFmpeg is built with `vsrc_amf`, `gfxcapture`, and `av1_amf`.
pub fn check_ffmpeg_tools() -> Result<(), String> {
    let mut missing = Vec::new();
    for bin in ["ffmpeg", "ffprobe"] {
        match tool_command(bin).arg("-version").output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => missing.push(format!("{bin} exited with {}", out.status)),
            Err(e) => missing.push(format!("{bin} not found on PATH ({e})")),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "{} — install an AMF-enabled FFmpeg build (e.g. `winget install Gyan.FFmpeg` or run `scripts/setup-ffmpeg.ps1`) and restart rec",
            missing.join("; ")
        ));
    }

    let filters_out = tool_command("ffmpeg")
        .args(["-hide_banner", "-filters"])
        .output()
        .map_err(|e| format!("failed to query ffmpeg -filters: {e}"))?;
    if !filters_out.status.success() {
        return Err(format!(
            "ffmpeg -filters exited with {}",
            filters_out.status
        ));
    }

    let encoders_out = tool_command("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .map_err(|e| format!("failed to query ffmpeg -encoders: {e}"))?;
    if !encoders_out.status.success() {
        return Err(format!(
            "ffmpeg -encoders exited with {}",
            encoders_out.status
        ));
    }

    let filters_txt = String::from_utf8_lossy(&filters_out.stdout);
    let encoders_txt = String::from_utf8_lossy(&encoders_out.stdout);
    let cap_missing = missing_ffmpeg_capabilities(&filters_txt, &encoders_txt);
    if !cap_missing.is_empty() {
        return Err(format!(
            "FFmpeg is missing required AMD/capture capabilities: {} — install an AMF-enabled FFmpeg build (e.g. `winget install Gyan.FFmpeg` or run `scripts/setup-ffmpeg.ps1`) and restart rec",
            cap_missing.join(", ")
        ));
    }

    Ok(())
}

pub struct FfmpegProcess {
    child: Child,
    stats: Arc<Mutex<ProgressStats>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stdout_handle: Option<thread::JoinHandle<()>>,
    stderr_handle: Option<thread::JoinHandle<()>>,
    desktop_pipe: Option<WasapiPipe>,
    mic_pipe: Option<WasapiPipe>,
}

pub(crate) fn mic_device_target(dev: &str) -> Option<Option<String>> {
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

impl FfmpegProcess {
    /// Spawn ffmpeg for the given mode and config.
    pub fn spawn(cfg: &Config, mode: RunMode) -> io::Result<Self> {
        Self::spawn_with_active_rule(cfg, mode, None)
    }

    /// Spawn ffmpeg with an optional active auto-profile executable for `@rule` loopback targeting.
    pub fn spawn_with_active_rule(
        cfg: &Config,
        mode: RunMode,
        active_rule_exe: Option<&str>,
    ) -> io::Result<Self> {
        validate_capture_config(&cfg.capture)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

        let has_desktop = cfg.audio.enabled && cfg.audio.desktop_loopback;
        let mic_target = if cfg.audio.enabled {
            mic_device_target(&cfg.audio.device)
        } else {
            None
        };
        let aec_ref = if has_desktop && mic_target.is_some() && cfg.audio.mic_aec {
            Some(crate::aec::AecReference::new())
        } else {
            None
        };

        let session_start = Instant::now();
        let desktop_pipe = if has_desktop {
            let (role, warn) =
                crate::audio::desktop_loopback_role_for(&cfg.audio, &cfg.capture, active_rule_exe);
            let pipe = WasapiPipe::start_role_with_epoch(role, aec_ref.clone(), session_start)
                .map_err(io::Error::other)?;
            if let Some(msg) = warn {
                pipe.set_initial_warning(msg.to_string());
            }
            Some(pipe)
        } else {
            None
        };

        let mic_pipe = if let Some(device_name) = mic_target {
            Some(
                WasapiPipe::start_role_with_epoch(
                    WasapiRole::Microphone {
                        device_name,
                        mono: cfg.audio.mic_mono,
                        muted: cfg.audio.mic_muted,
                        gain_db: cfg.audio.mic_gain_db,
                        gate_db: cfg.audio.mic_gate_db,
                    },
                    aec_ref,
                    session_start,
                )
                .map_err(io::Error::other)?,
            )
        } else {
            None
        };

        let desk_url = desktop_pipe.as_ref().map(|p| p.input_url.as_str());
        let mic_url = mic_pipe.as_ref().map(|p| p.input_url.as_str());
        let monitors = crate::windows_enum::list_monitors();
        let monitor_hdr_active =
            crate::windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
        let mut args =
            build_args_with_pipe_and_hdr(cfg, &mode, desk_url, mic_url, monitor_hdr_active);
        // Emit machine-readable progress to stdout while keeping stderr quiet unless it errors.
        args.splice(
            2..2,
            [
                "-nostats".to_string(),
                "-progress".to_string(),
                "pipe:1".to_string(),
            ],
        );

        let mut child = ffmpeg_command()
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stats = Arc::new(Mutex::new(ProgressStats::default()));
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(32)));

        let stdout_handle = child.stdout.take().map(|stdout| {
            let stats_ref = Arc::clone(&stats);
            thread::spawn(move || {
                let reader = BufReader::new(stdout);
                let mut current = ProgressStats::default();
                for line in reader.lines().map_while(Result::ok) {
                    if let Some((k, v)) = line.split_once('=')
                        && apply_progress_kv(&mut current, k, v)
                        && let Ok(mut guard) = stats_ref.lock()
                    {
                        *guard = current.clone();
                    }
                }
            })
        });

        let stderr_handle = child.stderr.take().map(|stderr| {
            let tail_ref = Arc::clone(&stderr_tail);
            thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    if let Ok(mut guard) = tail_ref.lock() {
                        if guard.len() >= 25 {
                            guard.pop_front();
                        }
                        guard.push_back(line);
                    }
                }
            })
        });

        Ok(Self {
            child,
            stats,
            stderr_tail,
            stdout_handle,
            stderr_handle,
            desktop_pipe,
            mic_pipe,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test_exited() -> Self {
        Self::for_test_exited_with_code(0)
    }

    #[cfg(test)]
    pub(crate) fn for_test_exited_with_code(code: i32) -> Self {
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit", &code.to_string()])
                .spawn()
                .expect("spawn cmd /C exit")
        } else if code == 0 {
            std::process::Command::new("true")
                .spawn()
                .expect("spawn true")
        } else {
            std::process::Command::new("false")
                .spawn()
                .expect("spawn false")
        };
        let _ = child.wait();
        Self {
            child,
            stats: Arc::new(Mutex::new(ProgressStats::default())),
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stdout_handle: None,
            stderr_handle: None,
            desktop_pipe: None,
            mic_pipe: None,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn audio_peak_db(&self) -> Option<f32> {
        self.desktop_pipe.as_ref().map(|p| p.take_peak_db())
    }

    pub fn mic_peak_db(&self) -> Option<f32> {
        self.mic_pipe.as_ref().map(|p| p.take_peak_db())
    }

    pub fn set_mic_muted(&self, muted: bool) {
        if let Some(p) = &self.mic_pipe {
            p.set_muted(muted);
        }
    }

    pub fn is_mic_muted(&self) -> bool {
        self.mic_pipe.as_ref().is_some_and(|p| p.is_muted())
    }

    pub fn set_mic_gain_db(&self, db: f32) {
        if let Some(p) = &self.mic_pipe {
            p.set_gain_db(db);
        }
    }

    pub fn set_mic_gate_db(&self, db: f32) {
        if let Some(p) = &self.mic_pipe {
            p.set_gate_db(db);
        }
    }

    pub fn set_desktop_gain_db(&self, db: f32) {
        if let Some(p) = &self.desktop_pipe {
            p.set_gain_db(db);
        }
    }

    pub fn take_audio_error(&self) -> Option<String> {
        let mut errs = Vec::new();
        if let Some(e) = self.desktop_pipe.as_ref().and_then(|p| p.take_error()) {
            errs.push(format!("Desktop: {e}"));
        }
        if let Some(e) = self.mic_pipe.as_ref().and_then(|p| p.take_error()) {
            errs.push(format!("Mic: {e}"));
        }
        if errs.is_empty() {
            None
        } else {
            Some(errs.join(" | "))
        }
    }

    pub fn audio_stats(&self) -> crate::audio::AudioPipeStats {
        let mut out = crate::audio::AudioPipeStats::default();
        if let Some(p) = &self.desktop_pipe {
            let s = p.stats();
            out.silence_frames = out.silence_frames.saturating_add(s.silence_frames);
            out.write_retries = out.write_retries.saturating_add(s.write_retries);
            out.reconnects = out.reconnects.saturating_add(s.reconnects);
        }
        if let Some(p) = &self.mic_pipe {
            let s = p.stats();
            out.silence_frames = out.silence_frames.saturating_add(s.silence_frames);
            out.write_retries = out.write_retries.saturating_add(s.write_retries);
            out.reconnects = out.reconnects.saturating_add(s.reconnects);
        }
        out
    }

    pub fn stats(&self) -> ProgressStats {
        self.stats.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn join_io(&mut self) {
        if let Some(h) = self.stdout_handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_handle.take() {
            let _ = h.join();
        }
    }

    /// Check if the child has exited without blocking.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let res = self.child.try_wait()?;
        if res.is_some() {
            if let Some(p) = &self.desktop_pipe {
                p.request_stop();
            }
            if let Some(p) = &self.mic_pipe {
                p.request_stop();
            }
            self.join_io();
        }
        Ok(res)
    }

    /// Gracefully stop ffmpeg by sending 'q\n' to stdin, falling back to kill after timeout.
    ///
    /// Pipe threads are signaled immediately via `request_stop()` and joined only *after*
    /// FFmpeg exits (or is killed), preventing a stalled TCP audio writer from deadlocking `stop()`.
    pub fn stop(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        if let Some(p) = &self.desktop_pipe {
            p.request_stop();
        }
        if let Some(p) = &self.mic_pipe {
            p.request_stop();
        }
        if let Some(status) = self.child.try_wait()? {
            self.desktop_pipe.take();
            self.mic_pipe.take();
            self.join_io();
            return Ok(status);
        }

        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"q\n");
            let _ = stdin.flush();
        }

        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                break self.child.wait()?;
            }
            thread::sleep(Duration::from_millis(25));
        };
        // Join audio pipe threads and stdio readers only after FFmpeg has exited.
        self.desktop_pipe.take();
        self.mic_pipe.take();
        self.join_io();
        Ok(status)
    }
}

impl Drop for FfmpegProcess {
    fn drop(&mut self) {
        let _ = self.stop(Duration::from_secs(3));
    }
}

/// Build the complete ffmpeg CLI argument list for a given mode.
#[allow(dead_code)]
pub fn build_args(cfg: &Config, mode: &RunMode) -> Vec<String> {
    build_args_with_hdr(cfg, mode, false)
}

/// Build the complete ffmpeg CLI argument list for a given mode and monitor HDR state.
pub fn build_args_with_hdr(cfg: &Config, mode: &RunMode, monitor_hdr_active: bool) -> Vec<String> {
    let desk_pipe = if cfg.audio.enabled && cfg.audio.desktop_loopback {
        Some("tcp://127.0.0.1:<port>")
    } else {
        None
    };
    let mic_pipe = if cfg.audio.enabled && mic_device_target(&cfg.audio.device).is_some() {
        Some("tcp://127.0.0.1:<mic_port>")
    } else {
        None
    };
    build_args_with_pipe_and_hdr(cfg, mode, desk_pipe, mic_pipe, monitor_hdr_active)
}

#[allow(dead_code)]
pub fn build_args_with_pipe(
    cfg: &Config,
    mode: &RunMode,
    loopback_pipe: Option<&str>,
    mic_pipe: Option<&str>,
) -> Vec<String> {
    build_args_with_pipe_and_hdr(cfg, mode, loopback_pipe, mic_pipe, false)
}

pub fn build_args_with_pipe_and_hdr(
    cfg: &Config,
    mode: &RunMode,
    loopback_pipe: Option<&str>,
    mic_pipe: Option<&str>,
    monitor_hdr_active: bool,
) -> Vec<String> {
    let mut args = vec!["-y".to_string(), "-hide_banner".to_string()];

    let hdr_mode = resolve_capture_hdr_mode(cfg, mode, monitor_hdr_active);
    let stream_scale = if matches!(mode, RunMode::Stream { .. }) {
        crate::config::parse_resolution(&cfg.stream.output_resolution)
    } else {
        None
    };
    let active_codec = match mode {
        RunMode::Stream { .. } => cfg.stream.codec.trim(),
        _ => cfg.video.codec.trim(),
    };
    // vsrc_amf outputs `amf` frames that cannot be hwdownloaded or scaled by swscale/vpp_amf;
    // when stream downscaling is requested in SDR mode, fall back to gfxcapture + hwdownload.
    let force_gfxcapture = hdr_mode == CaptureHdrMode::Sdr && stream_scale.is_some();
    let filter = build_capture_filter_with_hdr(&cfg.capture, hdr_mode, force_gfxcapture);
    let has_loopback = cfg.audio.enabled && loopback_pipe.is_some();
    let has_mic = cfg.audio.enabled && mic_pipe.is_some();
    let has_audio = has_loopback || has_mic;
    let separate = has_loopback
        && has_mic
        && cfg.audio.separate_tracks
        && !matches!(mode, RunMode::Stream { .. });

    if let Some(pipe_path) = loopback_pipe.filter(|_| has_loopback) {
        args.extend([
            "-thread_queue_size".into(),
            "512".into(),
            "-f".into(),
            "f32le".into(),
            "-ar".into(),
            "48000".into(),
            "-ac".into(),
            "2".into(),
            "-i".into(),
            pipe_path.to_string(),
        ]);
    }

    if let Some(pipe_path) = mic_pipe.filter(|_| has_mic) {
        args.extend([
            "-thread_queue_size".into(),
            "512".into(),
            "-f".into(),
            "f32le".into(),
            "-ar".into(),
            "48000".into(),
            "-ac".into(),
            "2".into(),
            "-i".into(),
            pipe_path.to_string(),
        ]);
    }

    let mut video_filter = filter;
    let uses_gfxcapture = force_gfxcapture
        || cfg.capture.mode.trim().eq_ignore_ascii_case("window")
        || hdr_mode != CaptureHdrMode::Sdr
        || !cfg.capture.capture_cursor;
    if hdr_mode == CaptureHdrMode::Sdr {
        // vpp_amf fails on FFmpeg 9.0.1 with gfxcapture (AMFConverter-Init error 10) and
        // vsrc_amf (SubmitInput error 4). Pass GPU frames directly to av1_amf/hevc_amf, and
        // hwdownload to nv12 only when scaling or feeding gfxcapture into h264_amf.
        if let Some((w, h)) = stream_scale {
            video_filter = format!(
                "{video_filter},hwdownload,format=bgra,scale={w}:{h}:flags=lanczos,format=nv12"
            );
        } else if uses_gfxcapture && active_codec.eq_ignore_ascii_case("h264_amf") {
            video_filter = format!("{video_filter},hwdownload,format=bgra,format=nv12");
        }
    } else if let Some((w, h)) = stream_scale {
        video_filter = format!("{video_filter},scale={w}:{h}:flags=lanczos");
    }
    let mut filter_parts = vec![format!("{video_filter}[v]")];
    let mut desk_filters = Vec::new();
    if has_loopback && !(has_mic && !separate) {
        desk_filters.push("aresample=48000:async=1:first_pts=0".to_string());
    }

    let mut mic_filters = Vec::new();
    if cfg.audio.mic_denoise {
        mic_filters.push("afftdn=nf=-25".to_string());
    }
    if cfg.audio.mic_speaker_gate {
        mic_filters.push("agate=threshold=0.015:ratio=6:attack=10:release=200".to_string());
    }
    if has_mic && !(has_loopback && !separate) {
        mic_filters.push("aresample=48000:async=1:first_pts=0".to_string());
    }

    let has_desk_filters = !desk_filters.is_empty();
    let desk_map = if has_loopback && has_desk_filters && !(has_mic && !separate) {
        filter_parts.push(format!("[0:a]{}[desk]", desk_filters.join(",")));
        "[desk]"
    } else {
        "0:a"
    };

    let mic_input = if has_loopback { "1:a" } else { "0:a" };
    let (mic_filter_in, mic_map) = if has_mic && !mic_filters.is_empty() {
        filter_parts.push(format!("[{mic_input}]{}[mic]", mic_filters.join(",")));
        ("[mic]".to_string(), "[mic]")
    } else {
        (format!("[{mic_input}]"), mic_input)
    };

    if has_loopback && has_mic && !separate {
        let limiter = if cfg.audio.mix_limiter {
            ",alimiter=limit=0.95:level=false"
        } else {
            ""
        };
        let mut a0_chain = desk_filters;
        a0_chain.push("aresample=48000:async=1:first_pts=0".to_string());
        filter_parts.push(format!(
            "[0:a]{}[a0];{mic_filter_in}aresample=48000:async=1:first_pts=0[a1];[a0][a1]amix=inputs=2:duration=longest:dropout_transition=0:normalize=0{limiter}[a]",
            a0_chain.join(",")
        ));
    }

    args.push("-filter_complex".into());
    args.push(filter_parts.join(";"));

    args.push("-map".into());
    args.push("[v]".into());
    if separate {
        args.extend([
            "-map".into(),
            desk_map.into(),
            "-map".into(),
            mic_map.into(),
        ]);
    } else if has_loopback && has_mic {
        args.extend(["-map".into(), "[a]".into()]);
    } else if has_mic && !mic_filters.is_empty() {
        args.extend(["-map".into(), "[mic]".into()]);
    } else if has_loopback && has_desk_filters {
        args.extend(["-map".into(), "[desk]".into()]);
    } else if has_audio {
        args.extend(["-map".into(), "0:a".into()]);
    }

    let hw_input_frames = !video_filter.contains("hwdownload");
    match mode {
        RunMode::Record { output_path } => {
            append_video_args(&mut args, &cfg.video, cfg.video.gop, hw_input_frames);
            if hdr_mode == CaptureHdrMode::Passthrough10Bit {
                append_hdr_passthrough_args(&mut args);
            } else {
                append_sdr_color_args(&mut args);
            }
            if has_audio {
                append_audio_args(&mut args, &cfg.audio.bitrate, None);
                if separate {
                    args.extend([
                        "-metadata:s:a:0".into(),
                        "title=Desktop".into(),
                        "-metadata:s:a:1".into(),
                        "title=Mic".into(),
                    ]);
                }
            }
            args.push("-f".into());
            args.push("matroska".into());
            args.push(output_path.to_string_lossy().into_owned());
        }
        RunMode::Replay {
            segment_pattern,
            segment_seconds,
            wrap_count,
        } => {
            // Align GOP to a divisor of segment_seconds (1s for odd, 2s for even).
            let gop_secs = if *segment_seconds > 0 && *segment_seconds % 2 == 0 {
                2
            } else {
                1
            };
            let replay_gop = (cfg.capture.framerate.max(1) * gop_secs).max(1);
            append_video_args(&mut args, &cfg.video, replay_gop, hw_input_frames);
            if hdr_mode == CaptureHdrMode::Passthrough10Bit {
                append_hdr_passthrough_args(&mut args);
            } else {
                append_sdr_color_args(&mut args);
            }
            if has_audio {
                append_audio_args(&mut args, &cfg.audio.bitrate, None);
                if separate {
                    args.extend([
                        "-metadata:s:a:0".into(),
                        "title=Desktop".into(),
                        "-metadata:s:a:1".into(),
                        "title=Mic".into(),
                    ]);
                }
            }
            args.extend([
                "-f".into(),
                "segment".into(),
                "-segment_time".into(),
                (*segment_seconds).max(1).to_string(),
                "-segment_format".into(),
                "matroska".into(),
                "-segment_wrap".into(),
                wrap_count.to_string(),
                "-reset_timestamps".into(),
                "1".into(),
                segment_pattern.to_string_lossy().into_owned(),
            ]);
        }
        RunMode::Stream { rtmp_target } => {
            let mut stream_video = cfg.video.clone();
            stream_video.codec = cfg.stream.codec.clone();
            stream_video.rate_control = "vbr_peak".into();
            stream_video.bitrate = cfg.stream.bitrate.clone();
            stream_video.max_bitrate = cfg.stream.max_bitrate.clone();
            stream_video.bufsize = cfg.stream.bufsize.clone();
            stream_video.preencode = false;
            stream_video.preanalysis = false;
            append_video_args(&mut args, &stream_video, cfg.stream.gop, hw_input_frames);
            // Stream mode always resolves to SDR or TonemapSdr (never Passthrough10Bit).
            append_sdr_color_args(&mut args);
            if cfg.stream.output_fps > 0 && cfg.stream.output_fps < cfg.capture.framerate.max(1) {
                args.extend(["-r".into(), cfg.stream.output_fps.to_string()]);
            }

            if has_audio {
                append_audio_args(&mut args, &cfg.stream.audio_bitrate, Some(48000));
            }

            args.extend(["-f".into(), "flv".into(), rtmp_target.clone()]);
        }
    }

    args
}

/// Build FFmpeg arguments to capture a 5-second mic self-test WAV from `mic_pipe_url`.
pub fn build_mic_check_args(
    mic_pipe_url: &str,
    mic_denoise: bool,
    mic_speaker_gate: bool,
    out_wav: &Path,
) -> Vec<String> {
    let mut mic_filters = Vec::new();
    if mic_denoise {
        mic_filters.push("afftdn=nf=-25");
    }
    if mic_speaker_gate {
        mic_filters.push("agate=threshold=0.015:ratio=6:attack=10:release=200");
    }
    mic_filters.push("aresample=48000:async=1:first_pts=0");
    let filter_complex = format!("[0:a]{}[mic]", mic_filters.join(","));
    vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-thread_queue_size".into(),
        "512".into(),
        "-f".into(),
        "f32le".into(),
        "-ar".into(),
        "48000".into(),
        "-ac".into(),
        "2".into(),
        "-i".into(),
        mic_pipe_url.to_string(),
        "-filter_complex".into(),
        filter_complex,
        "-map".into(),
        "[mic]".into(),
        "-t".into(),
        "5".into(),
        "-c:a".into(),
        "pcm_s16le".into(),
        "-ar".into(),
        "48000".into(),
        "-ac".into(),
        "2".into(),
        out_wav.to_string_lossy().into_owned(),
    ]
}

fn validate_capture_config(cap: &CaptureConfig) -> Result<(), String> {
    if cap.mode.trim().eq_ignore_ascii_case("window")
        && cap.window_exe.trim().is_empty()
        && cap.window_title.trim().is_empty()
    {
        return Err("window capture mode requires window_exe or window_title".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureHdrMode {
    Sdr,
    TonemapSdr,
    Passthrough10Bit,
}

fn resolve_capture_hdr_mode(
    cfg: &Config,
    mode: &RunMode,
    monitor_hdr_active: bool,
) -> CaptureHdrMode {
    if cfg.capture.hdr_tonemap {
        CaptureHdrMode::TonemapSdr
    } else if cfg.capture.hdr_passthrough {
        let codec = cfg.video.codec.trim();
        let supported_codec =
            codec.eq_ignore_ascii_case("av1_amf") || codec.eq_ignore_ascii_case("hevc_amf");
        let supported_mode = matches!(mode, RunMode::Record { .. } | RunMode::Replay { .. });
        if supported_codec && supported_mode {
            CaptureHdrMode::Passthrough10Bit
        } else {
            CaptureHdrMode::TonemapSdr
        }
    } else if monitor_hdr_active {
        CaptureHdrMode::TonemapSdr
    } else {
        CaptureHdrMode::Sdr
    }
}

/// Strip HDR-only capture flags when targeting a confirmed SDR monitor in desktop mode,
/// returning a warning message when a fallback was applied.
pub fn sanitize_hdr_for_monitor(cfg: &Config, monitor_hdr_active: bool) -> (Config, Option<String>) {
    let is_desktop = cfg.capture.mode.trim().eq_ignore_ascii_case("desktop");
    if is_desktop && !monitor_hdr_active && (cfg.capture.hdr_tonemap || cfg.capture.hdr_passthrough)
    {
        let mut effective = cfg.clone();
        effective.capture.hdr_tonemap = false;
        effective.capture.hdr_passthrough = false;
        let msg = format!(
            "Monitor {} is SDR-only; falling back from HDR mode to SDR capture",
            cfg.capture.monitor_index
        );
        return (effective, Some(msg));
    }
    (cfg.clone(), None)
}

fn append_hdr_passthrough_args(args: &mut Vec<String>) {
    args.extend([
        "-pix_fmt".into(),
        "p010le".into(),
        "-color_primaries".into(),
        "bt2020".into(),
        "-color_trc".into(),
        "smpte2084".into(),
        "-colorspace".into(),
        "bt2020nc".into(),
        "-color_range".into(),
        "tv".into(),
    ]);
}

fn append_sdr_color_args(args: &mut Vec<String>) {
    args.extend([
        "-color_primaries".into(),
        "bt709".into(),
        "-color_trc".into(),
        "bt709".into(),
        "-colorspace".into(),
        "bt709".into(),
        "-color_range".into(),
        "tv".into(),
    ]);
}

#[cfg(test)]
fn build_capture_filter(cap: &CaptureConfig) -> String {
    let hdr_mode = if cap.hdr_tonemap {
        CaptureHdrMode::TonemapSdr
    } else if cap.hdr_passthrough {
        CaptureHdrMode::Passthrough10Bit
    } else {
        CaptureHdrMode::Sdr
    };
    build_capture_filter_with_hdr(cap, hdr_mode, false)
}

fn build_capture_filter_with_hdr(
    cap: &CaptureConfig,
    hdr_mode: CaptureHdrMode,
    force_gfxcapture: bool,
) -> String {
    let fps = cap.framerate.max(1);
    let base = if cap.mode.trim().eq_ignore_ascii_case("window") {
        let mut opts = vec![
            format!("max_framerate={fps}"),
            format!("capture_cursor={}", if cap.capture_cursor { 1 } else { 0 }),
            "width=-8".to_string(),
            "height=-8".to_string(),
        ];
        if hdr_mode != CaptureHdrMode::Sdr {
            opts.push("output_fmt=16bit".to_string());
        }
        if !cap.window_exe.trim().is_empty() {
            opts.push(format!(
                "window_exe='{}'",
                escape_filter_val(cap.window_exe.trim())
            ));
        }
        if !cap.window_title.trim().is_empty() {
            opts.push(format!(
                "window_title='{}'",
                escape_filter_val(cap.window_title.trim())
            ));
        }
        format!("gfxcapture={}", opts.join(":"))
    } else if hdr_mode != CaptureHdrMode::Sdr {
        format!(
            "gfxcapture=monitor_idx={}:max_framerate={fps}:capture_cursor={}:output_fmt=16bit",
            cap.monitor_index,
            if cap.capture_cursor { 1 } else { 0 }
        )
    } else if force_gfxcapture || !cap.capture_cursor {
        format!(
            "gfxcapture=monitor_idx={}:max_framerate={fps}:capture_cursor={}",
            cap.monitor_index,
            if cap.capture_cursor { 1 } else { 0 }
        )
    } else {
        format!(
            "vsrc_amf=monitor_index={}:framerate={fps}:capture_mode={}",
            cap.monitor_index, cap.capture_mode
        )
    };

    match hdr_mode {
        CaptureHdrMode::TonemapSdr => {
            if cap.hdr_backend.trim().eq_ignore_ascii_case("libplacebo") {
                format!(
                    "{base},hwdownload,format=rgbaf16le,libplacebo=format=nv12:tonemapping=hable:colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
                )
            } else {
                format!(
                    "{base},hwdownload,format=rgbaf16le,zscale=tin=linear:pin=bt709:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=nv12"
                )
            }
        }
        CaptureHdrMode::Passthrough10Bit => {
            if cap.hdr_backend.trim().eq_ignore_ascii_case("libplacebo") {
                format!(
                    "{base},hwdownload,format=rgbaf16le,libplacebo=format=p010le:colorspace=bt2020nc:color_primaries=bt2020:color_trc=smpte2084:range=tv"
                )
            } else {
                format!(
                    "{base},hwdownload,format=rgbaf16le,zscale=tin=linear:pin=bt709:npl=80:t=smpte2084:p=bt2020:m=bt2020nc:r=tv,format=p010le"
                )
            }
        }
        CaptureHdrMode::Sdr => base,
    }
}

fn escape_filter_val(val: &str) -> String {
    val.replace('\\', "\\\\")
        .replace(':', "\\:")
        .replace('\'', r"'\\\''")
}

fn append_video_args(
    args: &mut Vec<String>,
    v: &VideoConfig,
    gop: u32,
    hw_input_frames: bool,
) {
    let codec = v.codec.trim();
    let rate_control = v.rate_control.trim();
    args.extend(["-c:v".into(), codec.into()]);
    args.extend(["-rc".into(), rate_control.into()]);

    let is_av1 = codec.eq_ignore_ascii_case("av1_amf");
    if rate_control.eq_ignore_ascii_case("cqp") {
        let (qp_i, qp_p) = if is_av1 {
            (v.qp_i.min(255), v.qp_p.min(255))
        } else {
            (v.qp_i.min(51), v.qp_p.min(51))
        };
        args.extend([
            "-qp_i".into(),
            qp_i.to_string(),
            "-qp_p".into(),
            qp_p.to_string(),
        ]);
        if is_av1 {
            args.extend(["-qp_b".into(), v.qp_b.min(255).to_string()]);
        }
    } else {
        args.extend([
            "-b:v".into(),
            v.bitrate.trim().into(),
            "-maxrate".into(),
            v.max_bitrate.trim().into(),
            "-bufsize".into(),
            v.bufsize.trim().into(),
        ]);
        if v.preencode {
            args.extend(["-preencode".into(), "true".into()]);
        }
    }

    args.extend(["-g".into(), gop.max(1).to_string()]);

    let is_amf = is_av1
        || codec.eq_ignore_ascii_case("hevc_amf")
        || codec.eq_ignore_ascii_case("h264_amf");
    if is_av1 {
        args.extend([
            "-max_b_frames".into(),
            v.b_frames.to_string(),
            "-bf".into(),
            v.bf_pattern.min(v.b_frames).to_string(),
            "-aq_mode".into(),
            v.aq_mode.trim().into(),
        ]);
    }

    if is_amf {
        args.extend([
            "-pa_paq_mode".into(),
            v.pa_paq_mode.trim().into(),
            "-pa_taq_mode".into(),
            v.pa_taq_mode.to_string(),
        ]);
        // AMF encoder->Init() fails with error 4 (AVERROR_BUG) when -preanalysis true is used
        // with direct GPU frames (vsrc_amf or gfxcapture without hwdownload).
        if v.preanalysis && !rate_control.eq_ignore_ascii_case("cqp") && !hw_input_frames {
            args.extend(["-preanalysis".into(), "true".into()]);
        }
    }

    if v.high_motion_boost {
        args.extend(["-high_motion_quality_boost_enable".into(), "true".into()]);
    }
}

fn append_audio_args(args: &mut Vec<String>, bitrate: &str, sample_rate: Option<u32>) {
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), bitrate.trim().into()]);
    if let Some(sr) = sample_rate {
        args.extend(["-ar".into(), sr.to_string()]);
    }
}

/// Format the exact ffmpeg command line for the current Record config.
pub fn format_command_preview(cfg: &Config) -> String {
    let monitors = crate::windows_enum::list_monitors();
    let monitor_hdr_active =
        crate::windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
    format_command_preview_with_hdr(cfg, monitor_hdr_active)
}

/// Format the exact ffmpeg command line for the current Record config and monitor HDR state.
pub fn format_command_preview_with_hdr(cfg: &Config, monitor_hdr_active: bool) -> String {
    let args = build_args_with_hdr(
        cfg,
        &RunMode::Record {
            output_path: cfg
                .resolve_output_dir(&cfg.output.record_dir, "recordings")
                .join("preview.mkv"),
        },
        monitor_hdr_active,
    );
    let quoted: Vec<String> = args
        .into_iter()
        .map(|a| {
            let needs_quote = a.chars().any(|c| {
                c.is_whitespace()
                    || matches!(
                        c,
                        ';' | '[' | ']' | '<' | '>' | '&' | '|' | '^' | '(' | ')' | '"' | '\''
                    )
            });
            if needs_quote {
                format!("\"{}\"", a.replace('"', r#"\""#))
            } else {
                a
            }
        })
        .collect();
    format!("ffmpeg {}", quoted.join(" "))
}

#[cfg(test)]
fn build_screenshot_filter(cap: &CaptureConfig) -> String {
    build_screenshot_filter_with_hdr(cap, false)
}

fn build_screenshot_filter_with_hdr(cap: &CaptureConfig, monitor_hdr_active: bool) -> String {
    let hdr = cap.hdr_tonemap || cap.hdr_passthrough || monitor_hdr_active;
    let fps = cap.framerate.max(1);
    let base = if cap.mode.trim().eq_ignore_ascii_case("window") {
        let mut opts = vec![
            format!("max_framerate={fps}"),
            format!("capture_cursor={}", if cap.capture_cursor { 1 } else { 0 }),
            "width=-8".to_string(),
            "height=-8".to_string(),
        ];
        if hdr {
            opts.push("output_fmt=16bit".to_string());
        }
        if !cap.window_exe.trim().is_empty() {
            opts.push(format!(
                "window_exe='{}'",
                escape_filter_val(cap.window_exe.trim())
            ));
        }
        if !cap.window_title.trim().is_empty() {
            opts.push(format!(
                "window_title='{}'",
                escape_filter_val(cap.window_title.trim())
            ));
        }
        format!("gfxcapture={}", opts.join(":"))
    } else {
        let mut opts = vec![
            format!("monitor_idx={}", cap.monitor_index),
            format!("max_framerate={fps}"),
            format!("capture_cursor={}", if cap.capture_cursor { 1 } else { 0 }),
        ];
        if hdr {
            opts.push("output_fmt=16bit".to_string());
        }
        format!("gfxcapture={}", opts.join(":"))
    };

    if hdr {
        if cap.hdr_backend.trim().eq_ignore_ascii_case("libplacebo") {
            format!(
                "{base},hwdownload,format=rgbaf16le,libplacebo=format=rgb24:tonemapping=hable:colorspace=gbr:color_primaries=bt709:color_trc=iec61966-2-1:range=pc,format=rgb24[v]"
            )
        } else {
            format!(
                "{base},hwdownload,format=rgbaf16le,zscale=tin=linear:pin=bt709:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=iec61966-2-1:m=gbr:r=pc,format=rgb24[v]"
            )
        }
    } else {
        format!("{base},hwdownload,format=bgra,format=rgb24[v]")
    }
}

/// Summary returned by [`run_test_encode`].
#[derive(Debug, Clone)]
pub struct TestEncodeResult {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub duration_secs: u32,
    pub avg_mbps: f64,
}

/// Build FFmpeg args that capture a single scaled binary PPM (`P6`) preview frame to stdout.
pub fn build_preview_frame_args(
    cfg: &Config,
    monitor_hdr_active: bool,
    width: u32,
) -> Vec<String> {
    let hdr = cfg.capture.hdr_tonemap || cfg.capture.hdr_passthrough || monitor_hdr_active;
    let base_filter = build_screenshot_filter_with_hdr(&cfg.capture, hdr);
    let w = width.clamp(320, 1280);
    let scaled = base_filter
        .strip_suffix("[v]")
        .map_or_else(
            || format!("{base_filter},scale={w}:-2[v]"),
            |prefix| format!("{prefix},scale={w}:-2[v]"),
        );
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-filter_complex".into(),
        scaled,
        "-map".into(),
        "[v]".into(),
        "-frames:v".into(),
        "1".into(),
        "-f".into(),
        "image2pipe".into(),
        "-vcodec".into(),
        "ppm".into(),
        "-".into(),
    ]
}

/// Parse a binary PPM (`P6`, 8-bit maxval 255) image into `(width, height, rgb_bytes)`.
pub fn decode_ppm_p6(bytes: &[u8]) -> Result<(usize, usize, &[u8]), String> {
    let mut i = 0;
    let next_token = |idx: &mut usize| -> Result<String, String> {
        loop {
            while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
                *idx += 1;
            }
            if *idx < bytes.len() && bytes[*idx] == b'#' {
                while *idx < bytes.len() && bytes[*idx] != b'\n' {
                    *idx += 1;
                }
                continue;
            }
            break;
        }
        let start = *idx;
        while *idx < bytes.len() && !bytes[*idx].is_ascii_whitespace() && bytes[*idx] != b'#' {
            *idx += 1;
        }
        if start == *idx {
            return Err("truncated PPM header".into());
        }
        String::from_utf8(bytes[start..*idx].to_vec())
            .map_err(|_| "invalid UTF-8 in PPM header".into())
    };

    let magic = next_token(&mut i)?;
    if magic != "P6" {
        return Err(format!("expected PPM P6, got {magic}"));
    }
    let width: usize = next_token(&mut i)?
        .parse()
        .map_err(|_| "invalid PPM width".to_string())?;
    let height: usize = next_token(&mut i)?
        .parse()
        .map_err(|_| "invalid PPM height".to_string())?;
    let maxval: usize = next_token(&mut i)?
        .parse()
        .map_err(|_| "invalid PPM maxval".to_string())?;
    if width == 0 || height == 0 {
        return Err("PPM dimensions must be positive".into());
    }
    if maxval != 255 {
        return Err(format!("unsupported PPM maxval: {maxval}"));
    }
    if i >= bytes.len() || !bytes[i].is_ascii_whitespace() {
        return Err("missing whitespace after PPM header".into());
    }
    i += 1;
    let expected = width
        .checked_mul(height)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| "PPM dimensions overflow".to_string())?;
    let end = i
        .checked_add(expected)
        .ok_or_else(|| "PPM payload offset overflow".to_string())?;
    if bytes.len() < end {
        return Err(format!(
            "truncated PPM pixel data: expected {expected} bytes, got {}",
            bytes.len() - i
        ));
    }
    Ok((width, height, &bytes[i..end]))
}

/// Capture a single scaled PPM preview frame using the configured capture source and HDR backend.
pub fn capture_preview_frame(cfg: &Config) -> Result<Vec<u8>, String> {
    validate_capture_config(&cfg.capture)?;
    let monitors = crate::windows_enum::list_monitors();
    let monitor_hdr_active =
        crate::windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
    let (effective_cfg, hdr_warn) = if !monitors.is_empty() {
        sanitize_hdr_for_monitor(cfg, monitor_hdr_active)
    } else {
        (cfg.clone(), None)
    };
    if let Some(msg) = hdr_warn {
        eprintln!("warning: {msg}");
    }
    let args = build_preview_frame_args(&effective_cfg, monitor_hdr_active, cfg.ui.preview_width);
    let output = ffmpeg_command()
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to run ffmpeg preview: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = format_ffmpeg_stderr_tail(&stderr);
        return Err(if tail.is_empty() {
            format!("preview exited with {}", output.status)
        } else {
            tail
        });
    }
    if output.stdout.is_empty() {
        return Err("preview returned empty frame".into());
    }
    Ok(output.stdout)
}

fn format_ffmpeg_stderr_tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(8);
    lines[start..].join(" | ")
}

/// Build FFmpeg args for a short video-only test encode using the active encoder and HDR settings.
pub fn build_test_encode_args(
    cfg: &Config,
    output_path: &Path,
    monitor_hdr_active: bool,
    seconds: u32,
) -> Vec<String> {
    let secs = seconds.clamp(1, 30);
    let mut test_cfg = cfg.clone();
    test_cfg.audio.enabled = false;
    test_cfg.audio.desktop_loopback = false;
    test_cfg.audio.device.clear();
    let mut args = build_args_with_pipe_and_hdr(
        &test_cfg,
        &RunMode::Record {
            output_path: output_path.to_path_buf(),
        },
        None,
        None,
        monitor_hdr_active,
    );
    if let Some(pos) = args.iter().rposition(|a| a == "-f") {
        args.insert(pos, secs.to_string());
        args.insert(pos, "-t".into());
    } else {
        args.push("-t".into());
        args.push(secs.to_string());
    }
    args
}

/// Record a short video-only test clip to `out_path` and return size/bitrate metrics.
pub fn run_test_encode_to(
    cfg: &Config,
    seconds: u32,
    out_path: &Path,
) -> Result<TestEncodeResult, String> {
    validate_capture_config(&cfg.capture)?;
    let secs = seconds.clamp(1, 30);
    if let Some(parent) = out_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let _ = std::fs::remove_file(out_path);
    let monitors = crate::windows_enum::list_monitors();
    let monitor_hdr_active =
        crate::windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
    let (effective_cfg, hdr_warn) = if !monitors.is_empty() {
        sanitize_hdr_for_monitor(cfg, monitor_hdr_active)
    } else {
        (cfg.clone(), None)
    };
    if let Some(msg) = hdr_warn {
        eprintln!("warning: {msg}");
    }
    let args = build_test_encode_args(&effective_cfg, out_path, monitor_hdr_active, secs);
    let output = ffmpeg_command()
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to run test encode: {e}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(out_path);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = format_ffmpeg_stderr_tail(&stderr);
        return Err(if tail.is_empty() {
            format!("test encode exited with {}", output.status)
        } else {
            tail
        });
    }
    let size_bytes = std::fs::metadata(out_path)
        .map_err(|e| format!("test encode output missing: {e}"))?
        .len();
    let avg_mbps = (size_bytes as f64 * 8.0) / (secs as f64 * 1_000_000.0);
    Ok(TestEncodeResult {
        path: out_path.to_path_buf(),
        size_bytes,
        duration_secs: secs,
        avg_mbps,
    })
}

/// Record a short video-only test clip to a temp MKV file and return size/bitrate metrics.
pub fn run_test_encode(cfg: &Config, seconds: u32) -> Result<TestEncodeResult, String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let out_path = std::env::temp_dir().join(format!("rec_test_encode_{stamp}.mkv"));
    run_test_encode_to(cfg, seconds, &out_path)
}

/// Capture a single PNG screenshot using the configured capture source.
pub fn take_screenshot(cfg: &Config, out: Option<PathBuf>) -> Result<PathBuf, String> {
    let monitors = crate::windows_enum::list_monitors();
    let monitor_hdr_active =
        crate::windows_enum::monitor_hdr_active(&monitors, cfg.capture.monitor_index);
    take_screenshot_with_hdr(cfg, out, monitor_hdr_active)
}

/// Capture a single PNG screenshot using the configured capture source and monitor HDR state.
pub fn take_screenshot_with_hdr(
    cfg: &Config,
    out: Option<PathBuf>,
    monitor_hdr_active: bool,
) -> Result<PathBuf, String> {
    validate_capture_config(&cfg.capture)?;
    let auto_named = out.is_none();
    let out_path = match out {
        Some(p) => {
            if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
            }
            p
        }
        None => {
            let dir = cfg.resolve_output_dir(&cfg.output.screenshot_dir, "screenshots");
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
            let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
            let mut candidate = dir.join(format!("shot_{stamp}.png"));
            let mut suffix = 1u32;
            while candidate.exists() {
                candidate = dir.join(format!("shot_{stamp}_{suffix}.png"));
                suffix += 1;
            }
            candidate
        }
    };

    let filter = build_screenshot_filter_with_hdr(&cfg.capture, monitor_hdr_active);

    let output = ffmpeg_command()
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-filter_complex",
            &filter,
            "-map",
            "[v]",
            "-frames:v",
            "1",
        ])
        .arg(&out_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            if auto_named {
                let _ = std::fs::remove_file(&out_path);
            }
            format!("failed to run ffmpeg: {e}")
        })?;

    if !output.status.success() {
        if auto_named {
            let _ = std::fs::remove_file(&out_path);
        }
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("screenshot failed: {}", err.trim()));
    }
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_args_use_desktop_and_av1_cqp() {
        let cfg = Config::default();
        let args = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/test.mkv"),
            },
        );
        let joined = args.join(" ");
        assert!(joined.contains(
            "vsrc_amf=monitor_index=0:framerate=60:capture_mode=keep_framerate[v]"
        ));
        assert!(joined.contains("-c:v av1_amf -rc cqp -qp_i 90 -qp_p 100 -qp_b 110"));
        assert!(joined.contains("-f matroska recordings/test.mkv"));
        assert!(!joined.contains("-preencode"));
    }

    #[test]
    fn window_mode_uses_gfxcapture() {
        let mut cfg = Config::default();
        cfg.capture.mode = "window".into();
        cfg.capture.window_exe = "^game\\.exe$".into();
        let args = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/win.mkv"),
            },
        );
        let joined = args.join(" ");
        assert!(joined.contains(
            "gfxcapture=max_framerate=60:capture_cursor=1:width=-8:height=-8:window_exe='^game\\\\.exe$'[v]"
        ));
    }

    #[test]
    fn stream_mode_uses_vbr_peak_and_flv() {
        let cfg = Config::default();
        let args = build_args(
            &cfg,
            &RunMode::Stream {
                rtmp_target: "rtmp://a.twitch.tv/app/secret".into(),
            },
        );
        let joined = args.join(" ");
        assert!(joined.contains("-c:v h264_amf -rc vbr_peak -b:v 6M"));
        assert!(joined.contains("-f flv rtmp://a.twitch.tv/app/secret"));
    }

    #[test]
    fn separate_tracks_and_mic_filters_map_two_audio_streams() {
        let mut cfg = Config::default();
        cfg.audio.enabled = true;
        cfg.audio.desktop_loopback = true;
        cfg.audio.separate_tracks = true;
        cfg.audio.device = "USB Mic".into();
        cfg.audio.mic_denoise = true;
        cfg.audio.mic_gain_db = 3.0;
        let args = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/dual.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
            Some("tcp://127.0.0.1:9998"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("[1:a]afftdn=nf=-25,aresample=48000:async=1:first_pts=0[mic]"));
        assert!(joined.contains("-map [v] -map [desk] -map [mic]"));
    }

    #[test]
    fn separate_tracks_without_mic_filters_resamples_and_maps_mic() {
        let mut cfg = Config::default();
        cfg.audio.enabled = true;
        cfg.audio.desktop_loopback = true;
        cfg.audio.separate_tracks = true;
        cfg.audio.device = "USB Mic".into();
        cfg.audio.mic_denoise = false;
        cfg.audio.mic_gain_db = 0.0;
        let args = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/dual_raw.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
            Some("tcp://127.0.0.1:9998"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("[1:a]aresample=48000:async=1:first_pts=0[mic]"));
        assert!(joined.contains("-map [v] -map [desk] -map [mic]"));
        assert!(joined.contains("-metadata:s:a:0 title=Desktop -metadata:s:a:1 title=Mic"));
    }

    #[test]
    fn mixed_audio_includes_limiter_when_enabled() {
        let mut cfg = Config::default();
        cfg.audio.enabled = true;
        cfg.audio.desktop_loopback = true;
        cfg.audio.separate_tracks = false;
        cfg.audio.mix_limiter = true;
        cfg.audio.device = "USB Mic".into();
        let args = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/mixed.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
            Some("tcp://127.0.0.1:9998"),
        );
        let joined = args.join(" ");
        assert!(
            joined.contains(
                "[0:a]aresample=48000:async=1:first_pts=0[a0];[1:a]aresample=48000:async=1:first_pts=0[a1];[a0][a1]amix=inputs=2:duration=longest:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=false[a]"
            )
        );
    }

    #[test]
    fn screenshot_filter_desktop_hdr_avoids_nv12_and_dup_monitor_idx() {
        let mut cfg = Config::default();
        cfg.capture.mode = "desktop".into();
        cfg.capture.monitor_index = 1;
        cfg.capture.hdr_tonemap = true;
        let filter = build_screenshot_filter(&cfg.capture);
        assert!(filter.contains("gfxcapture=monitor_idx=1:"));
        assert_eq!(filter.matches("monitor_idx=").count(), 1);
        assert!(filter.contains("output_fmt=16bit"));
        assert!(!filter.contains("format=nv12"));
        assert!(filter.contains("zscale=t=iec61966-2-1:m=gbr:r=pc"));
        assert!(!filter.contains("r=tv"));
        assert!(filter.ends_with(",format=rgb24[v]"));
    }

    #[test]
    fn escapes_single_quote_and_colon_in_window_title() {
        let mut cfg = Config::default();
        cfg.capture.mode = "window".into();
        cfg.capture.window_title = "Baldur's Gate 3: Act 1".into();
        let args = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/bg3.mkv"),
            },
        );
        let joined = args.join(" ");
        assert!(joined.contains(r"window_title='Baldur'\\\''s Gate 3\: Act 1'"));
    }

    #[test]
    fn clamps_bf_pattern_to_b_frames() {
        let mut cfg = Config::default();
        cfg.video.b_frames = 0;
        cfg.video.bf_pattern = 2;
        let args = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/nob.mkv"),
            },
        );
        let joined = args.join(" ");
        assert!(joined.contains("-max_b_frames 0 -bf 0"));
    }

    #[test]
    fn single_source_resampling_applied_without_static_gain_filter() {
        let mut cfg = Config::default();
        cfg.audio.enabled = true;
        cfg.audio.desktop_loopback = true;
        cfg.audio.desktop_gain_db = -3.0;
        cfg.audio.separate_tracks = true;
        cfg.audio.device = "USB Mic".into();
        let args = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/gate.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
            Some("tcp://127.0.0.1:9998"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("[0:a]aresample=48000:async=1:first_pts=0[desk]"));
        assert!(joined.contains("[1:a]aresample=48000:async=1:first_pts=0[mic]"));
        assert!(!joined.contains("agate="));
        assert!(!joined.contains("volume="));
        assert!(joined.contains("-map [v] -map [desk] -map [mic]"));

        // Single-source desktop-only recording also resamples to stay clock-locked.
        let desk_only = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/desk_only.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
            None,
        )
        .join(" ");
        assert!(desk_only.contains("[0:a]aresample=48000:async=1:first_pts=0[desk]"));
        assert!(desk_only.contains("-map [v] -map [desk]"));
    }

    #[test]
    fn speaker_gate_applies_agate_for_separate_and_mixed_tracks() {
        let mut cfg = Config::default();
        cfg.audio.enabled = true;
        cfg.audio.desktop_loopback = true;
        cfg.audio.device = "USB Mic".into();
        cfg.audio.mic_speaker_gate = true;
        cfg.audio.separate_tracks = true;
        let separate = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/sep_gate.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
            Some("tcp://127.0.0.1:9998"),
        )
        .join(" ");
        assert!(separate.contains(
            "[1:a]agate=threshold=0.015:ratio=6:attack=10:release=200,aresample=48000:async=1:first_pts=0[mic]"
        ));

        cfg.audio.separate_tracks = false;
        let mixed = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/mix_gate.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
            Some("tcp://127.0.0.1:9998"),
        )
        .join(" ");
        assert!(mixed.contains("[1:a]agate=threshold=0.015:ratio=6:attack=10:release=200[mic]"));
        assert!(mixed.contains("[mic]aresample=48000:async=1:first_pts=0[a1]"));
    }

    #[test]
    fn sdr_desktop_uses_gfxcapture_when_cursor_disabled_and_vsrc_amf_when_enabled() {
        let mut cap = crate::config::CaptureConfig {
            mode: "desktop".into(),
            hdr_tonemap: false,
            monitor_index: 1,
            framerate: 120,
            capture_cursor: true,
            ..Default::default()
        };
        assert_eq!(
            build_capture_filter(&cap),
            "vsrc_amf=monitor_index=1:framerate=120:capture_mode=keep_framerate"
        );

        cap.capture_cursor = false;
        assert_eq!(
            build_capture_filter(&cap),
            "gfxcapture=monitor_idx=1:max_framerate=120:capture_cursor=0"
        );
    }

    #[test]
    fn stream_scaling_uses_hwdownload_for_sdr_and_lanczos_for_hdr() {
        let mut cfg = Config::default();
        cfg.stream.output_resolution = "1280x720".into();
        cfg.stream.output_fps = 30;
        cfg.capture.framerate = 60;
        cfg.capture.hdr_tonemap = false;
        let sdr = build_args(
            &cfg,
            &RunMode::Stream {
                rtmp_target: "rtmp://example/live/key".into(),
            },
        )
        .join(" ");
        assert!(sdr.contains(
            "gfxcapture=monitor_idx=0:max_framerate=60:capture_cursor=1,hwdownload,format=bgra,scale=1280:720:flags=lanczos,format=nv12[v]"
        ));
        assert!(sdr.contains("-r 30"));

        cfg.capture.hdr_tonemap = true;
        cfg.stream.output_fps = 60;
        let hdr = build_args(
            &cfg,
            &RunMode::Stream {
                rtmp_target: "rtmp://example/live/key".into(),
            },
        )
        .join(" ");
        assert!(hdr.contains(",scale=1280:720:flags=lanczos[v]"));
        assert!(!hdr.contains("-r 60"));
    }

    #[test]
    fn sdr_modes_apply_bt709_color_tags_without_vpp_amf() {
        let cfg = Config::default();
        let expected_tags =
            "-color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv";
        for mode in [
            RunMode::Record {
                output_path: PathBuf::from("recordings/sdr.mkv"),
            },
            RunMode::Replay {
                segment_pattern: PathBuf::from("replay_buffer/seg%03d.mkv"),
                segment_seconds: 5,
                wrap_count: 6,
            },
            RunMode::Stream {
                rtmp_target: "rtmp://example/live/key".into(),
            },
        ] {
            let joined = build_args(&cfg, &mode).join(" ");
            assert!(
                joined.contains(expected_tags),
                "missing SDR BT.709 tags in: {joined}"
            );
            assert!(!joined.contains("vpp_amf"));
        }
    }

    #[test]
    fn missing_ffmpeg_capabilities_checks_filters_and_encoder_tokens() {
        let full_filters = "\
Filters:
 .. vsrc_amf          |->V       AMD AMF screen capture
 .. gfxcapture        |->V       Capture graphics/screen content as a video source
";
        let full_encoders = "\
Encoders:
 V....D av1_amf              AMD AMF AV1 encoder (codec av1)
";
        assert!(missing_ffmpeg_capabilities(full_filters, full_encoders).is_empty());

        // Description words alone must not satisfy missing filter/encoder checks.
        let stub_filters = " .. null |->V Mention vsrc_amf and gfxcapture in description only\n";
        let stub_encoders = " V....D libx264 H.264 encoder (not av1_amf)\n";
        assert_eq!(
            missing_ffmpeg_capabilities(stub_filters, stub_encoders),
            vec!["vsrc_amf", "gfxcapture", "av1_amf"]
        );
    }

    #[test]
    fn hdr_passthrough_emits_p010_bt2020_for_av1_and_hevc_and_falls_back_otherwise() {
        let mut cfg = Config::default();
        cfg.capture.hdr_tonemap = false;
        cfg.capture.hdr_passthrough = true;
        cfg.video.codec = "av1_amf".into();

        let rec_av1 = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/hdr.mkv"),
            },
        )
        .join(" ");
        assert!(rec_av1.contains(
            "output_fmt=16bit,hwdownload,format=rgbaf16le,zscale=tin=linear:pin=bt709:npl=80:t=smpte2084:p=bt2020:m=bt2020nc:r=tv,format=p010le[v]"
        ));
        assert!(rec_av1.contains(
            "-pix_fmt p010le -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc -color_range tv"
        ));

        cfg.video.codec = "hevc_amf".into();
        let replay_hevc = build_args(
            &cfg,
            &RunMode::Replay {
                segment_pattern: PathBuf::from("replay_buffer/seg%03d.mkv"),
                segment_seconds: 5,
                wrap_count: 8,
            },
        )
        .join(" ");
        assert!(replay_hevc.contains(
            "hwdownload,format=rgbaf16le,zscale=tin=linear:pin=bt709:npl=80:t=smpte2084:p=bt2020:m=bt2020nc:r=tv,format=p010le[v]"
        ));
        assert!(replay_hevc.contains(
            "-pix_fmt p010le -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc -color_range tv"
        ));

        // h264_amf and Stream must fall back cleanly instead of emitting 10-bit PQ tags.
        cfg.video.codec = "h264_amf".into();
        let rec_h264 = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/sdr_fb.mkv"),
            },
        )
        .join(" ");
        assert!(!rec_h264.contains("p010le"));
        assert!(!rec_h264.contains("smpte2084"));
        assert!(rec_h264.contains("tonemap=hable"));

        cfg.video.codec = "av1_amf".into();
        let stream = build_args(
            &cfg,
            &RunMode::Stream {
                rtmp_target: "rtmp://example/live/key".into(),
            },
        )
        .join(" ");
        assert!(!stream.contains("p010le"));
        assert!(!stream.contains("smpte2084"));
        assert!(stream.contains("tonemap=hable"));
    }

    #[test]
    fn screenshot_filter_enables_16bit_tonemap_for_hdr_passthrough() {
        let mut cap = crate::config::CaptureConfig {
            mode: "desktop".into(),
            hdr_tonemap: false,
            hdr_passthrough: true,
            ..Default::default()
        };
        let desktop_hdr = build_screenshot_filter(&cap);
        assert!(desktop_hdr.contains("output_fmt=16bit"));
        assert!(desktop_hdr.contains("tonemap=hable"));
        assert!(desktop_hdr.ends_with(",format=rgb24[v]"));

        cap.mode = "window".into();
        cap.window_exe = "game.exe".into();
        let window_hdr = build_screenshot_filter(&cap);
        assert!(window_hdr.contains("output_fmt=16bit"));
        assert!(window_hdr.contains("tonemap=hable"));

        cap.hdr_passthrough = false;
        let window_sdr = build_screenshot_filter(&cap);
        assert!(!window_sdr.contains("output_fmt=16bit"));
        assert!(!window_sdr.contains("tonemap=hable"));
        assert!(window_sdr.ends_with(",hwdownload,format=bgra,format=rgb24[v]"));
    }

    #[test]
    fn zero_segment_seconds_framerate_and_gop_clamp_to_one() {
        let mut cfg = Config::default();
        cfg.capture.framerate = 0;
        cfg.video.gop = 0;

        let rec = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/out.mkv"),
            },
        )
        .join(" ");
        assert!(rec.contains("framerate=1:"));
        assert!(rec.contains("-g 1 "));

        let replay = build_args(
            &cfg,
            &RunMode::Replay {
                segment_pattern: PathBuf::from("replay_buffer/seg%03d.mkv"),
                segment_seconds: 0,
                wrap_count: 4,
            },
        )
        .join(" ");
        assert!(replay.contains("-segment_time 1 "));
        assert!(replay.contains("-g 1 "));

        let shot = build_screenshot_filter(&cfg.capture);
        assert!(shot.contains("max_framerate=1:"));
    }

    #[test]
    fn apply_progress_kv_parses_drop_dup_and_speed() {
        let mut stats = ProgressStats::default();
        assert!(!apply_progress_kv(&mut stats, "frame", "120"));
        assert!(!apply_progress_kv(&mut stats, "fps", "59.94"));
        assert!(!apply_progress_kv(&mut stats, "drop_frames", "17"));
        assert!(!apply_progress_kv(&mut stats, "dup_frames", "3"));
        assert!(!apply_progress_kv(&mut stats, "speed", "0.89x"));
        assert!(!apply_progress_kv(&mut stats, "speed", "N/A"));
        assert!(apply_progress_kv(&mut stats, "progress", "continue"));
        assert_eq!(stats.frames, 120);
        assert!((stats.fps - 59.94).abs() < 1e-6);
        assert_eq!(stats.drop_frames, 17);
        assert_eq!(stats.dup_frames, 3);
        assert!((stats.speed - 0.89).abs() < 1e-6);
    }

    #[test]
    fn build_mic_check_args_applies_denoise_and_five_second_wav_output() {
        let out = Path::new("mic_test.wav");
        let with_both = build_mic_check_args("tcp://127.0.0.1:42000", true, true, out).join(" ");
        assert!(with_both.contains(
            "afftdn=nf=-25,agate=threshold=0.015:ratio=6:attack=10:release=200,aresample=48000:async=1:first_pts=0[mic]"
        ));
        assert!(with_both.contains("-t 5 -c:a pcm_s16le"));
        assert!(with_both.ends_with("mic_test.wav"));

        let with_denoise =
            build_mic_check_args("tcp://127.0.0.1:42000", true, false, out).join(" ");
        assert!(with_denoise.contains("afftdn=nf=-25,aresample=48000:async=1:first_pts=0[mic]"));
        assert!(!with_denoise.contains("agate="));

        let with_gate = build_mic_check_args("tcp://127.0.0.1:42000", false, true, out).join(" ");
        assert!(!with_gate.contains("afftdn"));
        assert!(with_gate.contains(
            "[0:a]agate=threshold=0.015:ratio=6:attack=10:release=200,aresample=48000:async=1:first_pts=0[mic]"
        ));

        let raw = build_mic_check_args("tcp://127.0.0.1:42000", false, false, out).join(" ");
        assert!(!raw.contains("afftdn"));
        assert!(!raw.contains("agate="));
        assert!(raw.contains("[0:a]aresample=48000:async=1:first_pts=0[mic]"));
    }

    #[test]
    fn try_wait_and_stop_join_stdout_progress_handle() {
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "echo frame=99& echo progress=end"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn cmd")
        } else {
            std::process::Command::new("sh")
                .args(["-c", "printf 'frame=99\nprogress=end\n'"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn sh")
        };
        let stats = Arc::new(Mutex::new(ProgressStats::default()));
        let stats_ref = Arc::clone(&stats);
        let stdout = child.stdout.take().unwrap();
        let stdout_handle = Some(thread::spawn(move || {
            // Brief sleep so the child exits before the reader finishes without join_io().
            thread::sleep(Duration::from_millis(25));
            let reader = BufReader::new(stdout);
            let mut current = ProgressStats::default();
            for line in reader.lines().map_while(Result::ok) {
                if let Some((k, v)) = line.split_once('=')
                    && apply_progress_kv(&mut current, k, v)
                    && let Ok(mut guard) = stats_ref.lock()
                {
                    *guard = current.clone();
                }
            }
        }));
        let mut proc = FfmpegProcess {
            child,
            stats,
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stdout_handle,
            stderr_handle: None,
            desktop_pipe: None,
            mic_pipe: None,
        };
        while proc.try_wait().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(proc.stats().frames, 99);
    }

    #[test]
    fn try_wait_stops_pipes_and_preserves_audio_error() {
        let child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit 0"])
                .spawn()
                .expect("spawn cmd")
        } else {
            std::process::Command::new("sh")
                .args(["-c", "exit 0"])
                .spawn()
                .expect("spawn sh")
        };

        let desktop = WasapiPipe::for_live_test(false, 0.0, -80.0);
        desktop.set_initial_warning("desktop warning".to_string());
        let mic = WasapiPipe::for_live_test(false, 0.0, -80.0);

        let mut proc = FfmpegProcess {
            child,
            stats: Arc::new(Mutex::new(ProgressStats::default())),
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stdout_handle: None,
            stderr_handle: None,
            desktop_pipe: Some(desktop),
            mic_pipe: Some(mic),
        };

        while proc.try_wait().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }

        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        while std::time::Instant::now() < deadline
            && (!proc.desktop_pipe.as_ref().unwrap().is_finished()
                || !proc.mic_pipe.as_ref().unwrap().is_finished())
        {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(proc.desktop_pipe.as_ref().unwrap().is_finished());
        assert!(proc.mic_pipe.as_ref().unwrap().is_finished());
        assert_eq!(
            proc.take_audio_error().as_deref(),
            Some("Desktop: desktop warning")
        );
    }

    #[test]
    fn av1_preanalysis_omitted_in_cqp_and_hw_frames_and_emitted_after_hwdownload() {
        let mut cfg = Config::default();
        cfg.video.codec = "av1_amf".into();
        cfg.video.preanalysis = true;
        cfg.audio.enabled = false;

        cfg.video.rate_control = "cqp".into();
        let cqp_args = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("out.mkv"),
            },
        );
        assert!(
            !cqp_args.iter().any(|a| a == "-preanalysis"),
            "expected -preanalysis omitted in cqp mode, got {cqp_args:?}"
        );

        // SDR vsrc_amf passes direct GPU frames to AMF, which rejects -preanalysis true (error 4).
        cfg.video.rate_control = "vbr_peak".into();
        let sdr_hw_args = build_args(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("out.mkv"),
            },
        );
        assert!(
            !sdr_hw_args.iter().any(|a| a == "-preanalysis"),
            "expected -preanalysis omitted for direct GPU frames, got {sdr_hw_args:?}"
        );

        // HDR tonemap path hwdownloads to system-memory nv12, where -preanalysis true works.
        let vbr_hwdown_args = build_args_with_pipe_and_hdr(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("out.mkv"),
            },
            None,
            None,
            true,
        );
        assert!(
            vbr_hwdown_args
                .windows(2)
                .any(|w| w == ["-preanalysis", "true"]),
            "expected -preanalysis true after hwdownload in vbr_peak mode, got {vbr_hwdown_args:?}"
        );

        cfg.stream.codec = "av1_amf".into();
        let stream_args = build_args(
            &cfg,
            &RunMode::Stream {
                rtmp_target: "rtmp://live.twitch.tv/app/live_key".into(),
            },
        );
        assert!(
            !stream_args.iter().any(|a| a == "-preanalysis"),
            "expected -preanalysis omitted in stream mode, got {stream_args:?}"
        );
    }

    #[test]
    fn monitor_hdr_active_forces_tonemap_instead_of_raw_sdr_vsrc_amf() {
        let mut cfg = Config::default();
        cfg.capture.hdr_tonemap = false;
        cfg.capture.hdr_passthrough = false;
        cfg.video.codec = "av1_amf".into();

        let rec = build_args_with_hdr(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("out.mkv"),
            },
            true,
        )
        .join(" ");
        assert!(rec.contains("gfxcapture="), "expected gfxcapture, got {rec}");
        assert!(rec.contains("output_fmt=16bit"), "expected 16bit capture, got {rec}");
        assert!(rec.contains("tonemap=hable"), "expected tonemap=hable, got {rec}");
        assert!(rec.contains("zscale="), "expected zscale, got {rec}");
        assert!(!rec.contains("vsrc_amf"), "must not use raw vsrc_amf on HDR monitor: {rec}");
        assert!(rec.contains("-color_primaries bt709"), "expected bt709 tags, got {rec}");

        let replay = build_args_with_hdr(
            &cfg,
            &RunMode::Replay {
                segment_pattern: PathBuf::from("seg%03d.mkv"),
                segment_seconds: 10,
                wrap_count: 6,
            },
            true,
        )
        .join(" ");
        assert!(replay.contains("tonemap=hable"), "expected tonemap on replay, got {replay}");
        assert!(!replay.contains("vsrc_amf"), "must not use raw vsrc_amf on replay: {replay}");

        let stream = build_args_with_hdr(
            &cfg,
            &RunMode::Stream {
                rtmp_target: "rtmp://live.twitch.tv/app/live_key".into(),
            },
            true,
        )
        .join(" ");
        assert!(stream.contains("tonemap=hable"), "expected tonemap on stream, got {stream}");
        assert!(!stream.contains("vsrc_amf"), "must not use raw vsrc_amf on stream: {stream}");
    }

    #[test]
    fn monitor_hdr_active_with_passthrough_uses_10bit_for_record_and_tonemap_for_stream() {
        let mut cfg = Config::default();
        cfg.capture.hdr_tonemap = false;
        cfg.capture.hdr_passthrough = true;
        cfg.video.codec = "av1_amf".into();

        let rec = build_args_with_hdr(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("out.mkv"),
            },
            true,
        )
        .join(" ");
        assert!(rec.contains("-pix_fmt p010le"), "expected p010le passthrough, got {rec}");
        assert!(rec.contains("-color_trc smpte2084"), "expected smpte2084, got {rec}");

        let stream = build_args_with_hdr(
            &cfg,
            &RunMode::Stream {
                rtmp_target: "rtmp://live.twitch.tv/app/live_key".into(),
            },
            true,
        )
        .join(" ");
        assert!(stream.contains("tonemap=hable"), "stream must tonemap even with passthrough, got {stream}");
        assert!(!stream.contains("p010le"), "stream must not use p010le, got {stream}");
    }

    #[test]
    fn screenshot_filter_with_monitor_hdr_active_enables_tonemap() {
        let cap = CaptureConfig {
            hdr_tonemap: false,
            hdr_passthrough: false,
            ..Default::default()
        };

        let sdr = build_screenshot_filter_with_hdr(&cap, false);
        assert!(!sdr.contains("output_fmt=16bit"));
        assert!(!sdr.contains("tonemap=hable"));

        let hdr = build_screenshot_filter_with_hdr(&cap, true);
        assert!(hdr.contains("output_fmt=16bit"));
        assert!(hdr.contains("tonemap=hable"));
    }

    #[test]
    fn hdr_backend_switches_between_zscale_and_libplacebo() {
        let mut cap = CaptureConfig {
            mode: "desktop".into(),
            hdr_tonemap: true,
            hdr_backend: "zscale".into(),
            ..Default::default()
        };
        let zscale_sdr = build_capture_filter_with_hdr(&cap, CaptureHdrMode::TonemapSdr, false);
        assert!(zscale_sdr.contains("zscale=tin=linear"));
        assert!(!zscale_sdr.contains("libplacebo"));

        let zscale_p010 =
            build_capture_filter_with_hdr(&cap, CaptureHdrMode::Passthrough10Bit, false);
        assert!(zscale_p010.contains("zscale=tin=linear"));
        assert!(zscale_p010.contains("format=p010le"));
        assert!(!zscale_p010.contains("libplacebo"));

        cap.hdr_backend = "libplacebo".into();
        let lp_sdr = build_capture_filter_with_hdr(&cap, CaptureHdrMode::TonemapSdr, false);
        assert!(lp_sdr.contains("libplacebo=format=nv12:tonemapping=hable"));
        assert!(!lp_sdr.contains("zscale"));

        let lp_p010 = build_capture_filter_with_hdr(&cap, CaptureHdrMode::Passthrough10Bit, false);
        assert!(lp_p010.contains("libplacebo=format=p010le:colorspace=bt2020nc"));
        assert!(!lp_p010.contains("zscale"));

        let lp_shot = build_screenshot_filter_with_hdr(&cap, true);
        assert!(lp_shot.contains(
            "libplacebo=format=rgb24:tonemapping=hable:colorspace=gbr:color_primaries=bt709:color_trc=iec61966-2-1:range=pc"
        ));
        assert!(!lp_shot.contains("zscale"));
    }

    #[test]
    fn preview_frame_and_test_encode_args_build_expected_commands() {
        let mut cfg = Config::default();
        cfg.capture.hdr_backend = "libplacebo".into();
        let preview = build_preview_frame_args(&cfg, true, 640);
        let preview_joined = preview.join(" ");
        assert!(preview_joined.contains("scale=640:-2[v]"));
        assert!(preview_joined.contains("libplacebo="));
        assert!(preview_joined.contains("-f image2pipe -vcodec ppm -"));

        let mut ppm = b"P6\n# comment\n2 1\n255\n".to_vec();
        ppm.extend_from_slice(&[255, 0, 0, 0, 255, 0]);
        let (w, h, rgb) = decode_ppm_p6(&ppm).expect("valid ppm p6");
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgb, &[255, 0, 0, 0, 255, 0]);

        let out = Path::new("rec_test_encode.mkv");
        let test_args = build_test_encode_args(&cfg, out, false, 5);
        let test_joined = test_args.join(" ");
        assert!(test_joined.contains("-t 5 -f matroska"));
        assert!(test_joined.contains("rec_test_encode.mkv"));
        assert!(!test_joined.contains("-i pipe:"));
    }

    #[test]
    fn sanitize_hdr_for_monitor_falls_back_on_sdr_desktop_only() {
        let mut cfg = Config::default();
        cfg.capture.mode = "desktop".into();
        cfg.capture.monitor_index = 1;
        cfg.capture.hdr_passthrough = true;

        let (eff_sdr, warn_sdr) = sanitize_hdr_for_monitor(&cfg, false);
        assert!(!eff_sdr.capture.hdr_passthrough);
        assert!(!eff_sdr.capture.hdr_tonemap);
        assert!(warn_sdr.is_some());

        let (eff_hdr, warn_hdr) = sanitize_hdr_for_monitor(&cfg, true);
        assert!(eff_hdr.capture.hdr_passthrough);
        assert!(warn_hdr.is_none());

        cfg.capture.mode = "window".into();
        let (eff_win, warn_win) = sanitize_hdr_for_monitor(&cfg, false);
        assert!(eff_win.capture.hdr_passthrough);
        assert!(warn_win.is_none());
    }

    #[test]
    fn stop_kills_child_before_joining_slow_pipe_threads() {
        let child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "ping -n 6 127.0.0.1 >nul"])
                .stdin(Stdio::piped())
                .spawn()
                .expect("spawn cmd sleep")
        } else {
            std::process::Command::new("sh")
                .args(["-c", "sleep 5"])
                .stdin(Stdio::piped())
                .spawn()
                .expect("spawn sh sleep")
        };

        let mut proc = FfmpegProcess {
            child,
            stats: Arc::new(Mutex::new(ProgressStats::default())),
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stdout_handle: None,
            stderr_handle: None,
            desktop_pipe: Some(WasapiPipe::for_live_test(false, 0.0, -80.0)),
            mic_pipe: Some(WasapiPipe::for_live_test(false, 0.0, -80.0)),
        };

        let start = Instant::now();
        let _ = proc.stop(Duration::from_millis(120)).unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "expected stop() to kill child promptly, took {elapsed:?}"
        );
        assert!(proc.desktop_pipe.is_none());
        assert!(proc.mic_pipe.is_none());
    }

    #[test]
    fn hevc_and_h264_amf_emit_paq_taq_and_non_cqp_preanalysis() {
        for codec in ["hevc_amf", "h264_amf"] {
            let mut cfg = Config::default();
            cfg.audio.enabled = false;
            cfg.video.codec = codec.into();
            cfg.video.preanalysis = true;
            cfg.video.pa_paq_mode = "caq".into();
            cfg.video.pa_taq_mode = 2;

            cfg.video.rate_control = "cqp".into();
            let cqp = build_args(
                &cfg,
                &RunMode::Record {
                    output_path: PathBuf::from("out.mkv"),
                },
            )
            .join(" ");
            assert!(cqp.contains("-pa_paq_mode caq"), "missing pa_paq_mode for {codec}: {cqp}");
            assert!(cqp.contains("-pa_taq_mode 2"), "missing pa_taq_mode for {codec}: {cqp}");
            assert!(!cqp.contains("-preanalysis"), "cqp must omit preanalysis for {codec}: {cqp}");
            assert!(!cqp.contains("-max_b_frames"), "non-av1 must omit max_b_frames for {codec}: {cqp}");
            assert!(!cqp.contains("-aq_mode"), "non-av1 must omit aq_mode for {codec}: {cqp}");

            cfg.video.rate_control = "vbr_peak".into();
            let vbr_hw = build_args(
                &cfg,
                &RunMode::Record {
                    output_path: PathBuf::from("out.mkv"),
                },
            )
            .join(" ");
            assert!(
                !vbr_hw.contains("-preanalysis"),
                "direct GPU frames must omit preanalysis for {codec}: {vbr_hw}"
            );

            let vbr_hwdown = build_args_with_pipe_and_hdr(
                &cfg,
                &RunMode::Record {
                    output_path: PathBuf::from("out.mkv"),
                },
                None,
                None,
                true,
            )
            .join(" ");
            assert!(
                vbr_hwdown.contains("-preanalysis true"),
                "hwdownloaded vbr_peak must emit preanalysis for {codec}: {vbr_hwdown}"
            );
        }
    }
}
