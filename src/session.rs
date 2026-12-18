use crate::config::Config;
use crate::windows_enum;
use chrono::Local;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Return true if microphone capture is enabled and configured to a non-empty, non-`(none)` device.
pub fn has_mic_configured(cfg: &Config) -> bool {
    let dev = cfg.audio.device.trim();
    cfg.audio.enabled && !dev.is_empty() && !dev.eq_ignore_ascii_case("(none)")
}

/// Resolve the destination clip directory and optional filename prefix for the foreground app.
pub fn resolve_clip_target(cfg: &Config) -> (PathBuf, Option<String>) {
    let base_clip_dir = cfg.resolve_output_dir(&cfg.output.clip_dir, "clips");
    let slug = if cfg.output.auto_name_by_app || cfg.output.auto_folder_by_app {
        windows_enum::foreground_app_slug()
    } else {
        None
    };
    let dir = if cfg.output.auto_folder_by_app {
        slug.as_ref()
            .map(|s| base_clip_dir.join(s))
            .unwrap_or(base_clip_dir)
    } else {
        base_clip_dir
    };
    let prefix = if cfg.output.auto_name_by_app {
        slug
    } else {
        None
    };
    (dir, prefix)
}

/// Build a unique timestamped `.mkv` output path under `record_dir` (and optional per-app folder).
pub fn make_recording_path(cfg: &Config) -> Result<PathBuf, String> {
    let slug = if cfg.output.auto_name_by_app || cfg.output.auto_folder_by_app {
        windows_enum::foreground_app_slug()
    } else {
        None
    };
    let mut dir = cfg.resolve_output_dir(&cfg.output.record_dir, "recordings");
    if cfg.output.auto_folder_by_app
        && let Some(s) = &slug
    {
        dir = dir.join(s);
    }
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
    let prefix = if cfg.output.auto_name_by_app {
        slug.as_deref().map(|s| format!("{s}_")).unwrap_or_default()
    } else {
        String::new()
    };
    let mut path = dir.join(format!("{prefix}{stamp}.mkv"));
    let mut suffix = 1u32;
    while path.exists() {
        path = dir.join(format!("{prefix}{stamp}_{suffix}.mkv"));
        suffix += 1;
    }
    Ok(path)
}

/// Return the `<stem>_bookmarks.txt` sidecar path associated with a media file.
pub fn bookmark_sidecar_path(media_path: &Path) -> PathBuf {
    let stem = media_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let parent = media_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join(format!("{stem}_bookmarks.txt"))
}

/// A named (or unnamed) bookmark timestamp in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Bookmark {
    pub time_s: f64,
    pub label: String,
}

fn format_bookmark_ms(total_ms: u64) -> String {
    let hours = total_ms / 3_600_000;
    let mins = (total_ms % 3_600_000) / 60_000;
    let secs = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    format!("{hours:02}:{mins:02}:{secs:02}.{ms:03}")
}

/// Format seconds as `HH:MM:SS.mmm` for `<stem>_bookmarks.txt`.
pub fn format_bookmark_timestamp(time_s: f64) -> String {
    let clamped = if time_s.is_finite() && time_s > 0.0 {
        time_s
    } else {
        0.0
    };
    format_bookmark_ms((clamped * 1000.0).round() as u64)
}

/// Parse a bookmark line into a `Bookmark` with optional label.
pub fn parse_bookmark_line(line: &str) -> Option<Bookmark> {
    let parse_non_neg = |s: &str| -> Option<f64> {
        let v = s.parse::<f64>().ok()?;
        (v.is_finite() && v >= 0.0).then_some(v)
    };
    let trimmed = line.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return None;
    }
    let (token, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };
    let parts: Vec<&str> = token.split(':').collect();
    let secs = match parts.as_slice() {
        [h, m, s] => parse_non_neg(h)? * 3600.0 + parse_non_neg(m)? * 60.0 + parse_non_neg(s)?,
        [m, s] => parse_non_neg(m)? * 60.0 + parse_non_neg(s)?,
        [s] => parse_non_neg(s)?,
        _ => return None,
    };
    (secs.is_finite() && secs >= 0.0).then(|| Bookmark {
        time_s: secs,
        label: rest.to_string(),
    })
}

fn sort_and_dedup_bookmarks(mut marks: Vec<Bookmark>) -> Vec<Bookmark> {
    marks.retain(|b| b.time_s.is_finite() && b.time_s >= 0.0);
    for b in &mut marks {
        b.label = b.label.replace(['\r', '\n'], " ").trim().to_string();
    }
    marks.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
    let mut out: Vec<Bookmark> = Vec::with_capacity(marks.len());
    for bm in marks {
        if let Some(last) = out.last_mut()
            && (bm.time_s - last.time_s).abs() < 0.001
        {
            if last.label.is_empty() && !bm.label.is_empty() {
                last.label = bm.label;
            }
            continue;
        }
        out.push(bm);
    }
    out
}

