use crate::audio::LoopbackPipe;
use crate::config::{CaptureConfig, Config, VideoConfig};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct ProgressStats {
    pub fps: f64,
    pub bitrate_kbps: f64,
    pub total_bytes: u64,
    pub out_time_ms: u64,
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
    #[allow(unused_mut)]
    let mut cmd = Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

pub struct FfmpegProcess {
    child: Child,
    stats: Arc<Mutex<ProgressStats>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_handle: Option<thread::JoinHandle<()>>,
    _loopback: Option<LoopbackPipe>,
}

impl FfmpegProcess {
    /// Spawn ffmpeg for the given mode and config.
    pub fn spawn(cfg: &Config, mode: RunMode) -> io::Result<Self> {
        validate_capture_config(&cfg.capture)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let loopback = if cfg.audio.enabled && cfg.audio.desktop_loopback {
            let dev = cfg.audio.desktop_device.trim();
            let target = if dev.is_empty() {
                None
            } else {
                Some(dev.to_string())
            };
            Some(LoopbackPipe::start_for_device(target).map_err(|e| io::Error::other(e))?)
        } else {
            None
        };
        let pipe_path = loopback.as_ref().map(|p| p.input_url.as_str());
        let mut args = build_args_with_pipe(cfg, &mode, pipe_path);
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

        if let Some(stdout) = child.stdout.take() {
            let stats_ref = Arc::clone(&stats);
            thread::spawn(move || {
                let reader = BufReader::new(stdout);
                let mut current = ProgressStats::default();
                for line in reader.lines().map_while(Result::ok) {
                    if let Some((k, v)) = line.split_once('=') {
                        match k.trim() {
                            "fps" => {
                                if let Ok(val) = v.trim().parse::<f64>() {
                                    current.fps = val;
                                }
                            }
                            "total_size" => {
                                if let Ok(val) = v.trim().parse::<u64>() {
                                    current.total_bytes = val;
                                }
                            }
                            "out_time_us" => {
                                if let Ok(val) = v.trim().parse::<u64>() {
                                    current.out_time_ms = val / 1000;
                                }
                            }
                            "bitrate" => {
                                let cleaned = v.trim().trim_end_matches("kbits/s");
                                if let Ok(val) = cleaned.parse::<f64>() {
                                    current.bitrate_kbps = val;
                                }
                            }
                            "progress" => {
                                if let Ok(mut guard) = stats_ref.lock() {
                                    *guard = current.clone();
                                }
                            }
                            _ => {}
                        }
                    }
                }
            });
        }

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
            stderr_handle,
            _loopback: loopback,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn audio_peak_db(&self) -> Option<f32> {
        self._loopback.as_ref().map(|p| p.take_peak_db())
    }

    pub fn take_audio_error(&self) -> Option<String> {
        self._loopback.as_ref().and_then(|p| p.take_error())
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

    fn join_stderr(&mut self) {
        if let Some(h) = self.stderr_handle.take() {
            let _ = h.join();
        }
    }

    /// Check if the child has exited without blocking.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let res = self.child.try_wait()?;
        if res.is_some() {
            self.join_stderr();
        }
        Ok(res)
    }

    /// Gracefully stop ffmpeg by sending 'q\n' to stdin, falling back to kill after timeout.
    pub fn stop(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        if let Some(status) = self.child.try_wait()? {
            self.join_stderr();
            return Ok(status);
        }

        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = stdin.write_all(b"q\n");
            let _ = stdin.flush();
        }
        // Close WASAPI loopback stream so FFmpeg sees clean audio EOF immediately.
        self._loopback.take();

        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.join_stderr();
                return Ok(status);
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let status = self.child.wait()?;
                self.join_stderr();
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(50));
        }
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
    let pipe = if cfg.audio.enabled && cfg.audio.desktop_loopback {
        Some("tcp://127.0.0.1:<port>")
    } else {
        None
    };
    build_args_with_pipe(cfg, mode, pipe)
}

