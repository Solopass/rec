use super::{MediaFile, RecState, normalize_media_key};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CachedMediaMeta {
    pub file_bytes: u64,
    pub modified_unix_ms: u64,
    pub duration_s: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub audio_streams: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LibraryCache {
    pub entries: BTreeMap<String, CachedMediaMeta>,
}

pub(crate) fn system_time_to_unix_ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

impl LibraryCache {
    pub(crate) fn cache_path(root: &Path) -> PathBuf {
        root.join("library_cache.toml")
    }

    pub(crate) fn load(root: &Path) -> Self {
        let path = Self::cache_path(root);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        match toml::from_str::<Self>(&raw) {
            Ok(parsed) => parsed,
            Err(e) => {
                eprintln!("warning: failed to parse {}: {e}", path.display());
                Self::default()
            }
        }
    }

    pub(crate) fn save(&self, root: &Path) -> Result<(), String> {
        let path = Self::cache_path(root);
        if self.entries.is_empty() {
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
        let body = toml::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize library cache: {e}"))?;
        static CACHE_SAVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = CACHE_SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp_path = parent.join(format!(
            ".library_cache.toml.{}.{seq}.tmp",
            std::process::id()
        ));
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

    pub(crate) fn key_for(canon_path: &Path) -> String {
        canon_path.to_string_lossy().into_owned()
    }

    pub(crate) fn get_if_fresh(
        &self,
        canon_path: &Path,
        file_bytes: u64,
        modified: SystemTime,
    ) -> Option<&CachedMediaMeta> {
        let key = Self::key_for(canon_path);
        let entry = self.entries.get(&key)?;
        if entry.file_bytes == file_bytes
            && entry.modified_unix_ms == system_time_to_unix_ms(modified)
        {
            Some(entry)
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upsert(
        &mut self,
        canon_path: &Path,
        file_bytes: u64,
        modified: SystemTime,
        duration_s: Option<f64>,
        width: Option<u32>,
        height: Option<u32>,
        audio_streams: Option<usize>,
    ) {
        let key = Self::key_for(canon_path);
        let modified_unix_ms = system_time_to_unix_ms(modified);
        let prev = self
            .entries
            .get(&key)
            .filter(|e| e.file_bytes == file_bytes && e.modified_unix_ms == modified_unix_ms);
        let entry = CachedMediaMeta {
            file_bytes,
            modified_unix_ms,
            duration_s: duration_s.or_else(|| prev.and_then(|p| p.duration_s)),
            width: width.or_else(|| prev.and_then(|p| p.width)),
            height: height.or_else(|| prev.and_then(|p| p.height)),
            audio_streams: audio_streams.or_else(|| prev.and_then(|p| p.audio_streams)),
        };
        self.entries.insert(key, entry);
    }

    pub(crate) fn rename_entry(&mut self, old_canon: &Path, new_canon: &Path) -> bool {
        let old_key = Self::key_for(old_canon);
        let new_key = Self::key_for(new_canon);
        if old_key == new_key {
            return false;
        }
        if let Some(entry) = self.entries.remove(&old_key) {
            self.entries.insert(new_key, entry);
            true
        } else {
            false
        }
    }

    pub(crate) fn prune_for_scanned_dirs(
        &mut self,
        scanned_dirs: &[PathBuf],
        valid_canons: &HashSet<PathBuf>,
    ) -> bool {
        const MAX_CACHE_ENTRIES: usize = 2000;
        let before = self.entries.len();
        self.entries.retain(|k, _| {
            let p = Path::new(k);
            if valid_canons.contains(p) {
                return true;
            }
            // Only drop missing entries that belong to one of the existing directories scanned right now.
            !scanned_dirs.iter().any(|dir| p.starts_with(dir))
        });
        while self.entries.len() > MAX_CACHE_ENTRIES {
            let Some(first_key) = self.entries.keys().next().cloned() else {
                break;
            };
            self.entries.remove(&first_key);
        }
        self.entries.len() != before
    }
}

pub(crate) struct LibraryScanResult {
    pub scan_gen: u64,
    pub files: Vec<MediaFile>,
    pub scanned_dirs: Vec<PathBuf>,
}

pub(crate) fn existing_dir_keys(dirs: &[&Path]) -> Vec<PathBuf> {
    dirs.iter()
        .filter(|d| d.is_dir())
        .map(|d| normalize_media_key(d))
        .collect()
}

pub(crate) fn scan_library_dirs(
    rec_dir: &Path,
    clip_dir: &Path,
    shot_dir: &Path,
    replay_dir: &Path,
    pinned_media: &HashSet<PathBuf>,
    cache: &LibraryCache,
) -> Vec<MediaFile> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut files = Vec::new();
    let clip_canon = normalize_media_key(clip_dir);
    let shot_canon = normalize_media_key(shot_dir);
    let replay_canon = normalize_media_key(replay_dir);

    collect_media_dir(
        rec_dir,
        "Recording",
        &["mkv", "mp4", "gif", "webp"],
        Some(&replay_canon),
        &[clip_canon, shot_canon],
        &mut seen,
        &mut files,
    );
    collect_media_dir(
        clip_dir,
        "Clip",
        &["mkv", "mp4", "gif", "webp"],
        Some(&replay_canon),
        &[],
        &mut seen,
        &mut files,
    );
    collect_media_dir(
        shot_dir,
        "Screenshot",
        &["png"],
        Some(&replay_canon),
        &[],
        &mut seen,
        &mut files,
    );
    for item in &mut files {
        item.pinned = pinned_media.contains(&item.canon_path);
        if item.duration_s.is_none()
            && let Some(entry) =
                cache.get_if_fresh(&item.canon_path, item.file_bytes, item.modified)
        {
            item.duration_s = entry.duration_s;
        }
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.modified));
    files
}

impl RecState {
    #[cfg(test)]
    pub(crate) fn refresh_library_sync(&mut self) {
        let rec_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.record_dir, "recordings");
        let clip_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.clip_dir, "clips");
        let shot_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.screenshot_dir, "screenshots");
        let replay_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.replay_dir, "replay_buffer");
        let files = scan_library_dirs(
            &rec_dir,
            &clip_dir,
            &shot_dir,
            &replay_dir,
            &self.pinned_media,
            &self.library_cache,
        );
        let scanned_dirs = existing_dir_keys(&[&rec_dir, &clip_dir, &shot_dir]);
        self.apply_scanned_library(files, &scanned_dirs);
    }

    pub(crate) fn apply_scanned_library(
        &mut self,
        mut files: Vec<MediaFile>,
        scanned_dirs: &[PathBuf],
    ) {
        for item in &mut files {
            item.pinned = self.pinned_media.contains(&item.canon_path);
            if let Some(entry) =
                self.library_cache
                    .get_if_fresh(&item.canon_path, item.file_bytes, item.modified)
            {
                item.duration_s = entry.duration_s;
            }
        }
        let valid_canons: HashSet<PathBuf> = files.iter().map(|f| f.canon_path.clone()).collect();
        if self
            .library_cache
            .prune_for_scanned_dirs(scanned_dirs, &valid_canons)
        {
            let _ = self.library_cache.save(&self.app_root());
        }
        self.media_files = files;
        self.library_rev = self.library_rev.wrapping_add(1);
    }

    pub(crate) fn refresh_library(&mut self) {
        #[cfg(test)]
        {
            self.refresh_library_sync();
        }
        #[cfg(not(test))]
        {
            self.refresh_library_async();
        }
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn refresh_library_async(&mut self) {
        if self.library_scan_in_flight {
            self.library_scan_gen = self.library_scan_gen.wrapping_add(1);
            self.library_rescan_pending = true;
            return;
        }
        self.library_scan_gen = self.library_scan_gen.wrapping_add(1);
        let scan_gen = self.library_scan_gen;
        self.library_scan_in_flight = true;
        self.library_rescan_pending = false;

        let rec_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.record_dir, "recordings");
        let clip_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.clip_dir, "clips");
        let shot_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.screenshot_dir, "screenshots");
        let replay_dir = self
            .cfg
            .resolve_output_dir(&self.cfg.output.replay_dir, "replay_buffer");
        let pinned = self.pinned_media.clone();
        let cache = self.library_cache.clone();
        let wake = Arc::clone(&self.wakeup);
        let (tx, rx) = mpsc::channel();
        self.library_scan_rx = Some(rx);

        thread::spawn(move || {
            let files =
                scan_library_dirs(&rec_dir, &clip_dir, &shot_dir, &replay_dir, &pinned, &cache);
            let scanned_dirs = existing_dir_keys(&[&rec_dir, &clip_dir, &shot_dir]);
            let _ = tx.send(LibraryScanResult {
                scan_gen,
                files,
                scanned_dirs,
            });
            wake();
        });
    }
}