/// Read sorted, deduplicated bookmark entries from `<stem>_bookmarks.txt`.
pub fn read_bookmark_entries(media_path: &Path) -> Vec<Bookmark> {
    let Ok(body) = fs::read_to_string(bookmark_sidecar_path(media_path)) else {
        return Vec::new();
    };
    sort_and_dedup_bookmarks(body.lines().filter_map(parse_bookmark_line).collect())
}

/// Write sorted, deduplicated bookmarks to `<stem>_bookmarks.txt` (or remove it if empty).
pub fn write_bookmarks(media_path: &Path, bookmarks: &[Bookmark]) -> Result<PathBuf, String> {
    let sidecar = bookmark_sidecar_path(media_path);
    let cleaned = sort_and_dedup_bookmarks(bookmarks.to_vec());
    if cleaned.is_empty() {
        if sidecar.exists() {
            fs::remove_file(&sidecar)
                .map_err(|e| format!("failed to remove {}: {e}", sidecar.display()))?;
        }
        return Ok(sidecar);
    }
    let mut body = String::new();
    for bm in &cleaned {
        let ts = format_bookmark_timestamp(bm.time_s);
        if bm.label.is_empty() {
            body.push_str(&format!("{ts}\n"));
        } else {
            body.push_str(&format!("{ts} {}\n", bm.label));
        }
    }
    fs::write(&sidecar, body).map_err(|e| format!("failed to write {}: {e}", sidecar.display()))?;
    Ok(sidecar)
}