pub fn build_args_with_pipe(
    cfg: &Config,
    mode: &RunMode,
    loopback_pipe: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["-y".to_string(), "-hide_banner".to_string()];

    let filter = build_capture_filter(&cfg.capture);
    let has_loopback = cfg.audio.enabled && loopback_pipe.is_some();
    let has_mic = cfg.audio.enabled && !cfg.audio.mic_muted && !cfg.audio.device.trim().is_empty();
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

    if has_mic {
        args.extend([
            "-thread_queue_size".into(),
            "512".into(),
            "-rtbufsize".into(),
            "100M".into(),
            "-f".into(),
            "dshow".into(),
            "-i".into(),
            format!("audio={}", cfg.audio.device.trim()),
        ]);
    }

    let mut filter_parts = vec![format!("{filter}[v]")];
    let mut desk_filters = Vec::new();
    if has_loopback && cfg.audio.desktop_gain_db.abs() > 0.05 {
        desk_filters.push(format!("volume={:.1}dB", cfg.audio.desktop_gain_db));
    }

    let mut mic_filters = Vec::new();
    if cfg.audio.mic_denoise {
        mic_filters.push("afftdn=nf=-25".to_string());
    }
    if cfg.audio.mic_speaker_gate {
        mic_filters.push("agate=threshold=0.015:ratio=6:attack=10:release=200".to_string());
    }
    if cfg.audio.mic_gain_db.abs() > 0.05 {
        mic_filters.push(format!("volume={:.1}dB", cfg.audio.mic_gain_db));
    }
    if separate {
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
            "[0:a]{}[a0];{mic_filter_in}aresample=48000:async=1:first_pts=0[a1];[a0][a1]amix=inputs=2:duration=first:dropout_transition=0:normalize=0{limiter}[a]",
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

    match mode {
        RunMode::Record { output_path } => {
            append_video_args(&mut args, &cfg.video, cfg.video.gop);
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
            let replay_gop = (cfg.capture.framerate * gop_secs).max(1);
            append_video_args(&mut args, &cfg.video, replay_gop);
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
                segment_seconds.to_string(),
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
            append_video_args(&mut args, &stream_video, cfg.stream.gop);

            if has_audio {
                append_audio_args(&mut args, &cfg.stream.audio_bitrate, Some(48000));
            }

            args.extend(["-f".into(), "flv".into(), rtmp_target.clone()]);
        }
    }

    args
}

fn validate_capture_config(cap: &CaptureConfig) -> Result<(), String> {
    if cap.mode.eq_ignore_ascii_case("window")
        && cap.window_exe.trim().is_empty()
        && cap.window_title.trim().is_empty()
    {
        return Err("window capture mode requires window_exe or window_title".into());
    }
    Ok(())
}

fn build_capture_filter(cap: &CaptureConfig) -> String {
    let base = if cap.mode.eq_ignore_ascii_case("window") {
        let mut opts = vec![
            format!("max_framerate={}", cap.framerate),
            format!("capture_cursor={}", if cap.capture_cursor { 1 } else { 0 }),
            "width=-8".to_string(),
            "height=-8".to_string(),
        ];
        if cap.hdr_tonemap {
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
    } else if cap.hdr_tonemap {
        format!(
            "gfxcapture=monitor_idx={}:max_framerate={}:capture_cursor={}:output_fmt=16bit",
            cap.monitor_index,
            cap.framerate,
            if cap.capture_cursor { 1 } else { 0 }
        )
    } else {
        format!(
            "vsrc_amf=monitor_index={}:framerate={}:capture_mode={}",
            cap.monitor_index, cap.framerate, cap.capture_mode
        )
    };

    if cap.hdr_tonemap {
        format!(
            "{base},hwdownload,zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=nv12"
        )
    } else {
        base
    }
}

fn escape_filter_val(val: &str) -> String {
    val.replace('\\', "\\\\")
        .replace(':', "\\:")
        .replace('\'', r"'\\\''")
}

fn append_video_args(args: &mut Vec<String>, v: &VideoConfig, gop: u32) {
    args.extend(["-c:v".into(), v.codec.clone()]);
    args.extend(["-rc".into(), v.rate_control.clone()]);

    let is_av1 = v.codec.eq_ignore_ascii_case("av1_amf");
    if v.rate_control.eq_ignore_ascii_case("cqp") {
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
            v.bitrate.clone(),
            "-maxrate".into(),
            v.max_bitrate.clone(),
            "-bufsize".into(),
            v.bufsize.clone(),
        ]);
        if v.preencode {
            args.extend(["-preencode".into(), "true".into()]);
        }
    }

    args.extend(["-g".into(), gop.to_string()]);

    if is_av1 {
        args.extend([
            "-max_b_frames".into(),
            v.b_frames.to_string(),
            "-bf".into(),
            v.bf_pattern.min(v.b_frames).to_string(),
            "-aq_mode".into(),
            v.aq_mode.clone(),
            "-pa_paq_mode".into(),
            v.pa_paq_mode.clone(),
            "-pa_taq_mode".into(),
            v.pa_taq_mode.to_string(),
        ]);
        if v.preanalysis {
            args.extend(["-preanalysis".into(), "true".into()]);
        }
    }

    if v.high_motion_boost {
        args.extend(["-high_motion_quality_boost_enable".into(), "true".into()]);
    }
}

fn append_audio_args(args: &mut Vec<String>, bitrate: &str, sample_rate: Option<u32>) {
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), bitrate.into()]);
    if let Some(sr) = sample_rate {
        args.extend(["-ar".into(), sr.to_string()]);
    }
}

