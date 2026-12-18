use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioTrackSelect {
    #[default]
    All,
    DesktopOnly,
    MicOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportAspect {
    #[default]
    Original,
    VerticalCrop,
    VerticalBlurPillarbox,
}

impl ExportAspect {
    pub fn label(self) -> &'static str {
        match self {
            ExportAspect::Original => "Original",
            ExportAspect::VerticalCrop => "9:16 Crop",
            ExportAspect::VerticalBlurPillarbox => "9:16 Blur",
        }
    }

    pub fn filename_tag(self) -> &'static str {
        match self {
            ExportAspect::Original => "",
            ExportAspect::VerticalCrop | ExportAspect::VerticalBlurPillarbox => "_9x16",
        }
    }

    fn uses_complex_filter(self) -> bool {
        matches!(self, ExportAspect::VerticalBlurPillarbox)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimatedFormat {
    Gif,
    Webp,
}

impl AnimatedFormat {
    pub fn ext(self) -> &'static str {
        match self {
            AnimatedFormat::Gif => "gif",
            AnimatedFormat::Webp => "webp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AnimatedFormat::Gif => "GIF",
            AnimatedFormat::Webp => "WebP",
        }
    }
}

/// Combined audio + video-aspect options for clip exports.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ExportOptions {
    pub audio: AudioExportOptions,
    pub aspect: ExportAspect,
}

impl From<AudioTrackSelect> for ExportOptions {
    fn from(track_select: AudioTrackSelect) -> Self {
        Self {
            audio: AudioExportOptions::from(track_select),
            aspect: ExportAspect::Original,
        }
    }
}

impl From<AudioExportOptions> for ExportOptions {
    fn from(audio: AudioExportOptions) -> Self {
        Self {
            audio,
            aspect: ExportAspect::Original,
        }
    }
}

/// Audio processing options applied when exporting clips.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioExportOptions {
    pub track_select: AudioTrackSelect,
    /// Relative balance in dB (`-12.0..=+12.0`): positive favors Mic, negative favors Desktop.
    pub track_balance_db: f32,
    /// Apply EBU R128 `-14 LUFS` loudness normalization (`loudnorm=I=-14:TP=-1.5:LRA=11`).
    pub normalize_lufs: bool,
}

impl From<AudioTrackSelect> for AudioExportOptions {
    fn from(track_select: AudioTrackSelect) -> Self {
        Self {
            track_select,
            ..Default::default()
        }
    }
}

impl AudioExportOptions {
    pub fn clamped_balance_db(self) -> f32 {
        if self.track_balance_db.is_finite() {
            self.track_balance_db.clamp(-12.0, 12.0)
        } else {
            0.0
        }
    }

    pub fn needs_trim_audio_reencode(self) -> bool {
        self.normalize_lufs
            || (self.track_select == AudioTrackSelect::All
                && self.clamped_balance_db().abs() >= 0.05)
    }
}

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
    if !secs.is_finite() || secs <= 0.0 {
        return Err("media duration is invalid or zero".into());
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

/// Compute target `(video_kbps, audio_kbps)` to fit `duration` seconds under decimal `target_mb`.
pub fn compute_target_bitrates(
    target_mb: f64,
    duration: f64,
    audio_count: usize,
) -> Result<(u32, u32), String> {
    if !target_mb.is_finite() || target_mb <= 0.0 {
        return Err("invalid target size".into());
    }
    if !duration.is_finite() || duration <= 0.0 {
        return Err("media duration is invalid or zero".into());
    }

    // Target decimal MB with 12% headroom so output stays safely under Discord's byte cap.
    let usable_bits = target_mb * 0.88 * 8.0 * 1_000_000.0;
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
    let video_kbps = (video_kbps_raw.min(50_000.0)) as u32;
    Ok((video_kbps, audio_kbps))
}

const LOUDNORM_FILTER: &str = "loudnorm=I=-14:TP=-1.5:LRA=11";
const VERTICAL_CROP_EXPR: &str = "crop=w='min(iw,trunc(ih*9/16/2)*2)':h='min(ih,trunc(iw*16/9/2)*2)':x='(iw-ow)/2':y='(ih-oh)/2'";
const VERTICAL_CROP_FILTER: &str = "crop=w='min(iw,trunc(ih*9/16/2)*2)':h='min(ih,trunc(iw*16/9/2)*2)':x='(iw-ow)/2':y='(ih-oh)/2',scale=1080:1920:flags=lanczos";

fn simple_video_filter(aspect: ExportAspect) -> &'static str {
    match aspect {
        ExportAspect::Original => "scale=trunc(iw/2)*2:trunc(ih/2)*2",
        ExportAspect::VerticalCrop => VERTICAL_CROP_FILTER,
        ExportAspect::VerticalBlurPillarbox => "",
    }
}

fn complex_video_chain(aspect: ExportAspect) -> String {
    match aspect {
        ExportAspect::Original => "[0:v:0]scale=trunc(iw/2)*2:trunc(ih/2)*2[v]".to_string(),
        ExportAspect::VerticalCrop => format!("[0:v:0]{VERTICAL_CROP_FILTER}[v]"),
        ExportAspect::VerticalBlurPillarbox => {
            "[0:v:0]split=2[fg][bg];[bg]scale=270:480:force_original_aspect_ratio=increase,crop=270:480,boxblur=10:2,scale=1080:1920:flags=bilinear[bg_out];[fg]scale=1080:1920:force_original_aspect_ratio=decrease:flags=lanczos[fg_out];[bg_out][fg_out]overlay=(W-w)/2:(H-h)/2[v]".to_string()
        }
    }
}

fn single_audio_stream_spec(audio_count: usize, track_select: AudioTrackSelect) -> &'static str {
    match track_select {
        AudioTrackSelect::All | AudioTrackSelect::DesktopOnly => "0:a:0?",
        AudioTrackSelect::MicOnly => {
            if audio_count >= 2 {
                "0:a:1?"
            } else {
                "0:a:0?"
            }
        }
    }
}

fn single_audio_filter_label(audio_count: usize, track_select: AudioTrackSelect) -> &'static str {
    match track_select {
        AudioTrackSelect::All | AudioTrackSelect::DesktopOnly => "0:a:0",
        AudioTrackSelect::MicOnly => {
            if audio_count >= 2 {
                "0:a:1"
            } else {
                "0:a:0"
            }
        }
    }
}

/// Build the `-filter_complex` audio mixing chain (yielding `[a]`) when combining 2+ streams.
fn build_multitrack_audio_filter(audio_count: usize, opts: AudioExportOptions) -> String {
    let balance = opts.clamped_balance_db();
    let apply_balance = balance.abs() >= 0.05;
    let desk_db = -balance * 0.5;
    let mic_db = balance * 0.5;

    let mut stage_defs = Vec::new();
    let mut mix_inputs = String::new();
    for i in 0..audio_count {
        if apply_balance && i == 0 {
            stage_defs.push(format!("[0:a:0]volume={desk_db:.2}dB[a0]"));
            mix_inputs.push_str("[a0]");
        } else if apply_balance && i == 1 {
            stage_defs.push(format!("[0:a:1]volume={mic_db:.2}dB[a1]"));
            mix_inputs.push_str("[a1]");
        } else {
            mix_inputs.push_str(&format!("[0:a:{i}]"));
        }
    }
    let norm = if opts.normalize_lufs {
        format!(",{LOUDNORM_FILTER}")
    } else {
        String::new()
    };
    let prefix = if stage_defs.is_empty() {
        String::new()
    } else {
        format!("{};", stage_defs.join(";"))
    };
    format!(
        "{prefix}{mix_inputs}amix=inputs={audio_count}:duration=longest:normalize=0,alimiter=limit=0.95:level=false{norm}[a]"
    )
}