/// Format bookmarks as YouTube description chapters (`00:00 Intro`, `01:23 Boss`, ...).
pub fn format_youtube_chapters(bookmarks: &[Bookmark]) -> String {
    let cleaned = sort_and_dedup_bookmarks(bookmarks.to_vec());
    if cleaned.is_empty() {
        return String::new();
    }

    let mut entries: Vec<(u64, String)> = Vec::with_capacity(cleaned.len() + 1);
    let mut last_sec: Option<u64> = None;
    let first_sec = cleaned[0].time_s.floor() as u64;
    if first_sec > 0 {
        entries.push((0, "Intro".to_string()));
        last_sec = Some(0);
    }
    for (idx, bm) in cleaned.iter().enumerate() {
        let mut sec = bm.time_s.floor() as u64;
        if let Some(prev) = last_sec
            && sec <= prev
        {
            sec = prev.saturating_add(1);
        }
        last_sec = Some(sec);
        let label = if bm.label.is_empty() {
            format!("Bookmark {}", idx + 1)
        } else {
            bm.label.clone()
        };
        entries.push((sec, label));
    }

    let use_hours = entries.last().is_some_and(|(sec, _)| *sec >= 3600);
    let fmt_yt = |total_secs: u64| -> String {
        if use_hours {
            let h = total_secs / 3600;
            let m = (total_secs % 3600) / 60;
            let s = total_secs % 60;
            format!("{h}:{m:02}:{s:02}")
        } else {
            let m = total_secs / 60;
            let s = total_secs % 60;
            format!("{m:02}:{s:02}")
        }
    };

    entries
        .into_iter()
        .map(|(sec, label)| format!("{} {label}", fmt_yt(sec)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Append a formatted timestamp line (`HH:MM:SS.mmm`) to `<stem>_bookmarks.txt` next to `active_mkv`.
pub fn append_bookmark(active_mkv: &Path, out_time_ms: u64) -> Result<(String, PathBuf), String> {
    let ts = format_bookmark_ms(out_time_ms);
    let sidecar = bookmark_sidecar_path(active_mkv);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&sidecar)
        .map_err(|e| format!("failed to open {}: {e}", sidecar.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("failed to stat {}: {e}", sidecar.display()))?
        .len();
    if len > 0 {
        file.seek(SeekFrom::End(-1))
            .map_err(|e| format!("failed to seek {}: {e}", sidecar.display()))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)
            .map_err(|e| format!("failed to read {}: {e}", sidecar.display()))?;
        if last[0] != b'\n' {
            file.write_all(b"\n")
                .map_err(|e| format!("failed to write bookmark: {e}"))?;
        }
    }
    writeln!(file, "{ts}").map_err(|e| format!("failed to write bookmark: {e}"))?;
    Ok((ts, sidecar))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_mic_configured_checks_enabled_and_device_name() {
        let mut cfg = Config::default();
        assert!(!has_mic_configured(&cfg));
        cfg.audio.enabled = true;
        assert!(!has_mic_configured(&cfg));
        cfg.audio.device = "(None)".into();
        assert!(!has_mic_configured(&cfg));
        cfg.audio.device = "USB Mic".into();
        assert!(has_mic_configured(&cfg));
    }

    #[test]
    fn append_bookmark_writes_formatted_timestamp_sidecar() {
        let dir = std::env::temp_dir().join(format!("rec_bm_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mkv = dir.join("clip.mkv");
        let (ts, sidecar) = append_bookmark(&mkv, 3_661_234).unwrap();
        assert_eq!(ts, "01:01:01.234");
        assert_eq!(fs::read_to_string(sidecar).unwrap().trim(), "01:01:01.234");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_bookmarks_parses_sorts_and_deduplicates_sidecar() {
        let dir = std::env::temp_dir().join(format!("rec_bm_read_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mkv = dir.join("match.mkv");
        let sidecar = bookmark_sidecar_path(&mkv);
        fs::write(
            &sidecar,
            "00:01:30.500\ninvalid\n00:00:12.000 boss\n00:01:30.500\n45.250\n",
        )
        .unwrap();

        let marks = read_bookmark_entries(&mkv);
        assert_eq!(marks.len(), 3);
        assert!((marks[0].time_s - 12.0).abs() < 1e-6);
        assert_eq!(marks[0].label, "boss");
        assert!((marks[1].time_s - 45.25).abs() < 1e-6);
        assert!((marks[2].time_s - 90.5).abs() < 1e-6);
        assert_eq!(parse_bookmark_line("00:-1:90"), None);
        assert_eq!(parse_bookmark_line("-5"), None);
        assert_eq!(parse_bookmark_line("NaN"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_bookmarks_and_format_youtube_chapters() {
        let dir = std::env::temp_dir().join(format!("rec_bm_yt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mkv = dir.join("vod.mkv");

        let entries = vec![
            Bookmark {
                time_s: 90.5,
                label: "Boss Fight".into(),
            },
            Bookmark {
                time_s: 12.2,
                label: "".into(),
            },
        ];
        let sidecar = write_bookmarks(&mkv, &entries).unwrap();
        assert!(sidecar.exists());

        let loaded = read_bookmark_entries(&mkv);
        assert_eq!(loaded.len(), 2);
        assert!((loaded[0].time_s - 12.2).abs() < 1e-3);
        assert_eq!(loaded[0].label, "");
        assert!((loaded[1].time_s - 90.5).abs() < 1e-3);
        assert_eq!(loaded[1].label, "Boss Fight");

        let yt = format_youtube_chapters(&loaded);
        assert_eq!(yt, "00:00 Intro\n00:12 Bookmark 1\n01:30 Boss Fight");

        let hour_yt = format_youtube_chapters(&[
            Bookmark {
                time_s: 0.0,
                label: "Start".into(),
            },
            Bookmark {
                time_s: 3665.0,
                label: "Finale".into(),
            },
        ]);
        assert_eq!(hour_yt, "0:00:00 Start\n1:01:05 Finale");

        write_bookmarks(&mkv, &[]).unwrap();
        assert!(!sidecar.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_youtube_chapters_handles_one_hour_boundary_without_60_00() {
        let marks = vec![
            Bookmark {
                time_s: 3599.1,
                label: "Before".into(),
            },
            Bookmark {
                time_s: 3599.8,
                label: "AtHour".into(),
            },
        ];
        let out = format_youtube_chapters(&marks);
        assert_eq!(out, "0:00:00 Intro\n0:59:59 Before\n1:00:00 AtHour");
        assert!(!out.contains("60:00"));
    }

    #[test]
    fn bookmark_sidecar_path_anchors_bare_relative_filename_to_dot() {
        assert_eq!(
            bookmark_sidecar_path(Path::new("clip.mkv")),
            Path::new(".").join("clip_bookmarks.txt")
        );
    }

    #[test]
    fn format_youtube_chapters_does_not_overflow_on_huge_timestamps() {
        let marks = vec![
            Bookmark {
                time_s: 1e20,
                label: "Huge1".into(),
            },
            Bookmark {
                time_s: 2e20,
                label: "Huge2".into(),
            },
        ];
        let out = format_youtube_chapters(&marks);
        assert!(out.contains("Huge1"));
        assert!(out.contains("Huge2"));
    }

    #[test]
    fn parse_bookmark_line_strips_utf8_bom() {
        let bm = parse_bookmark_line("\u{FEFF}00:01:02.500 First highlight")
            .expect("BOM-prefixed line should parse");
        assert!((bm.time_s - 62.5).abs() < 1e-6);
        assert_eq!(bm.label, "First highlight");
    }

    #[test]
    fn append_bookmark_inserts_newline_when_existing_file_lacks_trailing_newline() {
        let dir = std::env::temp_dir().join(format!(
            "rec_bm_newline_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mkv = dir.join("match.mkv");
        let sidecar = bookmark_sidecar_path(&mkv);
        fs::write(&sidecar, "00:00:10.000 Intro").unwrap();

        append_bookmark(&mkv, 25_000).unwrap();

        let content = fs::read_to_string(&sidecar).unwrap();
        assert_eq!(content, "00:00:10.000 Intro\n00:00:25.000\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