/// List DirectShow audio input device names discovered by ffmpeg.
pub fn list_dshow_audio_devices() -> Vec<String> {
    let Ok(output) = ffmpeg_command()
        .args([
            "-hide_banner",
            "-f",
            "dshow",
            "-list_devices",
            "true",
            "-i",
            "dummy",
        ])
        .output()
    else {
        return Vec::new();
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut devices = Vec::new();
    for line in stderr.lines() {
        if line.contains("(audio)") {
            if let Some(start) = line.find('"') {
                if let Some(end) = line[start + 1..].find('"') {
                    devices.push(line[start + 1..start + 1 + end].to_string());
                }
            }
        }
    }
    devices
}

/// Format the exact ffmpeg command line for the current Record config.
pub fn format_command_preview(cfg: &Config) -> String {
    let args = build_args(
        cfg,
        &RunMode::Record {
            output_path: cfg.resolve_dir(&cfg.output.record_dir).join("preview.mkv"),
        },
    );
    let quoted: Vec<String> = args
        .into_iter()
        .map(|a| {
            let needs_quote = a.chars().any(|c| {
                c.is_whitespace()
                    || matches!(
                        c,
                        ';' | '[' | ']' | '<' | '>' | '&' | '|' | '^' | '(' | ')' | '"'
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

fn build_screenshot_filter(cap: &CaptureConfig) -> String {
    let base = if cap.mode.eq_ignore_ascii_case("window") {
        let mut opts = vec![
            format!("max_framerate={}", cap.framerate),
            format!("capture_cursor={}", if cap.capture_cursor { 1 } else { 0 }),
            "width=-8".to_string(),
            "height=-8".to_string(),
        ];
        if cap.hdr_tonemap {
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
            format!("max_framerate={}", cap.framerate),
            format!("capture_cursor={}", if cap.capture_cursor { 1 } else { 0 }),
        ];
        if cap.hdr_tonemap {
            opts.push("output_fmt=16bit".to_string());
        }
        format!("gfxcapture={}", opts.join(":"))
    };

    if cap.hdr_tonemap {
        format!(
            "{base},hwdownload,zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=rgb24[v]"
        )
    } else {
        format!("{base},hwdownload,format=bgra,format=rgb24[v]")
    }
}

/// Capture a single PNG screenshot using the configured capture source.
pub fn take_screenshot(cfg: &Config, out: Option<PathBuf>) -> Result<PathBuf, String> {
    validate_capture_config(&cfg.capture)?;
    let out_path = match out {
        Some(p) => {
            if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
            }
            p
        }
        None => {
            let dir = cfg.resolve_dir(&cfg.output.screenshot_dir);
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

    let filter = build_screenshot_filter(&cfg.capture);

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
        .output()
        .map_err(|e| format!("failed to run ffmpeg: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("screenshot failed: {}", err.trim()));
    }
    Ok(out_path)
}

/// Print DirectShow devices discovered by ffmpeg.
pub fn print_dshow_devices() -> io::Result<()> {
    let output = ffmpeg_command()
        .args([
            "-hide_banner",
            "-f",
            "dshow",
            "-list_devices",
            "true",
            "-i",
            "dummy",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines() {
        if line.contains("(audio)") || line.contains("(video)") || line.contains("Alternative name")
        {
            println!("{line}");
        }
    }
    Ok(())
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
        assert!(
            joined.contains("vsrc_amf=monitor_index=0:framerate=60:capture_mode=keep_framerate[v]")
        );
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
        assert!(joined.contains("gfxcapture=max_framerate=60:capture_cursor=1:width=-8:height=-8:window_exe='^game\\\\.exe$'[v]"));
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
        );
        let joined = args.join(" ");
        assert!(
            joined.contains(
                "[1:a]afftdn=nf=-25,volume=3.0dB,aresample=48000:async=1:first_pts=0[mic]"
            )
        );
        assert!(joined.contains("-map [v] -map 0:a -map [mic]"));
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
        );
        let joined = args.join(" ");
        assert!(joined.contains("[1:a]aresample=48000:async=1:first_pts=0[mic]"));
        assert!(joined.contains("-map [v] -map 0:a -map [mic]"));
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
        );
        let joined = args.join(" ");
        assert!(
            joined.contains(
                "[0:a]aresample=48000:async=1:first_pts=0[a0];[1:a]aresample=48000:async=1:first_pts=0[a1];[a0][a1]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=false[a]"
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
    fn desktop_gain_and_speaker_gate_filters_applied() {
        let mut cfg = Config::default();
        cfg.audio.enabled = true;
        cfg.audio.desktop_loopback = true;
        cfg.audio.desktop_gain_db = -3.0;
        cfg.audio.separate_tracks = true;
        cfg.audio.device = "USB Mic".into();
        cfg.audio.mic_speaker_gate = true;
        let args = build_args_with_pipe(
            &cfg,
            &RunMode::Record {
                output_path: PathBuf::from("recordings/gate.mkv"),
            },
            Some("tcp://127.0.0.1:9999"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("[0:a]volume=-3.0dB[desk]"));
        assert!(joined.contains("[1:a]agate=threshold=0.015:ratio=6:attack=10:release=200"));
        assert!(joined.contains("-map [v] -map [desk] -map [mic]"));
    }
}
