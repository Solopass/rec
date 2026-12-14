use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg_cmd(bin: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Probe media duration in seconds using ffprobe.
pub fn probe_duration_secs(path: &Path) -> Result<f64, String> {
    let out = ffmpeg_cmd("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .map_err(|e| format!("failed to run ffprobe: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let secs: f64 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .map_err(|e| format!("invalid duration from ffprobe: {e}"))?;
    if secs <= 0.0 {
        return Err("media duration is zero".into());
    }
    Ok(secs)
}

/// Probe the number of audio streams in `path` using ffprobe.
pub fn probe_audio_stream_count(path: &Path) -> Result<usize, String> {
    let out = ffmpeg_cmd("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .map_err(|e| format!("failed to run ffprobe: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let count = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    Ok(count)
}

/// Re-encode `input` to fit under `target_mb` (e.g. 10.0 or 25.0 for Discord)
/// using `h264_amf` + MP4 faststart for maximum embed compatibility.
pub fn compress_to_target_mb(input: &Path, target_mb: f64) -> Result<PathBuf, String> {
    let duration = probe_duration_secs(input)?;
    let audio_count = probe_audio_stream_count(input).unwrap_or(1);

    // Leave 10% headroom for MP4 container + VBR overshoot.
    let usable_bits = target_mb * 0.90 * 8.0 * 1024.0 * 1024.0;
    let audio_kbps: u32 = if audio_count == 0 {
        0
    } else if duration > 180.0 {
        64
    } else {
        96
    };
    let total_kbps = usable_bits / (duration * 1000.0);
    let video_kbps_raw = total_kbps - audio_kbps as f64;
    if video_kbps_raw < 150.0 {
        return Err(format!(
            "clip is too long ({duration:.0}s) to fit in {target_mb:.0} MB — trim it first"
        ));
    }
    let video_kbps = video_kbps_raw as u32;
    let max_kbps = (video_kbps as f64 * 1.10) as u32;

    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let mb_tag = target_mb as u32;
    let mut out_path = parent.join(format!("{stem}_{mb_tag}mb.mp4"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = parent.join(format!("{stem}_{mb_tag}mb_{suffix}.mp4"));
        suffix += 1;
    }

    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input);

    if audio_count > 1 {
        let inputs: String = (0..audio_count).map(|i| format!("[0:a:{i}]")).collect();
        let filter = format!(
            "[0:v:0]scale=trunc(iw/2)*2:trunc(ih/2)*2[v];{inputs}amix=inputs={audio_count}:duration=longest:normalize=0,alimiter=limit=0.95:level=false[a]"
        );
        cmd.args(["-filter_complex", &filter, "-map", "[v]", "-map", "[a]"]);
    } else if audio_count == 0 {
        cmd.args([
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-map",
            "0:v:0",
            "-an",
        ]);
    } else {
        cmd.args([
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-map",
            "0:v:0",
            "-map",
            "0:a:0",
        ]);
    }

    cmd.args([
        "-c:v",
        "h264_amf",
        "-rc",
        "vbr_peak",
        "-b:v",
        &format!("{video_kbps}k"),
        "-maxrate",
        &format!("{max_kbps}k"),
        "-bufsize",
        &format!("{}k", max_kbps * 2),
        "-pix_fmt",
        "yuv420p",
    ]);
    if audio_count > 0 {
        cmd.args(["-c:a", "aac", "-b:a", &format!("{audio_kbps}k")]);
    }
    cmd.args(["-movflags", "+faststart"]).arg(&out_path);

    let out = cmd.output().map_err(|e| {
        let _ = std::fs::remove_file(&out_path);
        format!("failed to run ffmpeg compress: {e}")
    })?;

    if !out.status.success() {
        let _ = std::fs::remove_file(&out_path);
        return Err(format!(
            "compress failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out_path)
}

/// Losslessly trim `input` between `start_s` and `end_s` using stream copy.
pub fn trim_clip(input: &Path, start_s: f64, end_s: f64) -> Result<PathBuf, String> {
    if start_s < 0.0 || end_s <= start_s {
        return Err("invalid trim range (end must be greater than start)".into());
    }
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    let ext = input.extension().and_then(|s| s.to_str()).unwrap_or("mkv");
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let mut out_path = parent.join(format!("{stem}_trim.{ext}"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = parent.join(format!("{stem}_trim_{suffix}.{ext}"));
        suffix += 1;
    }

    let out = ffmpeg_cmd("ffmpeg")
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            &format!("{start_s:.3}"),
            "-to",
            &format!("{end_s:.3}"),
            "-i",
        ])
        .arg(input)
        .args(["-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero"])
        .arg(&out_path)
        .output()
        .map_err(|e| {
            let _ = std::fs::remove_file(&out_path);
            format!("failed to run ffmpeg trim: {e}")
        })?;

    if !out.status.success() {
        let _ = std::fs::remove_file(&out_path);
        return Err(format!(
            "trim failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out_path)
}