pub(crate) fn collect_media_dir(
    dir: &Path,
    kind: &'static str,
    exts: &[&str],
    replay_canon: Option<&Path>,
    exclude_subdirs: &[PathBuf],
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<MediaFile>,
) {
    collect_media_dir_depth(dir, kind, exts, replay_canon, exclude_subdirs, 0, seen, out);
}

#[allow(clippy::too_many_arguments)]
fn collect_media_dir_depth(
    dir: &Path,
    kind: &'static str,
    exts: &[&str],
    replay_canon: Option<&Path>,
    exclude_subdirs: &[PathBuf],
    depth: u8,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<MediaFile>,
) {
    let dir_canon = normalize_media_key(dir);
    if replay_canon.is_some_and(|r| dir_canon == r) {
        return;
    }
    if depth > 0 && exclude_subdirs.iter().any(|ex| ex == &dir_canon) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth == 0 {
                collect_media_dir_depth(
                    &path,
                    kind,
                    exts,
                    replay_canon,
                    exclude_subdirs,
                    1,
                    seen,
                    out,
                );
            }
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !exts.iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            continue;
        }
        let canon = normalize_media_key(&path);
        if !seen.insert(canon.clone()) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let is_video = ext.eq_ignore_ascii_case("mkv") || ext.eq_ignore_ascii_case("mp4");
        let has_bookmarks = is_video && crate::session::bookmark_sidecar_path(&path).is_file();
        let file_bytes = meta.len();
        out.push(MediaFile {
            path,
            canon_path: canon,
            name,
            kind,
            size_mb: file_bytes as f64 / (1024.0 * 1024.0),
            file_bytes,
            modified,
            has_bookmarks,
            pinned: false,
            duration_s: None,
        });
    }
}

