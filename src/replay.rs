use crate::config::clean_windows_path_string;
use crate::ffmpeg::ffmpeg_command;
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct PinnedStore {
    paths: Vec<String>,
}

pub(crate) fn pinned_store_path(root: &Path) -> PathBuf {
    root.join("pinned.toml")
}

pub(crate) fn load_pinned_keys(root: &Path) -> HashSet<PathBuf> {
    let path = pinned_store_path(root);
    let Ok(raw) = fs::read_to_string(&path) else {
        return HashSet::new();
    };
    let parsed: PinnedStore = match toml::from_str(&raw) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("warning: failed to parse {}: {e}", path.display());
            return HashSet::new();
        }
    };
    parsed
        .paths
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| normalize_cap_key(Path::new(s.trim())))
        .collect()
}

pub(crate) fn save_pinned_keys(root: &Path, keys: &HashSet<PathBuf>) -> Result<(), String> {
    let path = pinned_store_path(root);
    if keys.is_empty() {
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| format!("failed to remove {}: {e}", path.display()))?;
        }
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let mut paths: Vec<String> = keys
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    paths.sort();
    let body = toml::to_string_pretty(&PinnedStore { paths })
        .map_err(|e| format!("failed to serialize pinned.toml: {e}"))?;
    static PIN_SAVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = PIN_SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(format!(".pinned.toml.{}.{seq}.tmp", std::process::id()));
    if let Err(e) = fs::write(&tmp_path, body) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {e}", tmp_path.display()));
    }
    if let Err(e) = fs::rename(&tmp_path, &path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to replace {}: {e}", path.display()));
    }
    Ok(())
}

