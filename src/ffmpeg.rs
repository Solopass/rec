use crate::config::{CaptureConfig, Config, VideoConfig};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

pub struct FfmpegProcess {
    child: Child,
}

impl FfmpegProcess {
    /// Spawn ffmpeg for the given mode and config.
    pub fn spawn(cfg: &Config, mode: RunMode) -> io::Result<Self> {
        let args = build_args(cfg, &mode);
        let child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        Ok(Self { child })
    }

    /// Check if the child has exited without blocking.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Gracefully stop ffmpeg by sending 'q\n' to stdin, falling back to kill after timeout.
    pub fn stop(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        if let Some(status) = self.child.try_wait()? {
            return Ok(status);
        }

        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = stdin.write_all(b"q\n");
            let _ = stdin.flush();
        }

        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                return self.child.wait();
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
pub fn build_args(cfg: &Config, mode: &RunMode) -> Vec<String> {
    let mut args = vec!["-y".to_string(), "-hide_banner".to_string()];

    let filter = build_capture_filter(&cfg.capture);
    args.push("-filter_complex".into());
    args.push(format!("{filter}[v]"));

    let has_audio = cfg.audio.enabled && !cfg.audio.device.trim().is_empty();
    if has_audio {
        args.push("-f".into());
        args.push("dshow".into());
        args.push("-i".into());
        args.push(format!("audio={}", cfg.audio.device.trim()));
    }

    args.push("-map".into());
    args.push("[v]".into());
    if has_audio {
        args.push("-map".into());
        args.push("0:a".into());
    }

    match mode {
        RunMode::Record { output_path } => {
            append_video_args(&mut args, &cfg.video, cfg.video.gop);
            if has_audio {
                append_audio_args(&mut args, &cfg.audio.bitrate, None);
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
            // Use shorter GOP aligned with segment duration so segment cuts stay accurate.
            let replay_gop = (cfg.capture.framerate * (*segment_seconds).min(2)).max(60);
            append_video_args(&mut args, &cfg.video, replay_gop);
            if has_audio {
                append_audio_args(&mut args, &cfg.audio.bitrate, None);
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
            append_video_args(&mut args, &stream_video, cfg.stream.gop);

            if has_audio {
                append_audio_args(&mut args, &cfg.stream.audio_bitrate, Some(48000));
            }

            args.extend([
                "-reconnect".into(),
                "1".into(),
                "-reconnect_streamed".into(),
                "1".into(),
                "-reconnect_delay_max".into(),
                "5".into(),
                "-f".into(),
                "flv".into(),
                rtmp_target.clone(),
            ]);
        }
    }

    args
}

fn build_capture_filter(cap: &CaptureConfig) -> String {
    if cap.mode.eq_ignore_ascii_case("window") {
        let mut opts = vec![
            format!("max_framerate={}", cap.framerate),
            format!("capture_cursor={}", if cap.capture_cursor { 1 } else { 0 }),
        ];
        if !cap.window_exe.trim().is_empty() {
            opts.push(format!("window_exe='{}'", escape_filter_val(cap.window_exe.trim())));
        }
        if !cap.window_title.trim().is_empty() {
            opts.push(format!(
                "window_title='{}'",
                escape_filter_val(cap.window_title.trim())
            ));
        }
        format!("gfxcapture={}", opts.join(":"))
    } else {
        format!(
            "vsrc_amf=monitor_index={}:framerate={}:capture_mode={}",
            cap.monitor_index, cap.framerate, cap.capture_mode
        )
    }
}

fn escape_filter_val(val: &str) -> String {
    val.replace('\\', "\\\\").replace('\'', "\\'")
}

fn append_video_args(args: &mut Vec<String>, v: &VideoConfig, gop: u32) {
    args.extend(["-c:v".into(), v.codec.clone()]);
    args.extend(["-rc".into(), v.rate_control.clone()]);

    if v.rate_control.eq_ignore_ascii_case("cqp") {
        args.extend([
            "-qp_i".into(),
            v.qp_i.to_string(),
            "-qp_p".into(),
            v.qp_p.to_string(),
        ]);
        if v.codec == "av1_amf" {
            args.extend(["-qp_b".into(), v.qp_b.to_string()]);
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

    if v.codec == "av1_amf" {
        args.extend([
            "-max_b_frames".into(),
            v.b_frames.to_string(),
            "-bf".into(),
            v.bf_pattern.to_string(),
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

/// Print DirectShow devices discovered by ffmpeg.
pub fn print_dshow_devices() -> io::Result<()> {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-f", "dshow", "-list_devices", "true", "-i", "dummy"])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines() {
        if line.contains("(audio)") || line.contains("(video)") || line.contains("Alternative name") {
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
        assert!(joined.contains("vsrc_amf=monitor_index=0:framerate=60:capture_mode=keep_framerate[v]"));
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
        assert!(joined.contains("gfxcapture=max_framerate=60:capture_cursor=1:window_exe='^game\\\\.exe$'[v]"));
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
}