pub(crate) fn open_in_shell(path: &Path, create_dir: bool) {
    if create_dir {
        let _ = fs::create_dir_all(path);
    }
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let clean = crate::config::clean_windows_path_string(&abs);
    #[cfg(windows)]
    let clean = clean.replace('/', "\\");
    let _ = Command::new("explorer.exe").arg(clean).spawn();
}

#[cfg(windows)]
pub(crate) fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };

    if !path.exists() {
        return Err(format!("File not found: {}", path.display()));
    }
    let abs = fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    });
    let clean = crate::config::clean_windows_path_string(&abs).replace('/', "\\");
    let mut wide: Vec<u16> = clean.encode_utf16().collect();
    wide.push(0);
    wide.push(0); // double-null terminated

    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: wide.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc == 0 && op.fAnyOperationsAborted == 0 {
        Ok(())
    } else {
        Err(format!("Recycle Bin operation failed (code {rc})"))
    }
}

#[cfg(not(windows))]
pub(crate) fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|e| format!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_cache_save_is_atomic_and_leaves_no_tmp_files() {
        let dir = std::env::temp_dir().join(format!("rec_libcache_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut cache = LibraryCache::default();
        cache.entries.insert(
            "clip.mkv".into(),
            CachedMediaMeta {
                file_bytes: 123,
                modified_unix_ms: 456,
                duration_s: Some(10.0),
                width: None,
                height: None,
                audio_streams: Some(2),
            },
        );
        cache.save(&dir).unwrap();

        let loaded = LibraryCache::load(&dir);
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries["clip.mkv"].file_bytes, 123);

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }
}
