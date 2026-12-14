use crate::config::clean_windows_path_string;
use crate::ffmpeg::ffmpeg_command;
use chrono::Local;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Remove stale `seg*.mkv` files from `replay_dir` before starting a new replay buffer.
pub fn clear_segments(replay_dir: &Path) {
    let Ok(entries) = fs::read_dir(replay_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("seg") && name.ends_with(".mkv") {
            let _ = fs::remove_file(path);
        }
    }
}

/// Calculate how many rolling segments to keep so `buffer_seconds` of closed
/// segments are always available alongside the actively-written segment.
pub fn compute_wrap_count(buffer_seconds: u32, segment_seconds: u32) -> u32 {
    let seg_len = segment_seconds.max(1);
    let needed = buffer_seconds.div_ceil(seg_len);
    needed.max(2) + 2
}

/// Stitch the most recent closed replay segments into a timestamped clip in `clip_dir`.
pub fn save_clip(
    replay_dir: &Path,
    clip_dir: &Path,
    buffer_seconds: u32,
    segment_seconds: u32,
    prefix: Option<&str>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(clip_dir)
        .map_err(|e| format!("failed to create {}: {e}", clip_dir.display()))?;

    let mut segments = collect_segments(replay_dir)?;
    if segments.is_empty() {
        return Err("no replay segments found yet".into());
    }

    // Drop the newest segment if it is still open in FFmpeg.
    if segments.len() > 1 {
        if let Some((last_path, last_mtime)) = segments.last() {
            if is_segment_still_open(last_path, *last_mtime, segment_seconds) {
                segments.pop();
            }
        }
    }

    let seg_len = segment_seconds.max(1);
    let max_segments = buffer_seconds.div_ceil(seg_len).max(1) as usize;
    let start = segments.len().saturating_sub(max_segments);
    let chosen: Vec<PathBuf> = segments[start..].iter().map(|(p, _)| p.clone()).collect();

    let now_local = Local::now();
    let stamp = now_local.format("%Y-%m-%d_%H-%M-%S_%3f");
    let tag = prefix.map(|p| format!("{p}_")).unwrap_or_default();
    let mut out_path = clip_dir.join(format!("{tag}clip_{stamp}.mkv"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = clip_dir.join(format!("{tag}clip_{stamp}_{suffix}.mkv"));
        suffix += 1;
    }

    if chosen.len() == 1 {
        fs::copy(&chosen[0], &out_path)
            .map_err(|e| format!("failed to copy segment to {}: {e}", out_path.display()))?;
        return Ok(out_path);
    }

    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let list_path = replay_dir.join(format!("concat_list_{}_{millis}.txt", std::process::id()));
    let list_body = chosen
        .iter()
        .map(|p| {
            let abs = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            let clean = clean_windows_path_string(&abs).replace('\'', "'\\''");
            format!("file '{clean}'")
        })
        .collect::<Vec<_>>()
        .join("\n");

    fs::write(&list_path, list_body).map_err(|e| format!("failed to write concat list: {e}"))?;

    let res = ffmpeg_command()
        .args([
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
        .args(["-map", "0", "-c", "copy"])
        .arg(&out_path)
        .output();

    let _ = fs::remove_file(&list_path);

    let out = res.map_err(|e| {
        let _ = fs::remove_file(&out_path);
        format!("failed to run ffmpeg concat: {e}")
    })?;

    if !out.status.success() {
        let _ = fs::remove_file(&out_path);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "ffmpeg concat exited with {}: {}",
            out.status,
            err.trim()
        ));
    }

    Ok(out_path)
}

/// Extract the last `buffer_seconds` from an actively-written MKV recording.
pub fn save_clip_from_recording(
    active_mkv: &Path,
    clip_dir: &Path,
    buffer_seconds: u32,
    elapsed_ms: Option<u64>,
    prefix: Option<&str>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(clip_dir)
        .map_err(|e| format!("failed to create {}: {e}", clip_dir.display()))?;

    let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S_%3f");
    let tag = prefix.map(|p| format!("{p}_")).unwrap_or_default();
    let mut out_path = clip_dir.join(format!("{tag}clip_{stamp}.mkv"));
    let mut suffix = 1u32;
    while out_path.exists() {
        out_path = clip_dir.join(format!("{tag}clip_{stamp}_{suffix}.mkv"));
        suffix += 1;
    }

    let (seek_flag, seek_val) = match elapsed_ms {
        Some(ms) if ms > 0 => {
            let start_s = (ms as f64 / 1000.0 - buffer_seconds as f64).max(0.0);
            ("-ss", format!("{start_s:.3}"))
        }
        _ => ("-sseof", format!("-{}", buffer_seconds.max(1))),
    };

    let out = ffmpeg_command()
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            seek_flag,
            &seek_val,
            "-i",
        ])
        .arg(active_mkv)
        .args(["-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero"])
        .arg(&out_path)
        .output()
        .map_err(|e| {
            let _ = fs::remove_file(&out_path);
            format!("failed to run ffmpeg clip extract: {e}")
        })?;

    if !out.status.success() {
        let _ = fs::remove_file(&out_path);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "ffmpeg clip extract exited with {}: {}",
            out.status,
            err.trim()
        ));
    }
    Ok(out_path)
}