/// Build FFmpeg video/audio filter and `-map` args for `compress_to_target_mb` and re-encoded trims.
/// Returns `(args, has_audio_stream)`.
pub(crate) fn compress_audio_args(
    audio_count: usize,
    opts: impl Into<ExportOptions>,
) -> (Vec<String>, bool) {
    let opts = opts.into();
    let audio = opts.audio;
    let aspect = opts.aspect;

    if audio_count == 0 {
        let mut args = if aspect.uses_complex_filter() {
            vec![
                "-filter_complex".into(),
                complex_video_chain(aspect),
                "-map".into(),
                "[v]".into(),
            ]
        } else {
            vec![
                "-vf".into(),
                simple_video_filter(aspect).into(),
                "-map".into(),
                "0:v:0".into(),
            ]
        };
        args.push("-an".into());
        return (args, false);
    }

    let mix_multi = audio.track_select == AudioTrackSelect::All && audio_count > 1;
    if mix_multi || aspect.uses_complex_filter() {
        let mut graph = complex_video_chain(aspect);
        let a_map = if mix_multi {
            let audio_chain = build_multitrack_audio_filter(audio_count, audio);
            graph.push(';');
            graph.push_str(&audio_chain);
            "[a]"
        } else if audio.normalize_lufs {
            let src = single_audio_filter_label(audio_count, audio.track_select);
            graph.push_str(&format!(";[{src}]{LOUDNORM_FILTER}[a]"));
            "[a]"
        } else {
            single_audio_stream_spec(audio_count, audio.track_select)
        };
        return (
            vec![
                "-filter_complex".into(),
                graph,
                "-map".into(),
                "[v]".into(),
                "-map".into(),
                a_map.into(),
            ],
            true,
        );
    }

    let a_map = single_audio_stream_spec(audio_count, audio.track_select);
    let mut args = vec![
        "-vf".into(),
        simple_video_filter(aspect).into(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        a_map.into(),
    ];
    if audio.normalize_lufs {
        args.push("-af".into());
        args.push(LOUDNORM_FILTER.into());
    }
    (args, true)
}

/// Build FFmpeg `-map` arguments for lossless `trim_clip`.
pub(crate) fn trim_map_args(
    audio_count: usize,
    track_select: AudioTrackSelect,
) -> Vec<&'static str> {
    match track_select {
        AudioTrackSelect::All => vec!["-map", "0"],
        AudioTrackSelect::DesktopOnly | AudioTrackSelect::MicOnly => {
            vec![
                "-map",
                "0:v:0",
                "-map",
                single_audio_stream_spec(audio_count, track_select),
            ]
        }
    }
}

/// Build FFmpeg `-map` arguments for lossless `remux_to_mp4`.
pub(crate) fn remux_map_args(
    audio_count: usize,
    track_select: AudioTrackSelect,
) -> Vec<&'static str> {
    match track_select {
        AudioTrackSelect::All => vec!["-map", "0:v:0", "-map", "0:a?"],
        AudioTrackSelect::DesktopOnly | AudioTrackSelect::MicOnly => {
            vec![
                "-map",
                "0:v:0",
                "-map",
                single_audio_stream_spec(audio_count, track_select),
            ]
        }
    }
}

fn build_compress_cmd(
    input: &Path,
    out_path: &Path,
    audio_count: usize,
    opts: ExportOptions,
    video_kbps: u32,
    audio_kbps: u32,
    use_x264: bool,
) -> Command {
    let max_kbps = (video_kbps as f64 * 1.10) as u32;
    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input);

    let (map_args, has_audio) = compress_audio_args(audio_count, opts);
    cmd.args(&map_args);

    if use_x264 {
        cmd.args(["-c:v", "libx264", "-preset", "veryfast"]);
    } else {
        cmd.args(["-c:v", "h264_amf", "-rc", "vbr_peak"]);
    }

    cmd.args([
        "-b:v",
        &format!("{video_kbps}k"),
        "-maxrate",
        &format!("{max_kbps}k"),
        "-bufsize",
        &format!("{}k", max_kbps.saturating_mul(2)),
        "-pix_fmt",
        "yuv420p",
    ]);
    if has_audio {
        cmd.args([
            "-c:a",
            "aac",
            "-b:a",
            &format!("{audio_kbps}k"),
            "-ar",
            "48000",
        ]);
    }
    cmd.args(["-movflags", "+faststart", "-nostats", "-progress", "pipe:1"])
        .arg(out_path);
    cmd
}