/// Write a temporary FFmpeg concat demuxer list file in `dir` for `paths`.
pub(crate) fn write_concat_list(dir: &Path, paths: &[PathBuf]) -> Result<PathBuf, String> {
    static CONCAT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = CONCAT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let list_path = dir.join(format!(
        "concat_list_{}_{millis}_{seq}.txt",
        std::process::id()
    ));
    let list_body = paths
        .iter()
        .map(|p| {
            let abs = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            let clean = clean_windows_path_string(&abs).replace('\'', "'\\''");
            format!("file '{clean}'")
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&list_path, list_body).map_err(|e| format!("failed to write concat list: {e}"))?;
    Ok(list_path)
}

fn is_replay_segment_name(name: &str) -> bool {
    name.strip_prefix("seg")
        .and_then(|s| s.strip_suffix(".mkv"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Remove stale `seg<digits>.mkv` files from `replay_dir` before starting a new replay buffer.
pub fn clear_segments(replay_dir: &Path) {
    let Ok(entries) = fs::read_dir(replay_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if is_replay_segment_name(name) {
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

    // Drop segments that are still open in FFmpeg.
    #[cfg(windows)]
    segments.retain(|(p, m)| !is_segment_still_open(p, *m, segment_seconds));
    #[cfg(not(windows))]
    if let Some((last_path, last_mtime)) = segments.last()
        && is_segment_still_open(last_path, *last_mtime, segment_seconds)
    {
        segments.pop();
    }
    if segments.is_empty() {
        return Err("no completed replay segments yet — wait a few seconds".into());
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
        if let Err(e) = fs::copy(&chosen[0], &out_path) {
            let _ = fs::remove_file(&out_path);
            return Err(format!(
                "failed to copy segment to {}: {e}",
                out_path.display()
            ));
        }
        if let Ok(file) = fs::File::options().write(true).open(&out_path) {
            let _ = file.set_modified(SystemTime::now());
        }
        return Ok(out_path);
    }

    let list_path = write_concat_list(replay_dir, &chosen)?;

    let res = ffmpeg_command()
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-fflags",
            "+genpts",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&list_path)
        .args(["-map", "0", "-c", "copy"])
        .arg(&out_path)
        .stdin(std::process::Stdio::null())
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
        Some(ms) => {
            let start_s = (ms as f64 / 1000.0 - buffer_seconds.max(1) as f64).max(0.0);
            ("-ss", format!("{start_s:.3}"))
        }
        None => ("-sseof", format!("-{}", buffer_seconds.max(1))),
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
        .stdin(std::process::Stdio::null())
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

fn normalize_cap_key(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    let resolved = if let Ok(canon) = fs::canonicalize(&abs) {
        PathBuf::from(clean_windows_path_string(&canon))
    } else if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        PathBuf::from(clean_windows_path_string(&canon_parent)).join(name)
    } else {
        PathBuf::from(clean_windows_path_string(&abs))
    };
    #[cfg(windows)]
    {
        PathBuf::from(
            resolved
                .to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase(),
        )
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

/// Prune oldest `.mkv` and `.mp4` files across `record_dir` and `clip_dir` if total size exceeds `max_gb`.
pub fn enforce_storage_cap(
    record_dir: &Path,
    clip_dir: &Path,
    exclude_dir: Option<&Path>,
    exclude_file: Option<&Path>,
    protected_keys: &HashSet<PathBuf>,
    max_gb: f64,
) -> usize {
    enforce_storage_cap_with_status(
        record_dir,
        clip_dir,
        exclude_dir,
        exclude_file,
        protected_keys,
        max_gb,
    )
    .0
}

/// Same as `enforce_storage_cap`, returning `(removed_count, over_cap_due_to_protected)`.
pub fn enforce_storage_cap_with_status(
    record_dir: &Path,
    clip_dir: &Path,
    exclude_dir: Option<&Path>,
    exclude_file: Option<&Path>,
    protected_keys: &HashSet<PathBuf>,
    max_gb: f64,
) -> (usize, bool) {
    enforce_storage_cap_excluding(
        record_dir,
        clip_dir,
        exclude_dir,
        exclude_file.as_slice(),
        protected_keys,
        max_gb,
    )
}

/// Same as `enforce_storage_cap_with_status`, excluding multiple files without marking them as pinned/protected.
pub fn enforce_storage_cap_excluding(
    record_dir: &Path,
    clip_dir: &Path,
    exclude_dir: Option<&Path>,
    exclude_files: &[&Path],
    protected_keys: &HashSet<PathBuf>,
    max_gb: f64,
) -> (usize, bool) {
    if !max_gb.is_finite() || max_gb <= 0.0 {
        return (0, false);
    }
    let cap_bytes = (max_gb * 1024.0 * 1024.0 * 1024.0) as u64;
    let exclude_key = exclude_dir.map(normalize_cap_key);
    let exclude_file_keys: HashSet<PathBuf> =
        exclude_files.iter().map(|p| normalize_cap_key(p)).collect();

    let mut dir_keys = HashSet::new();
    let mut dirs = Vec::new();
    for d in [record_dir, clip_dir] {
        let key = normalize_cap_key(d);
        if dir_keys.insert(key) {
            dirs.push(d.to_path_buf());
        }
    }

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for dir in dirs {
        collect_media_for_cap(&dir, 0, exclude_key.as_deref(), &mut seen, &mut files);
    }

    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= cap_bytes {
        return (0, false);
    }

    let now = SystemTime::now();
    // Oldest first.
    files.sort_by_key(|(_, _, mtime)| *mtime);
    let mut removed = 0;
    let mut skipped_protected = false;
    for (path, len, mtime) in files {
        if total <= cap_bytes {
            break;
        }
        let key = normalize_cap_key(&path);
        if exclude_file_keys.contains(&key) {
            continue;
        }
        if protected_keys.contains(&key) {
            skipped_protected = true;
            continue;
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
    let over_cap_due_to_protected = total > cap_bytes && skipped_protected;
    if over_cap_due_to_protected {
        eprintln!(
            "warning: storage cap exceeded ({total} bytes > {cap_bytes} bytes) because pinned/protected files were preserved"
        );
    }
    (removed, over_cap_due_to_protected)
}

/// Return `true` if a `.mkv`/`.mp4` video has an existing sibling with the same stem and counterpart extension.
pub(crate) fn has_counterpart_video_sibling(media_path: &Path) -> bool {
    let Some(ext) = media_path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let counterpart_ext = if ext.eq_ignore_ascii_case("mkv") {
        "mp4"
    } else if ext.eq_ignore_ascii_case("mp4") {
        "mkv"
    } else {
        return false;
    };
    let (Some(parent), Some(stem)) = (
        media_path.parent(),
        media_path.file_stem().and_then(|s| s.to_str()),
    ) else {
        return false;
    };
    let search_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    fs::read_dir(search_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let p = entry.path();
            let same_stem = p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                if cfg!(windows) {
                    s.eq_ignore_ascii_case(stem)
                } else {
                    s == stem
                }
            });
            let is_counterpart = p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(counterpart_ext));
            same_stem && is_counterpart
        })
        || search_dir
            .join(format!("{stem}.{counterpart_ext}"))
            .exists()
}

/// Remove `<stem>_bookmarks.txt` next to a deleted `.mkv` or `.mp4` file if no sibling video with the same stem remains.
pub fn remove_bookmark_sidecar(media_path: &Path) {
    let Some(ext) = media_path.extension().and_then(|e| e.to_str()) else {
        return;
    };
    if !ext.eq_ignore_ascii_case("mkv") && !ext.eq_ignore_ascii_case("mp4") {
        return;
    }
    if has_counterpart_video_sibling(media_path) {
        return;
    }
    let (Some(parent), Some(stem)) = (
        media_path.parent(),
        media_path.file_stem().and_then(|s| s.to_str()),
    ) else {
        return;
    };
    let search_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let sidecar = search_dir.join(format!("{stem}_bookmarks.txt"));
    if sidecar.exists() {
        let _ = fs::remove_file(sidecar);
    }
}

#[cfg(windows)]
fn is_segment_still_open(path: &Path, _modified: SystemTime, _segment_seconds: u32) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ: allow readers, reject active writers (FFmpeg)
        .open(path)
        .is_err()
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
    exclude_key: Option<&Path>,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<(PathBuf, u64, SystemTime)>,
) {
    let dir_key = normalize_cap_key(dir);
    if exclude_key.is_some_and(|ex| ex == dir_key.as_path()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            if depth == 0 {
                collect_media_for_cap(&path, 1, exclude_key, seen, out);
            }
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !ext.eq_ignore_ascii_case("mkv") && !ext.eq_ignore_ascii_case("mp4") {
            continue;
        }
        let key = normalize_cap_key(&path);
        if !seen.insert(key) {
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
        if is_replay_segment_name(name) {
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

        let empty_pins = HashSet::new();
        // Cap is ~1.5 MB; total is 1.2 MB. Without deduplication it would count 2.4 MB and delete!
        let removed = enforce_storage_cap(&dir, &dir, None, None, &empty_pins, 1.5 / 1024.0);
        assert_eq!(removed, 0);
        assert!(f1.exists() && f2.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforce_storage_cap_ignores_nan_and_skips_nested_replay_dir() {
        let dir = std::env::temp_dir().join(format!("rec_cap_nest_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let clip_dir = dir.join("clips");
        let replay_dir = rec_dir.join("replay_buffer");
        fs::create_dir_all(&rec_dir).unwrap();
        fs::create_dir_all(&clip_dir).unwrap();
        fs::create_dir_all(&replay_dir).unwrap();

        let old_rec = rec_dir.join("old.mkv");
        let live_seg = replay_dir.join("seg000.mkv");
        fs::write(&old_rec, vec![0u8; 800_000]).unwrap();
        fs::write(&live_seg, vec![0u8; 800_000]).unwrap();

        let old_time = SystemTime::now() - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&old_rec)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        fs::File::options()
            .write(true)
            .open(&live_seg)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        let empty_pins = HashSet::new();
        // NaN cap must be a no-op.
        assert_eq!(
            enforce_storage_cap(
                &rec_dir,
                &clip_dir,
                Some(&replay_dir),
                None,
                &empty_pins,
                f64::NAN
            ),
            0
        );
        assert!(old_rec.exists() && live_seg.exists());

        // Cap ~0.5 MB: old_rec (0.8 MB) is pruned, while nested replay_dir/seg000.mkv is untouched.
        let removed = enforce_storage_cap(
            &rec_dir,
            &clip_dir,
            Some(&replay_dir),
            None,
            &empty_pins,
            0.5 / 1024.0,
        );
        assert_eq!(removed, 1);
        assert!(!old_rec.exists());
        assert!(live_seg.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforce_storage_cap_skips_excluded_active_file_even_with_old_mtime() {
        let dir = std::env::temp_dir().join(format!("rec_cap_exfile_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let clip_dir = dir.join("clips");
        fs::create_dir_all(&rec_dir).unwrap();
        fs::create_dir_all(&clip_dir).unwrap();

        let active = rec_dir.join("active.mkv");
        let older = rec_dir.join("older.mkv");
        fs::write(&active, vec![0u8; 800_000]).unwrap();
        fs::write(&older, vec![0u8; 800_000]).unwrap();

        // Give the active file an older mtime than the 5-second protection window.
        let very_old = SystemTime::now() - Duration::from_secs(3600);
        let somewhat_old = SystemTime::now() - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&active)
            .unwrap()
            .set_modified(very_old)
            .unwrap();
        fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(somewhat_old)
            .unwrap();

        let empty_pins = HashSet::new();
        let removed = enforce_storage_cap(
            &rec_dir,
            &clip_dir,
            None,
            Some(&active),
            &empty_pins,
            0.9 / 1024.0,
        );
        assert_eq!(removed, 1);
        assert!(active.exists());
        assert!(!older.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_bookmark_sidecar_supports_mp4_and_preserves_shared_siblings() {
        let dir = std::env::temp_dir().join(format!("rec_sidecar_sib_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mkv = dir.join("clip.mkv");
        let mp4 = dir.join("clip.mp4");
        let shared_sidecar = dir.join("clip_bookmarks.txt");
        fs::write(&mkv, b"mkv").unwrap();
        fs::write(&mp4, b"mp4").unwrap();
        fs::write(&shared_sidecar, "00:00:01.000\n").unwrap();

        // Deleting .mkv while sibling .mp4 exists preserves the shared sidecar.
        fs::remove_file(&mkv).unwrap();
        remove_bookmark_sidecar(&mkv);
        assert!(shared_sidecar.exists());

        // Deleting the remaining .mp4 removes the sidecar.
        fs::remove_file(&mp4).unwrap();
        remove_bookmark_sidecar(&mp4);
        assert!(!shared_sidecar.exists());

        // Solo .mp4 also cleans up its sidecar.
        let solo = dir.join("solo.MP4");
        let solo_sidecar = dir.join("solo_bookmarks.txt");
        fs::write(&solo, b"mp4").unwrap();
        fs::write(&solo_sidecar, "00:00:02.000\n").unwrap();
        fs::remove_file(&solo).unwrap();
        remove_bookmark_sidecar(&solo);
        assert!(!solo_sidecar.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_clip_single_segment_refreshes_mtime_past_storage_cap_grace() {
        let dir = std::env::temp_dir().join(format!("rec_replay_mtime_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let replay_dir = dir.join("replay_buffer");
        let clip_dir = dir.join("clips");
        fs::create_dir_all(&rec_dir).unwrap();
        fs::create_dir_all(&replay_dir).unwrap();
        fs::create_dir_all(&clip_dir).unwrap();

        let seg = replay_dir.join("seg000.mkv");
        fs::write(&seg, vec![0u8; 800_000]).unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&seg)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        let saved = save_clip(&replay_dir, &clip_dir, 30, 30, None).unwrap();
        let saved_mtime = fs::metadata(&saved).unwrap().modified().unwrap();
        assert!(saved_mtime > old_time);

        // Immediately enforce a cap smaller than the saved clip: the 5s grace window protects it.
        let empty_pins = HashSet::new();
        let removed = enforce_storage_cap(
            &rec_dir,
            &clip_dir,
            Some(&replay_dir),
            None,
            &empty_pins,
            0.1 / 1024.0,
        );
        assert_eq!(removed, 0);
        assert!(saved.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforce_storage_cap_skips_protected_pinned_files_and_reports_over_cap() {
        let dir = std::env::temp_dir().join(format!("rec_cap_pinned_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let clip_dir = dir.join("clips");
        fs::create_dir_all(&rec_dir).unwrap();
        fs::create_dir_all(&clip_dir).unwrap();

        let pinned = rec_dir.join("pinned.mkv");
        let unpinned = rec_dir.join("unpinned.mkv");
        fs::write(&pinned, vec![0u8; 800_000]).unwrap();
        fs::write(&unpinned, vec![0u8; 800_000]).unwrap();

        let old_pinned = SystemTime::now() - Duration::from_secs(7200);
        let old_unpinned = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&pinned)
            .unwrap()
            .set_modified(old_pinned)
            .unwrap();
        fs::File::options()
            .write(true)
            .open(&unpinned)
            .unwrap()
            .set_modified(old_unpinned)
            .unwrap();

        let mut protected = HashSet::new();
        protected.insert(normalize_cap_key(&pinned));

        // Cap ~0.5 MB: unpinned (0.8 MB) is deleted, pinned (0.8 MB) survives, and over_cap is true.
        let (removed, over_cap) = enforce_storage_cap_with_status(
            &rec_dir,
            &clip_dir,
            None,
            None,
            &protected,
            0.5 / 1024.0,
        );
        assert_eq!(removed, 1);
        assert!(over_cap);
        assert!(pinned.exists());
        assert!(!unpinned.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforce_storage_cap_excluding_protects_two_files_without_marking_protected() {
        let dir = std::env::temp_dir().join(format!("rec_cap_ex2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let clip_dir = dir.join("clips");
        fs::create_dir_all(&rec_dir).unwrap();
        fs::create_dir_all(&clip_dir).unwrap();

        let active_rec = rec_dir.join("active.mkv");
        let new_clip = clip_dir.join("clip.mkv");
        let older_clip = clip_dir.join("older.mkv");
        fs::write(&active_rec, vec![0u8; 800_000]).unwrap();
        fs::write(&new_clip, vec![0u8; 800_000]).unwrap();
        fs::write(&older_clip, vec![0u8; 800_000]).unwrap();

        let old = SystemTime::now() - Duration::from_secs(3600);
        for f in [&active_rec, &new_clip, &older_clip] {
            fs::File::options()
                .write(true)
                .open(f)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }

        let empty_pins = HashSet::new();
        let (removed, over_cap_due_to_protected) = enforce_storage_cap_excluding(
            &rec_dir,
            &clip_dir,
            None,
            &[active_rec.as_path(), new_clip.as_path()],
            &empty_pins,
            0.5 / 1024.0,
        );
        assert_eq!(removed, 1);
        assert!(!over_cap_due_to_protected);
        assert!(active_rec.exists());
        assert!(new_clip.exists());
        assert!(!older_clip.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_pinned_keys_is_atomic_and_leaves_no_tmp_files() {
        let dir = std::env::temp_dir().join(format!("rec_pin_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut keys = HashSet::new();
        keys.insert(dir.join("clip_a.mkv"));
        keys.insert(dir.join("clip_b.mkv"));
        save_pinned_keys(&dir, &keys).unwrap();

        let loaded = load_pinned_keys(&dir);
        assert_eq!(loaded.len(), 2);

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn is_segment_still_open_distinguishes_read_vs_write_handles() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("rec_seg_open_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let seg = dir.join("seg000.mkv");
        fs::write(&seg, b"segment").unwrap();

        // A concurrent reader (e.g. Defender / Search Indexer) with FILE_SHARE_READ | FILE_SHARE_WRITE
        // must not cause is_segment_still_open to return true.
        let reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2)
            .open(&seg)
            .unwrap();
        assert!(!is_segment_still_open(&seg, SystemTime::now(), 5));
        drop(reader);

        // An active writer (e.g. FFmpeg) with FILE_SHARE_READ must return true.
        let writer = fs::OpenOptions::new()
            .write(true)
            .share_mode(1)
            .open(&seg)
            .unwrap();
        assert!(is_segment_still_open(&seg, SystemTime::now(), 5));
        drop(writer);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_segment_name_matches_only_seg_digits_mkv() {
        assert!(is_replay_segment_name("seg000.mkv"));
        assert!(is_replay_segment_name("seg9999.mkv"));
        assert!(!is_replay_segment_name("seg.mkv"));
        assert!(!is_replay_segment_name("sega_clip.mkv"));
        assert!(!is_replay_segment_name("seg001_trim.mkv"));
        assert!(!is_replay_segment_name("seg001.mp4"));
    }

    #[test]
    fn clear_segments_and_collect_segments_ignore_unrelated_seg_files() {
        let dir = std::env::temp_dir().join(format!("rec_seg_match_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let seg0 = dir.join("seg000.mkv");
        let seg1 = dir.join("seg001.mkv");
        let unrelated = dir.join("sega_clip.mkv");
        let trimmed = dir.join("seg001_trim.mkv");
        fs::write(&seg0, b"data").unwrap();
        fs::write(&seg1, b"data").unwrap();
        fs::write(&unrelated, b"keep").unwrap();
        fs::write(&trimmed, b"keep").unwrap();

        let collected = collect_segments(&dir).unwrap();
        let names: Vec<_> = collected
            .iter()
            .filter_map(|(p, _)| p.file_name().and_then(|n| n.to_str()))
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"seg000.mkv"));
        assert!(names.contains(&"seg001.mkv"));

        clear_segments(&dir);
        assert!(!seg0.exists());
        assert!(!seg1.exists());
        assert!(unrelated.exists());
        assert!(trimmed.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_media_for_cap_skips_symlinks() {
        let dir = std::env::temp_dir().join(format!("rec_cap_symlink_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let outside_dir = dir.join("outside");
        fs::create_dir_all(&rec_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let real_file = rec_dir.join("real.mkv");
        let outside_file = outside_dir.join("secret.mkv");
        fs::write(&real_file, b"real").unwrap();
        fs::write(&outside_file, b"secret").unwrap();

        let link_file = rec_dir.join("link.mkv");
        let link_dir = rec_dir.join("link_dir");
        #[cfg(unix)]
        let (f_res, d_res) = (
            std::os::unix::fs::symlink(&outside_file, &link_file),
            std::os::unix::fs::symlink(&outside_dir, &link_dir),
        );
        #[cfg(windows)]
        let (f_res, d_res) = (
            std::os::windows::fs::symlink_file(&outside_file, &link_file),
            std::os::windows::fs::symlink_dir(&outside_dir, &link_dir),
        );
        if f_res.is_err() || d_res.is_err() {
            // Symlink creation requires elevated privileges or Developer Mode on Windows.
            let _ = fs::remove_dir_all(&dir);
            return;
        }

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        collect_media_for_cap(&rec_dir, 0, None, &mut seen, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, real_file);

        let _ = fs::remove_dir_all(&dir);
    }
}