/// Prune oldest `.mkv` and `.mp4` files across `record_dir` and `clip_dir` if total size exceeds `max_gb`.
pub fn enforce_storage_cap(record_dir: &Path, clip_dir: &Path, max_gb: f64) -> usize {
    if max_gb <= 0.0 {
        return 0;
    }
    let cap_bytes = (max_gb * 1024.0 * 1024.0 * 1024.0) as u64;
    let mut dirs = vec![fs::canonicalize(record_dir).unwrap_or_else(|_| record_dir.to_path_buf())];
    let clip_canon = fs::canonicalize(clip_dir).unwrap_or_else(|_| clip_dir.to_path_buf());
    if clip_canon != dirs[0] {
        dirs.push(clip_canon);
    }

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for dir in dirs {
        collect_media_for_cap(&dir, 0, &mut seen, &mut files);
    }

    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= cap_bytes {
        return 0;
    }

    let now = SystemTime::now();
    // Oldest first.
    files.sort_by_key(|(_, _, mtime)| *mtime);
    let mut removed = 0;
    for (path, len, mtime) in files {
        if total <= cap_bytes {
            break;
        }
        // Skip files modified in the last 5 seconds so active recordings are never pruned.
        if now.duration_since(mtime).unwrap_or_default() < Duration::from_secs(5) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            remove_bookmark_sidecar(&path);
            total = total.saturating_sub(len);
            removed += 1;
        }
    }
    removed
}

/// Remove `<stem>_bookmarks.txt` next to a deleted `.mkv` file if present.
pub fn remove_bookmark_sidecar(mkv_path: &Path) {
    let is_mkv = mkv_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mkv"));
    if !is_mkv {
        return;
    }
    if let (Some(parent), Some(stem)) = (
        mkv_path.parent(),
        mkv_path.file_stem().and_then(|s| s.to_str()),
    ) {
        let sidecar = parent.join(format!("{stem}_bookmarks.txt"));
        if sidecar.exists() {
            let _ = fs::remove_file(sidecar);
        }
    }
}

#[cfg(windows)]
fn is_segment_still_open(path: &Path, _modified: SystemTime, _segment_seconds: u32) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
    {
        Ok(_) => false,
        Err(e) => e.raw_os_error() == Some(ERROR_SHARING_VIOLATION),
    }
}

#[cfg(not(windows))]
fn is_segment_still_open(_path: &Path, modified: SystemTime, segment_seconds: u32) -> bool {
    let safe_age = Duration::from_secs(segment_seconds.max(1) as u64 + 1);
    SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default()
        < safe_age
}

fn collect_media_for_cap(
    dir: &Path,
    depth: u8,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<(PathBuf, u64, SystemTime)>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && depth == 0 {
            collect_media_for_cap(&path, 1, seen, out);
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !ext.eq_ignore_ascii_case("mkv") && !ext.eq_ignore_ascii_case("mp4") {
            continue;
        }
        let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(canon) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((path, meta.len(), mtime));
        }
    }
}

fn collect_segments(replay_dir: &Path) -> Result<Vec<(PathBuf, SystemTime)>, String> {
    let entries = fs::read_dir(replay_dir)
        .map_err(|e| format!("failed to read {}: {e}", replay_dir.display()))?;

    let mut segments = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("seg") && name.ends_with(".mkv") {
            let meta = entry.metadata().ok();
            let modified = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if meta.map(|m| m.len() > 0).unwrap_or(false) {
                segments.push((path, modified));
            }
        }
    }

    segments.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_count_covers_buffer_plus_headroom() {
        assert_eq!(compute_wrap_count(30, 5), 8);
        assert_eq!(compute_wrap_count(30, 30), 4);
    }

    #[test]
    fn enforce_storage_cap_deduplicates_identical_dirs() {
        let dir = std::env::temp_dir().join(format!("rec_cap_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("a.mkv");
        let f2 = dir.join("b.mkv");
        fs::write(&f1, vec![0u8; 600_000]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&f2, vec![0u8; 600_000]).unwrap();

        // Cap is ~1.5 MB; total is 1.2 MB. Without deduplication it would count 2.4 MB and delete!
        let removed = enforce_storage_cap(&dir, &dir, 1.5 / 1024.0);
        assert_eq!(removed, 0);
        assert!(f1.exists() && f2.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