#[allow(clippy::too_many_arguments)]
fn encode_with_fallback(
    input: &Path,
    out_path: &Path,
    audio_count: usize,
    opts: ExportOptions,
    video_kbps: u32,
    audio_kbps: u32,
    duration_s: f64,
    cancel: &AtomicBool,
    progress: Option<&Arc<AtomicU32>>,
) -> Result<(), String> {
    if let Some(p) = progress {
        p.store(0.0f32.to_bits(), Ordering::Relaxed);
    }
    let amf_cmd = build_compress_cmd(
        input,
        out_path,
        audio_count,
        opts,
        video_kbps,
        audio_kbps,
        false,
    );
    match run_cancellable_ffmpeg(amf_cmd, out_path, "compress", duration_s, cancel, progress) {
        Ok(()) => Ok(()),
        Err(amf_err) => {
            if cancel.load(Ordering::Relaxed) {
                return Err(amf_err);
            }
            if let Some(p) = progress {
                p.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
            let x264_cmd = build_compress_cmd(
                input,
                out_path,
                audio_count,
                opts,
                video_kbps,
                audio_kbps,
                true,
            );
            run_cancellable_ffmpeg(x264_cmd, out_path, "compress", duration_s, cancel, progress)
                .map_err(|x_err| format_fallback_error(&amf_err, x_err, cancel))
        }
    }
}

fn format_fallback_error(amf_err: &str, x_err: String, cancel: &AtomicBool) -> String {
    if cancel.load(Ordering::Relaxed) {
        x_err
    } else {
        format!("{amf_err}; libx264 fallback failed: {x_err}")
    }
}

/// Format a target megabyte value cleanly for filenames and progress labels.
pub(crate) fn format_target_mb(target_mb: f64) -> String {
    if !target_mb.is_finite() || target_mb <= 0.0 {
        return "1".into();
    }
    let tenths = (target_mb * 10.0).round().max(1.0) as u64;
    if tenths.is_multiple_of(10) {
        format!("{}", tenths / 10)
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

fn compute_retry_video_kbps(video_kbps: u32, max_bytes: u64, actual_bytes: u64) -> Option<u32> {
    if actual_bytes <= max_bytes || video_kbps <= 150 {
        return None;
    }
    let proportional =
        ((video_kbps as f64) * (max_bytes as f64 / actual_bytes as f64) * 0.90) as u32;
    let retry = proportional.min(video_kbps * 80 / 100).max(150);
    (retry < video_kbps).then_some(retry)
}

/// Re-encode `input` to fit under `target_mb` (e.g. 10.0 or 25.0 for Discord)
/// using `h264_amf` (falling back to `libx264`) + MP4 faststart for maximum embed compatibility.
pub fn compress_to_target_mb(
    input: &Path,
    target_mb: f64,
    export_opts: impl Into<ExportOptions>,
    cancel: &AtomicBool,
    progress: Option<&Arc<AtomicU32>>,
) -> Result<PathBuf, String> {
    let opts = export_opts.into();
    if !target_mb.is_finite() || target_mb <= 0.0 {
        return Err("invalid target size".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("compress cancelled".into());
    }
    let duration = probe_duration_secs(input)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("compress cancelled".into());
    }
    let audio_count = probe_audio_stream_count(input).unwrap_or(1);
    let (video_kbps, audio_kbps) = compute_target_bitrates(target_mb, duration, audio_count)?;

    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    let parent = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mb_tag = format_target_mb(target_mb);
    let aspect_tag = opts.aspect.filename_tag();
    let mut out_path = parent.join(format!("{stem}{aspect_tag}_{mb_tag}mb.mp4"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = parent.join(format!("{stem}{aspect_tag}_{mb_tag}mb_{suffix}.mp4"));
        suffix += 1;
    }

    encode_with_fallback(
        input,
        &out_path,
        audio_count,
        opts,
        video_kbps,
        audio_kbps,
        duration,
        cancel,
        progress,
    )?;

    let max_bytes = (target_mb * 990_000.0) as u64;
    let actual_bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    if let Some(retry_kbps) = compute_retry_video_kbps(video_kbps, max_bytes, actual_bytes) {
        encode_with_fallback(
            input,
            &out_path,
            audio_count,
            opts,
            retry_kbps,
            audio_kbps,
            duration,
            cancel,
            progress,
        )?;
    }
    Ok(out_path)
}

/// Losslessly remux `input` (e.g. `.mkv`) to `.mp4` using `-c copy` and `-movflags +faststart`.
pub fn remux_to_mp4(
    input: &Path,
    track_select: AudioTrackSelect,
    cancel: &AtomicBool,
    progress: Option<&Arc<AtomicU32>>,
) -> Result<PathBuf, String> {
    if input.as_os_str().is_empty() {
        return Err("invalid input path".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("remux cancelled".into());
    }
    let duration = probe_duration_secs(input).unwrap_or(0.0);
    if cancel.load(Ordering::Relaxed) {
        return Err("remux cancelled".into());
    }
    let audio_count = if track_select == AudioTrackSelect::MicOnly {
        probe_audio_stream_count(input).unwrap_or(1)
    } else {
        1
    };

    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    let parent = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut out_path = parent.join(format!("{stem}.mp4"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = parent.join(format!("{stem}_{suffix}.mp4"));
        suffix += 1;
    }

    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(remux_map_args(audio_count, track_select))
        .args([
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            "-nostats",
            "-progress",
            "pipe:1",
        ])
        .arg(&out_path);

    run_cancellable_ffmpeg(cmd, &out_path, "remux", duration, cancel, progress)?;
    Ok(out_path)
}

pub(crate) fn validate_trim_range(start_s: f64, end_s: f64) -> Result<(), String> {
    if !start_s.is_finite()
        || !end_s.is_finite()
        || start_s < 0.0
        || (end_s * 1000.0).round() <= (start_s * 1000.0).round()
    {
        return Err("invalid trim range (end must be greater than start)".into());
    }
    Ok(())
}

/// Trim `input` between `start_s` and `end_s`.
/// Uses pure `-c copy` unless audio normalization/balance or 9:16 aspect transform is requested.
pub fn trim_clip(
    input: &Path,
    start_s: f64,
    end_s: f64,
    export_opts: impl Into<ExportOptions>,
    cancel: &AtomicBool,
    progress: Option<&Arc<AtomicU32>>,
) -> Result<PathBuf, String> {
    let opts = export_opts.into();
    let audio = opts.audio;
    validate_trim_range(start_s, end_s)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("trim cancelled".into());
    }
    let reencode_video = opts.aspect != ExportAspect::Original;
    let wants_audio_fx = audio.needs_trim_audio_reencode();
    let audio_count =
        if reencode_video || wants_audio_fx || audio.track_select == AudioTrackSelect::MicOnly {
            probe_audio_stream_count(input).unwrap_or(1)
        } else {
            1
        };
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    let ext = if reencode_video {
        "mp4"
    } else {
        input.extension().and_then(|s| s.to_str()).unwrap_or("mkv")
    };
    let aspect_tag = opts.aspect.filename_tag();
    let parent = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut out_path = parent.join(format!("{stem}_trim{aspect_tag}.{ext}"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = parent.join(format!("{stem}_trim{aspect_tag}_{suffix}.{ext}"));
        suffix += 1;
    }

    let dur = (end_s - start_s).max(0.001);
    if reencode_video {
        let build_trim_video_cmd = |use_x264: bool| -> Command {
            let mut cmd = ffmpeg_cmd("ffmpeg");
            cmd.args([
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
            .arg(input);
            let (map_args, has_audio) = compress_audio_args(audio_count, opts);
            cmd.args(&map_args);
            if use_x264 {
                cmd.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "18"]);
            } else {
                cmd.args([
                    "-c:v", "h264_amf", "-rc", "cqp", "-qp_i", "20", "-qp_p", "22",
                ]);
            }
            cmd.args(["-pix_fmt", "yuv420p"]);
            if has_audio {
                cmd.args(["-c:a", "aac", "-b:a", "192k", "-ar", "48000"]);
            }
            cmd.args([
                "-movflags",
                "+faststart",
                "-avoid_negative_ts",
                "make_zero",
                "-nostats",
                "-progress",
                "pipe:1",
            ])
            .arg(&out_path);
            cmd
        };
        return match run_cancellable_ffmpeg(
            build_trim_video_cmd(false),
            &out_path,
            "trim",
            dur,
            cancel,
            progress,
        ) {
            Ok(()) => Ok(out_path),
            Err(amf_err) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(amf_err);
                }
                if let Some(p) = progress {
                    p.store(0.0f32.to_bits(), Ordering::Relaxed);
                }
                run_cancellable_ffmpeg(
                    build_trim_video_cmd(true),
                    &out_path,
                    "trim",
                    dur,
                    cancel,
                    progress,
                )
                .map(|()| out_path)
                .map_err(|x_err| format_fallback_error(&amf_err, x_err, cancel))
            }
        };
    }

    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args([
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
    .arg(input);

    let reencode_audio = wants_audio_fx
        && audio_count > 0
        && (audio.normalize_lufs
            || (audio.track_select == AudioTrackSelect::All && audio_count > 1));

    if reencode_audio {
        cmd.args(["-c:v", "copy"]);
        if audio.track_select == AudioTrackSelect::All && audio_count > 1 {
            let audio_chain = build_multitrack_audio_filter(audio_count, audio);
            cmd.args([
                "-filter_complex",
                &audio_chain,
                "-map",
                "0:v:0",
                "-map",
                "[a]",
            ]);
        } else {
            let a_map = single_audio_stream_spec(audio_count, audio.track_select);
            cmd.args(["-map", "0:v:0", "-map", a_map]);
            if audio.normalize_lufs {
                cmd.args(["-af", LOUDNORM_FILTER]);
            }
        }
        cmd.args(["-c:a", "aac", "-b:a", "192k", "-ar", "48000"]);
    } else {
        cmd.args(trim_map_args(audio_count, audio.track_select))
            .args(["-c", "copy"]);
    }
    if ext.eq_ignore_ascii_case("mp4") {
        cmd.args(["-movflags", "+faststart"]);
    }

    cmd.args([
        "-avoid_negative_ts",
        "make_zero",
        "-nostats",
        "-progress",
        "pipe:1",
    ])
    .arg(&out_path);

    run_cancellable_ffmpeg(cmd, &out_path, "trim", dur, cancel, progress)?;
    Ok(out_path)
}

/// Build the FFmpeg video filtergraph for `export_animated` (returns `(flag, value, map_label)`).
pub(crate) fn animated_filter_args(
    format: AnimatedFormat,
    aspect: ExportAspect,
) -> (&'static str, String, Option<&'static str>) {
    let base_chain = match aspect {
        ExportAspect::Original => {
            "fps=15,scale='min(640,iw)':-2:flags=lanczos".to_string()
        }
        ExportAspect::VerticalCrop => {
            format!("fps=15,{VERTICAL_CROP_EXPR},scale=360:640:flags=lanczos")
        }
        ExportAspect::VerticalBlurPillarbox => {
            "[0:v:0]fps=15,split=2[fg][bg];[bg]scale=90:160:force_original_aspect_ratio=increase,crop=90:160,boxblur=4:2,scale=360:640:flags=bilinear[bg_out];[fg]scale=360:640:force_original_aspect_ratio=decrease:flags=lanczos[fg_out];[bg_out][fg_out]overlay=(W-w)/2:(H-h)/2[prep]".to_string()
        }
    };

    match (format, aspect) {
        (AnimatedFormat::Gif, ExportAspect::VerticalBlurPillarbox) => (
            "-filter_complex",
            format!(
                "{base_chain};[prep]split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3[out]"
            ),
            Some("[out]"),
        ),
        (AnimatedFormat::Gif, _) => (
            "-vf",
            format!(
                "{base_chain},split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3"
            ),
            None,
        ),
        (AnimatedFormat::Webp, ExportAspect::VerticalBlurPillarbox) => {
            ("-filter_complex", base_chain, Some("[prep]"))
        }
        (AnimatedFormat::Webp, _) => ("-vf", base_chain, None),
    }
}

/// Export `[start_s, end_s]` from `input` as an animated GIF (palettegen/paletteuse) or animated WebP.
pub fn export_animated(
    input: &Path,
    start_s: f64,
    end_s: f64,
    format: AnimatedFormat,
    aspect: ExportAspect,
    cancel: &AtomicBool,
    progress: Option<&Arc<AtomicU32>>,
) -> Result<PathBuf, String> {
    if input.as_os_str().is_empty() {
        return Err("invalid input path".into());
    }
    validate_trim_range(start_s, end_s)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(format!("{} export cancelled", format.label()));
    }

    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    let ext = format.ext();
    let aspect_tag = aspect.filename_tag();
    let parent = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut out_path = parent.join(format!("{stem}_trim{aspect_tag}.{ext}"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = parent.join(format!("{stem}_trim{aspect_tag}_{suffix}.{ext}"));
        suffix += 1;
    }

    let (filter_flag, filter_expr, map_label) = animated_filter_args(format, aspect);
    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args([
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
    .args([filter_flag, &filter_expr]);

    if let Some(lbl) = map_label {
        cmd.args(["-map", lbl]);
    } else {
        cmd.args(["-map", "0:v:0"]);
    }

    match format {
        AnimatedFormat::Gif => {
            cmd.args(["-an", "-loop", "0"]);
        }
        AnimatedFormat::Webp => {
            cmd.args([
                "-an",
                "-c:v",
                "libwebp_anim",
                "-lossless",
                "0",
                "-q:v",
                "75",
                "-loop",
                "0",
            ]);
        }
    }
    cmd.args(["-nostats", "-progress", "pipe:1"]).arg(&out_path);

    let dur = (end_s - start_s).max(0.001);
    run_cancellable_ffmpeg(cmd, &out_path, format.label(), dur, cancel, progress)?;
    Ok(out_path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaStreamInfo {
    pub video_codec: String,
    pub width: u32,
    pub height: u32,
    pub pix_fmt: String,
    pub audio_streams: Vec<(String, u32, u32)>,
    pub(crate) stream_layout: Vec<String>,
}

pub(crate) fn parse_stream_info_output(raw: &str) -> Result<MediaStreamInfo, String> {
    #[derive(Default)]
    struct RawStream {
        codec_type: String,
        codec_name: String,
        width: u32,
        height: u32,
        pix_fmt: String,
        sample_rate: u32,
        channels: u32,
    }

    let mut streams: Vec<RawStream> = Vec::new();
    let mut cur: Option<RawStream> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        if k == "index" {
            if let Some(s) = cur.take() {
                streams.push(s);
            }
            cur = Some(RawStream::default());
            continue;
        }
        let s = cur.get_or_insert_with(RawStream::default);
        match k {
            "codec_type" => s.codec_type = v.to_string(),
            "codec_name" => s.codec_name = v.to_string(),
            "width" => s.width = v.parse().unwrap_or(0),
            "height" => s.height = v.parse().unwrap_or(0),
            "pix_fmt" => s.pix_fmt = v.to_string(),
            "sample_rate" => s.sample_rate = v.parse().unwrap_or(0),
            "channels" => s.channels = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    if let Some(s) = cur.take() {
        streams.push(s);
    }

    let video = streams
        .iter()
        .find(|s| s.codec_type == "video")
        .ok_or_else(|| "no video stream found".to_string())?;
    let audio_streams = streams
        .iter()
        .filter(|s| s.codec_type == "audio")
        .map(|s| (s.codec_name.clone(), s.sample_rate, s.channels))
        .collect();
    let stream_layout = streams.iter().map(|s| s.codec_type.clone()).collect();

    Ok(MediaStreamInfo {
        video_codec: video.codec_name.clone(),
        width: video.width,
        height: video.height,
        pix_fmt: video.pix_fmt.clone(),
        audio_streams,
        stream_layout,
    })
}

/// Probe video and audio stream parameters via `ffprobe` for concat compatibility validation.
pub fn probe_media_stream_info(path: &Path) -> Result<MediaStreamInfo, String> {
    let out = ffmpeg_cmd("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=index,codec_type,codec_name,width,height,pix_fmt,sample_rate,channels",
            "-of",
            "default=noprint_wrappers=1",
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
    parse_stream_info_output(&String::from_utf8_lossy(&out.stdout))
}

/// Verify that all selected clips share compatible streams for lossless `-c copy` concatenation.
pub(crate) fn check_concat_compatibility(infos: &[(&Path, MediaStreamInfo)]) -> Result<(), String> {
    let Some((first_path, first)) = infos.first() else {
        return Err("select at least 2 clips to stitch".into());
    };
    if infos.len() < 2 {
        return Err("select at least 2 clips to stitch".into());
    }
    let first_name = first_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("first clip");

    for (path, info) in &infos[1..] {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("clip");
        if info.video_codec != first.video_codec
            || info.width != first.width
            || info.height != first.height
            || info.pix_fmt != first.pix_fmt
        {
            return Err(format!(
                "Cannot stitch losslessly: '{name}' ({} {}x{} {}) does not match '{first_name}' ({} {}x{} {})",
                info.video_codec,
                info.width,
                info.height,
                info.pix_fmt,
                first.video_codec,
                first.width,
                first.height,
                first.pix_fmt
            ));
        }
        if info.audio_streams != first.audio_streams {
            return Err(format!(
                "Cannot stitch losslessly: '{name}' audio tracks ({:?}) do not match '{first_name}' ({:?})",
                info.audio_streams, first.audio_streams
            ));
        }
        if info.stream_layout != first.stream_layout {
            return Err(format!(
                "Cannot stitch losslessly: '{name}' stream layout ({:?}) does not match '{first_name}' ({:?})",
                info.stream_layout, first.stream_layout
            ));
        }
    }
    Ok(())
}

/// Losslessly concatenate 2+ compatible video clips into a single file using FFmpeg's concat demuxer.
pub fn stitch_clips(
    inputs: &[PathBuf],
    cancel: &AtomicBool,
    progress: Option<&Arc<AtomicU32>>,
) -> Result<PathBuf, String> {
    if inputs.len() < 2 {
        return Err("select at least 2 clips to stitch".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("stitch cancelled".into());
    }

    let mut probed: Vec<(&Path, MediaStreamInfo)> = Vec::with_capacity(inputs.len());
    let mut total_dur = 0.0_f64;
    for path in inputs {
        if cancel.load(Ordering::Relaxed) {
            return Err("stitch cancelled".into());
        }
        let dur = probe_duration_secs(path)?;
        let info = probe_media_stream_info(path)?;
        total_dur += dur;
        probed.push((path.as_path(), info));
    }
    check_concat_compatibility(&probed)?;

    let all_mp4 = inputs.iter().all(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    });
    let ext = if all_mp4 { "mp4" } else { "mkv" };
    let parent = inputs[0]
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    let mut out_path = parent.join(format!("stitch_{stamp}.{ext}"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = parent.join(format!("stitch_{stamp}_{suffix}.{ext}"));
        suffix += 1;
    }

    let list_path = crate::replay::write_concat_list(parent, inputs)?;
    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
    ])
    .arg(&list_path)
    .args(["-map", "0:v:0", "-map", "0:a?", "-c", "copy"]);
    if all_mp4 {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.args(["-nostats", "-progress", "pipe:1"]).arg(&out_path);

    let res = run_cancellable_ffmpeg(
        cmd,
        &out_path,
        "stitch",
        total_dur.max(0.001),
        cancel,
        progress,
    );
    let _ = std::fs::remove_file(&list_path);
    res?;
    Ok(out_path)
}

/// Downsample raw mono `f32` audio samples into `bins` normalized peak buckets (`0.0..=1.0`).
pub fn bucket_waveform_peaks(samples: &[f32], bins: usize) -> Vec<f32> {
    if bins == 0 || samples.is_empty() {
        return Vec::new();
    }
    let n = samples.len() as u128;
    let bins_u = bins as u128;
    let mut peaks = Vec::with_capacity(bins);
    let mut global_max = 0.0f32;
    for b in 0..bins {
        let b_u = b as u128;
        let lo = ((b_u * n) / bins_u) as usize;
        let mut hi = (((b_u + 1) * n) / bins_u) as usize;
        if hi == lo && lo < samples.len() {
            hi = lo + 1;
        }
        let mut bucket_peak = 0.0f32;
        for &s in &samples[lo..hi.min(samples.len())] {
            if s.is_finite() {
                bucket_peak = bucket_peak.max(s.abs());
            }
        }
        global_max = global_max.max(bucket_peak);
        peaks.push(bucket_peak);
    }
    if global_max > 1e-6 {
        for p in &mut peaks {
            *p = (*p / global_max).clamp(0.0, 1.0);
        }
    } else {
        peaks.fill(0.0);
    }
    peaks
}

/// Build FFmpeg audio selection/mixing arguments for waveform extraction.
pub(crate) fn waveform_audio_args(
    audio_count: usize,
    track_select: AudioTrackSelect,
) -> Vec<String> {
    match track_select {
        AudioTrackSelect::All if audio_count >= 2 => {
            let inputs: String = (0..audio_count).map(|i| format!("[0:a:{i}]")).collect();
            vec![
                "-filter_complex".to_string(),
                format!("{inputs}amix=inputs={audio_count}:duration=longest:normalize=0[a]"),
                "-map".to_string(),
                "[a]".to_string(),
            ]
        }
        AudioTrackSelect::All | AudioTrackSelect::DesktopOnly => {
            vec!["-map".to_string(), "0:a:0?".to_string()]
        }
        AudioTrackSelect::MicOnly => {
            if audio_count >= 2 {
                vec!["-map".to_string(), "0:a:1?".to_string()]
            } else {
                vec!["-map".to_string(), "0:a:0?".to_string()]
            }
        }
    }
}

fn stream_waveform_peaks<R: std::io::Read>(
    reader: R,
    bins: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<f32>, String> {
    if bins == 0 {
        return Ok(Vec::new());
    }
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err("waveform extraction cancelled".into());
    }
    // Keep pre-reduced sub-peaks bounded in memory regardless of stream duration.
    let max_sub_peaks = ((bins.saturating_mul(16)).max(4096)).saturating_add(1) & !1;
    let mut sub_peaks = Vec::with_capacity(max_sub_peaks);
    let mut stride: usize = 1;
    let mut cur_max = 0.0f32;
    let mut cur_count: usize = 0;

    let mut br = BufReader::new(reader);
    let mut buf = [0u8; 16384];
    let mut rem = [0u8; 4];
    let mut rem_len = 0usize;

    let mut push_sample = |bytes: [u8; 4]| {
        let s = f32::from_le_bytes(bytes);
        let amp = if s.is_finite() { s.abs() } else { 0.0 };
        cur_max = cur_max.max(amp);
        cur_count += 1;
        if cur_count == stride {
            sub_peaks.push(cur_max);
            cur_max = 0.0;
            cur_count = 0;
            if sub_peaks.len() >= max_sub_peaks {
                let half = sub_peaks.len() / 2;
                for i in 0..half {
                    sub_peaks[i] = sub_peaks[2 * i].max(sub_peaks[2 * i + 1]);
                }
                sub_peaks.truncate(half);
                stride = stride.saturating_mul(2);
            }
        }
    };

    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("waveform extraction cancelled".into());
        }
        let n = br
            .read(&mut buf)
            .map_err(|e| format!("failed to read waveform stream: {e}"))?;
        if n == 0 {
            break;
        }
        let mut slice = &buf[..n];
        if rem_len > 0 {
            let need = 4 - rem_len;
            let take = need.min(slice.len());
            rem[rem_len..rem_len + take].copy_from_slice(&slice[..take]);
            rem_len += take;
            slice = &slice[take..];
            if rem_len == 4 {
                push_sample(rem);
                rem_len = 0;
            }
        }
        let (chunks, tail) = slice.as_chunks::<4>();
        for &bytes in chunks {
            push_sample(bytes);
        }
        if !tail.is_empty() {
            rem[..tail.len()].copy_from_slice(tail);
            rem_len = tail.len();
        }
    }
    if cur_count > 0 {
        sub_peaks.push(cur_max);
    }
    Ok(bucket_waveform_peaks(&sub_peaks, bins))
}

/// Decode mono 4 kHz `f32le` audio via FFmpeg and downsample into `bins` normalized peaks (`0.0..=1.0`).
#[allow(dead_code)]
pub fn extract_waveform_peaks(
    path: &Path,
    bins: usize,
    track_select: AudioTrackSelect,
) -> Result<Vec<f32>, String> {
    let never = AtomicBool::new(false);
    extract_waveform_peaks_cancellable(path, bins, track_select, &never)
}

/// Cancellable variant of `extract_waveform_peaks` that aborts early and kills FFmpeg when `cancel` is set.
pub fn extract_waveform_peaks_cancellable(
    path: &Path,
    bins: usize,
    track_select: AudioTrackSelect,
    cancel: &AtomicBool,
) -> Result<Vec<f32>, String> {
    if bins == 0 {
        return Ok(Vec::new());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("waveform extraction cancelled".into());
    }
    let audio_count = probe_audio_stream_count(path).unwrap_or(1);
    if cancel.load(Ordering::Relaxed) {
        return Err("waveform extraction cancelled".into());
    }
    if audio_count == 0 {
        return Ok(vec![0.0; bins]);
    }
    let map_args = waveform_audio_args(audio_count, track_select);
    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(&map_args)
        .args(["-vn", "-ac", "1", "-ar", "4000", "-f", "f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run ffmpeg waveform extractor: {e}"))?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("missing stdout pipe for waveform extractor".to_string());
    };
    std::thread::scope(|s| {
        let stderr_handle = child.stderr.take().map(|mut se| {
            s.spawn(move || {
                let mut s = String::new();
                let _ = std::io::Read::read_to_string(&mut se, &mut s);
                s
            })
        });
        let mut stdout_handle =
            Some(s.spawn(move || stream_waveform_peaks(stdout, bins, Some(cancel))));
        let mut finished_peaks: Option<Result<Vec<f32>, String>> = None;
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdout_handle.take() {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err("waveform extraction cancelled".into());
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    let peaks_res = match finished_peaks.take() {
                        Some(res) => res,
                        None => stdout_handle
                            .take()
                            .map(|h| {
                                h.join().unwrap_or_else(|_| {
                                    Err("waveform reader thread panicked".into())
                                })
                            })
                            .unwrap_or_else(|| Err("missing waveform reader result".into())),
                    };
                    let err_text = stderr_handle
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    if cancel.load(Ordering::Relaxed) {
                        return Err("waveform extraction cancelled".into());
                    }
                    if !status.success() {
                        return Err(format!("waveform extractor failed: {}", err_text.trim()));
                    }
                    return peaks_res;
                }
                Ok(None) => {
                    if let Some(h) = stdout_handle.as_ref()
                        && h.is_finished()
                    {
                        let res = stdout_handle
                            .take()
                            .unwrap()
                            .join()
                            .unwrap_or_else(|_| Err("waveform reader thread panicked".into()));
                        if res.is_err() || cancel.load(Ordering::Relaxed) {
                            let _ = child.kill();
                            let _ = child.wait();
                            if let Some(eh) = stderr_handle {
                                let _ = eh.join();
                            }
                            if cancel.load(Ordering::Relaxed) {
                                return Err("waveform extraction cancelled".into());
                            }
                            return res;
                        }
                        finished_peaks = Some(res);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_handle.take() {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err(format!("failed to wait on ffmpeg waveform extractor: {e}"));
                }
            }
        }
    })
}

/// Extract a 240x135 RGBA preview frame at timestamp `sec` via fast input seeking.
pub fn extract_frame_rgba_at(path: &Path, sec: f64) -> Result<(usize, usize, Vec<u8>), String> {
    const W: usize = 240;
    const H: usize = 135;
    const VF: &str =
        "scale=240:135:force_original_aspect_ratio=decrease,pad=240:135:(ow-iw)/2:(oh-ih)/2";
    let safe_sec = if sec.is_finite() && sec > 0.0 {
        sec
    } else {
        0.0
    };
    let ss = format!("{safe_sec:.3}");
    let res = extract_frame_rgba(path, Some(&ss), W, H, VF);
    if res.is_ok() || safe_sec <= 0.0 {
        return res;
    }
    let back = (safe_sec - 0.25).max(0.0);
    let back_ss = format!("{back:.3}");
    extract_frame_rgba(path, Some(&back_ss), W, H, VF)
        .or_else(|_| extract_frame_rgba(path, Some("0"), W, H, VF))
}

/// Extract a single 160x90 RGBA thumbnail frame via FFmpeg without creating temp files on disk.
pub fn generate_thumbnail_rgba(
    path: &Path,
    is_image: bool,
) -> Result<(usize, usize, Vec<u8>), String> {
    const W: usize = 160;
    const H: usize = 90;
    const VF: &str = "scale=160:90:force_original_aspect_ratio=decrease,pad=160:90:(ow-iw)/2:(oh-ih)/2:color=black";

    if is_image {
        return extract_frame_rgba(path, None, W, H, VF);
    }
    extract_frame_rgba(path, Some("1"), W, H, VF)
        .or_else(|_| extract_frame_rgba(path, Some("0"), W, H, VF))
}

fn extract_frame_rgba(
    path: &Path,
    seek_ss: Option<&str>,
    w: usize,
    h: usize,
    vf: &str,
) -> Result<(usize, usize, Vec<u8>), String> {
    let expected = w * h * 4;
    let mut cmd = ffmpeg_cmd("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if let Some(ss) = seek_ss {
        cmd.args(["-ss", ss]);
    }
    cmd.arg("-i").arg(path).args([
        "-frames:v",
        "1",
        "-vf",
        vf,
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "pipe:1",
    ]);
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run ffmpeg thumbnailer: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "thumbnailer failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    if out.stdout.len() < expected {
        return Err(format!(
            "incomplete thumbnail frame ({} < {expected} bytes)",
            out.stdout.len()
        ));
    }
    let mut rgba = out.stdout;
    rgba.truncate(expected);
    Ok((w, h, rgba))
}

fn run_cancellable_ffmpeg(
    mut cmd: Command,
    out_path: &Path,
    action: &str,
    duration_s: f64,
    cancel: &AtomicBool,
    progress: Option<&Arc<AtomicU32>>,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(out_path);
        return Err(format!("{action} cancelled"));
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_file(out_path);
            format!("failed to run ffmpeg {action}: {e}")
        })?;

    let stdout_handle = child.stdout.take().map(|stdout| {
        let prog = progress.map(Arc::clone);
        let has_duration = duration_s.is_finite() && duration_s > 0.0;
        let dur_us = if has_duration {
            (duration_s * 1_000_000.0).max(1.0)
        } else {
            1.0
        };
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if has_duration
                    && let Some(p) = &prog
                    && let Some(val) = line.strip_prefix("out_time_us=")
                    && let Ok(us) = val.trim().parse::<u64>()
                {
                    let frac = (us as f64 / dur_us).clamp(0.0, 1.0) as f32;
                    p.store(frac.to_bits(), Ordering::Relaxed);
                }
            }
        })
    });

    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = stderr.read_to_string(&mut buf);
            buf
        })
    });

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stdout_handle {
                let _ = h.join();
            }
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            let _ = std::fs::remove_file(out_path);
            return Err(format!("{action} cancelled"));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                let err_text = stderr_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                if !status.success() {
                    let _ = std::fs::remove_file(out_path);
                    return Err(format!("{action} failed: {}", err_text.trim()));
                }
                if let Some(p) = progress {
                    p.store(1.0f32.to_bits(), Ordering::Relaxed);
                }
                return Ok(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                let _ = std::fs::remove_file(out_path);
                return Err(format!("failed to poll ffmpeg {action}: {e}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_clip_rejects_nan_and_inf() {
        let p = Path::new("dummy.mkv");
        let cancel = AtomicBool::new(false);
        let mode = AudioTrackSelect::All;
        assert!(trim_clip(p, f64::NAN, 5.0, mode, &cancel, None).is_err());
        assert!(trim_clip(p, 0.0, f64::NAN, mode, &cancel, None).is_err());
        assert!(trim_clip(p, 0.0, f64::INFINITY, mode, &cancel, None).is_err());
        assert!(trim_clip(p, f64::NEG_INFINITY, 5.0, mode, &cancel, None).is_err());
    }

    #[test]
    fn compress_to_target_mb_rejects_invalid_target_mb() {
        let p = Path::new("dummy.mkv");
        let cancel = AtomicBool::new(false);
        let mode = AudioTrackSelect::All;
        assert!(compress_to_target_mb(p, f64::NAN, mode, &cancel, None).is_err());
        assert!(compress_to_target_mb(p, f64::INFINITY, mode, &cancel, None).is_err());
        assert!(compress_to_target_mb(p, 0.0, mode, &cancel, None).is_err());
        assert!(compress_to_target_mb(p, -5.0, mode, &cancel, None).is_err());
    }

    #[test]
    fn cancelled_flag_aborts_before_spawning() {
        let p = Path::new("dummy.mkv");
        let cancel = AtomicBool::new(true);
        let mode = AudioTrackSelect::All;
        let trim_err = trim_clip(p, 0.0, 5.0, mode, &cancel, None).unwrap_err();
        assert!(trim_err.contains("cancelled"));
        let comp_err = compress_to_target_mb(p, 10.0, mode, &cancel, None).unwrap_err();
        assert!(comp_err.contains("cancelled"));
        let remux_err = remux_to_mp4(p, mode, &cancel, None).unwrap_err();
        assert!(remux_err.contains("cancelled"));
        assert!(remux_to_mp4(Path::new(""), mode, &AtomicBool::new(false), None).is_err());
    }

    #[test]
    fn cancelled_precheck_removes_existing_output_file() {
        let dir = std::env::temp_dir().join(format!("rec_cancel_rm_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out_path = dir.join("partial_oversized.mp4");
        std::fs::write(&out_path, b"oversized pass 1 output").unwrap();
        assert!(out_path.exists());

        let cancel = AtomicBool::new(true);
        let err = run_cancellable_ffmpeg(
            Command::new("ffmpeg"),
            &out_path,
            "compress",
            10.0,
            &cancel,
            None,
        )
        .unwrap_err();
        assert!(err.contains("cancelled"));
        assert!(!out_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn target_bitrates_stay_under_decimal_discord_caps_and_reject_long_clips() {
        for (target_mb, dur, audio_count, cap_bytes) in [
            (10.0, 30.0, 1usize, 10_000_000.0),
            (10.0, 120.0, 2usize, 10_000_000.0),
            (25.0, 60.0, 1usize, 25_000_000.0),
            (25.0, 240.0, 1usize, 25_000_000.0),
        ] {
            let (v_kbps, a_kbps) = compute_target_bitrates(target_mb, dur, audio_count).unwrap();
            assert!(v_kbps >= 150);
            let est_bytes = ((v_kbps + a_kbps) as f64 * 1000.0 * dur) / 8.0;
            assert!(
                est_bytes < cap_bytes,
                "estimated {est_bytes} bytes exceeded {cap_bytes} for {target_mb} MB / {dur}s"
            );
        }

        // 600s clip cannot fit in 10 MB at >= 150 kbps video bitrate.
        let err = compute_target_bitrates(10.0, 600.0, 1).unwrap_err();
        assert!(err.contains("too long"));
    }

    #[test]
    fn audio_track_select_maps_streams_correctly_for_compress_and_trim() {
        // Compress: All with >1 stream mixes via amix; DesktopOnly maps 0:a:0?; MicOnly maps 0:a:1? if >=2 else 0:a:0?.
        let (all_args, has_a) = compress_audio_args(2, AudioTrackSelect::All);
        assert!(has_a);
        assert!(all_args.iter().any(|s| s.contains("amix=inputs=2")));

        let (desk_args, has_a) = compress_audio_args(2, AudioTrackSelect::DesktopOnly);
        assert!(has_a);
        assert!(desk_args.ends_with(&[
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "0:a:0?".into()
        ]));

        let (mic2_args, _) = compress_audio_args(2, AudioTrackSelect::MicOnly);
        assert!(mic2_args.ends_with(&[
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "0:a:1?".into()
        ]));

        let (mic1_args, _) = compress_audio_args(1, AudioTrackSelect::MicOnly);
        assert!(mic1_args.ends_with(&[
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "0:a:0?".into()
        ]));

        let (no_a_args, has_a) = compress_audio_args(0, AudioTrackSelect::MicOnly);
        assert!(!has_a);
        assert!(no_a_args.contains(&"-an".to_string()));

        // Track balance + loudnorm in compress_audio_args
        let balanced = AudioExportOptions {
            track_select: AudioTrackSelect::All,
            track_balance_db: 6.0,
            normalize_lufs: true,
        };
        let (bal_args, has_a) = compress_audio_args(2, balanced);
        assert!(has_a);
        let fc = bal_args
            .iter()
            .find(|s| s.contains("amix=inputs=2"))
            .expect("filter_complex");
        assert!(fc.contains("[0:a:0]volume=-3.00dB[a0]"));
        assert!(fc.contains("[0:a:1]volume=3.00dB[a1]"));
        assert!(fc.contains(LOUDNORM_FILTER));

        let single_norm = AudioExportOptions {
            track_select: AudioTrackSelect::MicOnly,
            track_balance_db: 6.0,
            normalize_lufs: true,
        };
        let (sn_args, _) = compress_audio_args(2, single_norm);
        assert!(sn_args.windows(2).any(|w| w == ["-af", LOUDNORM_FILTER]));

        // Trim & Remux mapping
        assert_eq!(trim_map_args(2, AudioTrackSelect::All), vec!["-map", "0"]);
        assert_eq!(
            remux_map_args(2, AudioTrackSelect::All),
            vec!["-map", "0:v:0", "-map", "0:a?"]
        );
        assert_eq!(
            remux_map_args(2, AudioTrackSelect::MicOnly),
            vec!["-map", "0:v:0", "-map", "0:a:1?"]
        );
        assert_eq!(
            trim_map_args(2, AudioTrackSelect::DesktopOnly),
            vec!["-map", "0:v:0", "-map", "0:a:0?"]
        );
        assert_eq!(
            trim_map_args(2, AudioTrackSelect::MicOnly),
            vec!["-map", "0:v:0", "-map", "0:a:1?"]
        );
        assert_eq!(
            trim_map_args(1, AudioTrackSelect::MicOnly),
            vec!["-map", "0:v:0", "-map", "0:a:0?"]
        );
    }

    #[test]
    fn bucket_waveform_peaks_normalizes_and_handles_edge_cases() {
        assert!(bucket_waveform_peaks(&[], 160).is_empty());
        assert!(bucket_waveform_peaks(&[0.5, -0.5], 0).is_empty());

        let silent = vec![0.0; 100];
        assert_eq!(bucket_waveform_peaks(&silent, 10), vec![0.0; 10]);

        let samples = vec![0.1, -0.5, 0.25, f32::NAN, -0.2, 0.0, 0.0, 0.25];
        let peaks = bucket_waveform_peaks(&samples, 4);
        assert_eq!(peaks.len(), 4);
        assert!((peaks[0] - 1.0).abs() < 1e-6); // max abs = 0.5 -> normalized 1.0
        assert!((peaks[1] - 0.5).abs() < 1e-6); // 0.25 / 0.5 = 0.5 (NaN ignored)
        assert!((peaks[2] - 0.4).abs() < 1e-6); // |-0.2| / 0.5 = 0.4
        assert!((peaks[3] - 0.5).abs() < 1e-6); // 0.25 / 0.5 = 0.5
        assert!(peaks.iter().all(|p| (0.0..=1.0).contains(p)));
    }

    #[test]
    fn waveform_audio_args_selects_requested_track() {
        assert_eq!(
            waveform_audio_args(2, AudioTrackSelect::All),
            vec![
                "-filter_complex",
                "[0:a:0][0:a:1]amix=inputs=2:duration=longest:normalize=0[a]",
                "-map",
                "[a]",
            ]
        );
        assert_eq!(
            waveform_audio_args(1, AudioTrackSelect::All),
            vec!["-map", "0:a:0?"]
        );
        assert_eq!(
            waveform_audio_args(2, AudioTrackSelect::DesktopOnly),
            vec!["-map", "0:a:0?"]
        );
        assert_eq!(
            waveform_audio_args(2, AudioTrackSelect::MicOnly),
            vec!["-map", "0:a:1?"]
        );
        assert_eq!(
            waveform_audio_args(1, AudioTrackSelect::MicOnly),
            vec!["-map", "0:a:0?"]
        );
    }

    #[test]
    fn stream_waveform_peaks_handles_unaligned_reads_and_large_streams() {
        struct UnalignedReader<'a> {
            data: &'a [u8],
            pos: usize,
        }
        impl std::io::Read for UnalignedReader<'_> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let take = 3.min(out.len()).min(self.data.len() - self.pos);
                out[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
                self.pos += take;
                Ok(take)
            }
        }

        let samples = [0.1f32, -0.5, 0.25, f32::NAN, -0.2, 0.0, 0.0, 0.25];
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let expected = bucket_waveform_peaks(&samples, 4);
        let streamed = stream_waveform_peaks(
            UnalignedReader {
                data: &bytes,
                pos: 0,
            },
            4,
            None,
        )
        .unwrap();
        assert_eq!(streamed.len(), 4);
        for (a, b) in streamed.iter().zip(expected.iter()) {
            assert!((a - b).abs() < 1e-6);
        }

        let cancelled = AtomicBool::new(true);
        assert!(
            stream_waveform_peaks(
                UnalignedReader {
                    data: &bytes,
                    pos: 0,
                },
                4,
                Some(&cancelled),
            )
            .is_err()
        );
        assert!(
            extract_waveform_peaks_cancellable(
                Path::new("nonexistent.mkv"),
                4,
                AudioTrackSelect::All,
                &cancelled,
            )
            .is_err()
        );

        // Large stream exceeding max_sub_peaks triggers hierarchical coarsening cleanly.
        let mut big = Vec::with_capacity(10_000 * 4);
        for i in 0..10_000 {
            let v = if i == 5_000 { 1.0f32 } else { 0.1f32 };
            big.extend_from_slice(&v.to_le_bytes());
        }
        let big_peaks = stream_waveform_peaks(std::io::Cursor::new(big), 16, None).unwrap();
        assert_eq!(big_peaks.len(), 16);
        assert!((big_peaks[8] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn format_target_mb_preserves_fractional_and_rounds_cleanly() {
        assert_eq!(format_target_mb(10.0), "10");
        assert_eq!(format_target_mb(25.0), "25");
        assert_eq!(format_target_mb(9.5), "9.5");
        assert_eq!(format_target_mb(7.84), "7.8");
        assert_eq!(format_target_mb(9.99), "10");
        assert_eq!(format_target_mb(0.5), "0.5");
        assert_eq!(format_target_mb(0.01), "0.1");
    }

    #[test]
    fn vertical_aspect_and_animated_filters_build_expected_graphs() {
        let crop_opts = ExportOptions {
            audio: AudioExportOptions::default(),
            aspect: ExportAspect::VerticalCrop,
        };
        let (crop_args, has_a) = compress_audio_args(1, crop_opts);
        assert!(has_a);
        assert!(crop_args.iter().any(|a| a.contains("scale=1080:1920")));

        let blur_opts = ExportOptions {
            audio: AudioExportOptions {
                track_select: AudioTrackSelect::All,
                track_balance_db: 0.0,
                normalize_lufs: true,
            },
            aspect: ExportAspect::VerticalBlurPillarbox,
        };
        let (blur_args, has_a) = compress_audio_args(1, blur_opts);
        assert!(has_a);
        assert_eq!(blur_args[0], "-filter_complex");
        assert!(blur_args[1].contains("boxblur=10:2"));
        assert!(blur_args[1].contains(LOUDNORM_FILTER));

        let (gif_flag, gif_expr, gif_map) =
            animated_filter_args(AnimatedFormat::Gif, ExportAspect::Original);
        assert_eq!(gif_flag, "-vf");
        assert!(gif_expr.contains("palettegen=stats_mode=diff"));
        assert!(gif_expr.contains("paletteuse"));
        assert!(gif_map.is_none());

        let (webp_flag, webp_expr, webp_map) =
            animated_filter_args(AnimatedFormat::Webp, ExportAspect::VerticalBlurPillarbox);
        assert_eq!(webp_flag, "-filter_complex");
        assert!(webp_expr.contains("boxblur=4:2"));
        assert_eq!(webp_map, Some("[prep]"));

        let (crop_anim_flag, crop_anim_expr, crop_anim_map) =
            animated_filter_args(AnimatedFormat::Webp, ExportAspect::VerticalCrop);
        assert_eq!(crop_anim_flag, "-vf");
        assert!(!crop_anim_expr.contains("scale=1080:1920"));
        assert!(crop_anim_expr.contains("scale=360:640"));
        assert!(crop_anim_map.is_none());

        let cancel = AtomicBool::new(false);
        assert!(
            export_animated(
                Path::new(""),
                0.0,
                2.0,
                AnimatedFormat::Gif,
                ExportAspect::Original,
                &cancel,
                None,
            )
            .is_err()
        );
        assert!(
            export_animated(
                Path::new("clip.mkv"),
                3.0,
                2.0,
                AnimatedFormat::Webp,
                ExportAspect::Original,
                &cancel,
                None,
            )
            .is_err()
        );
        assert!(
            export_animated(
                Path::new("clip.mkv"),
                1.0001,
                1.0004,
                AnimatedFormat::Gif,
                ExportAspect::Original,
                &cancel,
                None,
            )
            .is_err()
        );
        assert!(
            trim_clip(
                Path::new("clip.mkv"),
                1.0001,
                1.0004,
                ExportOptions::default(),
                &cancel,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn parse_stream_info_and_check_concat_compatibility_work() {
        let raw_a = "\
index=0\ncodec_type=video\ncodec_name=av1\nwidth=2560\nheight=1440\npix_fmt=yuv420p\n\
index=1\ncodec_type=audio\ncodec_name=aac\nsample_rate=48000\nchannels=2\n\
index=2\ncodec_type=audio\ncodec_name=aac\nsample_rate=48000\nchannels=2\n";
        let info_a = parse_stream_info_output(raw_a).unwrap();
        assert_eq!(info_a.video_codec, "av1");
        assert_eq!(info_a.width, 2560);
        assert_eq!(info_a.audio_streams.len(), 2);

        let info_b = info_a.clone();
        assert!(
            check_concat_compatibility(&[
                (Path::new("a.mkv"), info_a.clone()),
                (Path::new("b.mkv"), info_b),
            ])
            .is_ok()
        );

        let mut diff_res = info_a.clone();
        diff_res.width = 1920;
        diff_res.height = 1080;
        let err_v = check_concat_compatibility(&[
            (Path::new("a.mkv"), info_a.clone()),
            (Path::new("c.mkv"), diff_res),
        ])
        .unwrap_err();
        assert!(err_v.contains("1920x1080"));

        let mut diff_audio = info_a.clone();
        diff_audio.audio_streams.pop();
        let err_a = check_concat_compatibility(&[
            (Path::new("a.mkv"), info_a.clone()),
            (Path::new("d.mkv"), diff_audio),
        ])
        .unwrap_err();
        assert!(err_a.contains("audio tracks"));

        let raw_swapped = "\
index=0\ncodec_type=audio\ncodec_name=aac\nsample_rate=48000\nchannels=2\n\
index=1\ncodec_type=audio\ncodec_name=aac\nsample_rate=48000\nchannels=2\n\
index=2\ncodec_type=video\ncodec_name=av1\nwidth=2560\nheight=1440\npix_fmt=yuv420p\n";
        let swapped = parse_stream_info_output(raw_swapped).unwrap();
        let err_layout = check_concat_compatibility(&[
            (Path::new("a.mkv"), info_a),
            (Path::new("swapped.mkv"), swapped),
        ])
        .unwrap_err();
        assert!(err_layout.contains("stream layout"));

        let raw_va = "\
index=0\ncodec_type=video\ncodec_name=av1\nwidth=2560\nheight=1440\npix_fmt=yuv420p\n\
index=1\ncodec_type=audio\ncodec_name=aac\nsample_rate=48000\nchannels=2\n";
        let raw_vda = "\
index=0\ncodec_type=video\ncodec_name=av1\nwidth=2560\nheight=1440\npix_fmt=yuv420p\n\
index=1\ncodec_type=data\ncodec_name=bin_data\n\
index=2\ncodec_type=audio\ncodec_name=aac\nsample_rate=48000\nchannels=2\n";
        let va = parse_stream_info_output(raw_va).unwrap();
        let vda = parse_stream_info_output(raw_vda).unwrap();
        let err_data =
            check_concat_compatibility(&[(Path::new("va.mkv"), va), (Path::new("vda.mkv"), vda)])
                .unwrap_err();
        assert!(err_data.contains("stream layout"));

        let cancel = AtomicBool::new(false);
        assert!(stitch_clips(&[PathBuf::from("only_one.mkv")], &cancel, None).is_err());
    }

    #[test]
    fn compute_retry_video_kbps_scales_overshoot_and_clamps_floor() {
        assert_eq!(compute_retry_video_kbps(1000, 1000, 1000), None);
        assert_eq!(compute_retry_video_kbps(1000, 1000, 900), None);
        // Mild overshoot (10%): proportional = 1000 * (1000/1100) * 0.90 = 818 -> capped at 80% = 800
        assert_eq!(compute_retry_video_kbps(1000, 1000, 1100), Some(800));
        // >30% overshoot (100%): proportional = 1000 * 0.5 * 0.90 = 450
        assert_eq!(compute_retry_video_kbps(1000, 1000, 2000), Some(450));
        // Near-floor clamping: 170 -> proportional 76 -> clamped to 150
        assert_eq!(compute_retry_video_kbps(170, 1000, 2000), Some(150));
        // At floor: skipped
        assert_eq!(compute_retry_video_kbps(150, 1000, 2000), None);
    }
}
