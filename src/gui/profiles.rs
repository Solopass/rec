use super::{ActiveKind, RecState};
use crate::config::Config;
use crate::hotkeys::HotkeyListener;
use crate::ui::state::ToastKind;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) fn normalize_config_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    if let Ok(canon) = fs::canonicalize(&abs) {
        return PathBuf::from(crate::config::clean_windows_path_string(&canon));
    }
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return PathBuf::from(crate::config::clean_windows_path_string(&canon_parent)).join(name);
    }
    PathBuf::from(crate::config::clean_windows_path_string(&abs))
}

pub(crate) fn normalize_media_key(path: &Path) -> PathBuf {
    let norm = normalize_config_path(path);
    #[cfg(windows)]
    {
        PathBuf::from(
            norm.to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase(),
        )
    }
    #[cfg(not(windows))]
    {
        norm
    }
}

fn strip_toml_suffix_ci(s: &str) -> &str {
    s.len()
        .checked_sub(5)
        .filter(|&i| s.is_char_boundary(i) && s[i..].eq_ignore_ascii_case(".toml"))
        .map_or(s, |i| &s[..i])
}

/// Convert a `window_exe` regex (such as `(?i)^cs2\.exe$`) into a plain executable name.
pub(crate) fn clean_exe_from_window_config(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("(?i)") {
        s = rest;
    }
    if let Some(rest) = s.strip_prefix('^') {
        s = rest;
    }
    if let Some(rest) = s.strip_suffix('$') {
        s = rest;
    }
    s.replace("\\.", ".").trim().to_string()
}

/// Read the capture target scope (`desktop` monitor or `window`) from a profile TOML file without modifying it.
pub(crate) fn read_profile_target_scope(path: &Path) -> crate::ui::state::ProfileTargetScope {
    use crate::ui::state::ProfileTargetScope;
    let Ok(raw) = fs::read_to_string(path) else {
        return ProfileTargetScope::Unknown;
    };
    let Ok(cfg) = toml::from_str::<Config>(&raw) else {
        return ProfileTargetScope::Unknown;
    };
    let mode = cfg.capture.mode.trim();
    if mode.eq_ignore_ascii_case("window") {
        let exe = clean_exe_from_window_config(&cfg.capture.window_exe);
        let label = if !exe.is_empty() {
            exe
        } else if !cfg.capture.window_title.trim().is_empty() {
            cfg.capture.window_title.trim().to_string()
        } else {
            "Window".to_string()
        };
        ProfileTargetScope::Window { label }
    } else if mode.eq_ignore_ascii_case("desktop") {
        ProfileTargetScope::Desktop {
            monitor_index: cfg.capture.monitor_index,
            hdr_enabled: cfg.capture.hdr_tonemap || cfg.capture.hdr_passthrough,
        }
    } else {
        ProfileTargetScope::Unknown
    }
}

/// Format a concise scope tag for the profile dropdown (e.g. `Mon 0 · HDR`, `Mon 1 · SDR`, `Win`).
pub(crate) fn profile_scope_badge(
    scope: &crate::ui::state::ProfileTargetScope,
    monitors: &[crate::windows_enum::MonitorEntry],
) -> String {
    use crate::ui::state::ProfileTargetScope;
    match scope {
        ProfileTargetScope::Desktop {
            monitor_index,
            hdr_enabled,
        } => {
            if monitors.is_empty() {
                if *hdr_enabled {
                    format!("Mon {monitor_index} · HDR")
                } else {
                    format!("Mon {monitor_index}")
                }
            } else if crate::windows_enum::monitor_hdr_active(monitors, *monitor_index) {
                if *hdr_enabled {
                    format!("Mon {monitor_index} · HDR")
                } else {
                    format!("Mon {monitor_index} · HDR mon")
                }
            } else if *hdr_enabled {
                format!("Mon {monitor_index} · HDR→SDR")
            } else {
                format!("Mon {monitor_index} · SDR")
            }
        }
        ProfileTargetScope::Window { label } => {
            if label.is_empty() || label == "Window" {
                "Win".to_string()
            } else {
                format!("Win · {label}")
            }
        }
        ProfileTargetScope::Unknown => String::new(),
    }
}

impl RecState {
    pub(crate) fn set_hotkeys_suspended(&mut self, suspended: bool) {
        if self.hotkeys_suspended == suspended {
            return;
        }
        self.hotkeys_suspended = suspended;
        if suspended {
            self.hotkeys = None;
        } else {
            let saved = (
                self.saved_cfg.hotkeys.start_stop.clone(),
                self.saved_cfg.hotkeys.save_clip.clone(),
                self.saved_cfg.hotkeys.screenshot.clone(),
                self.saved_cfg.hotkeys.bookmark.clone(),
                self.saved_cfg.hotkeys.mute_mic.clone(),
                self.saved_cfg.hotkeys.toggle_replay.clone(),
            );
            if saved == self.active_hotkeys {
                self.restore_previous_hotkeys();
            } else {
                self.apply_hotkey_tuple(saved);
            }
        }
    }

    fn restore_previous_hotkeys(&mut self) {
        if let Ok(prev) = HotkeyListener::start_with_wakeup(
            &self.active_hotkeys.0,
            &self.active_hotkeys.1,
            &self.active_hotkeys.2,
            &self.active_hotkeys.3,
            &self.active_hotkeys.4,
            &self.active_hotkeys.5,
            Some(Arc::clone(&self.wakeup)),
        ) {
            self.hotkeys = Some(prev);
            self.log("Restored previous global hotkeys");
        }
    }

    pub(super) fn reload_hotkeys_if_changed(&mut self) {
        if self.hotkeys_suspended {
            return;
        }
        let desired = (
            self.cfg.hotkeys.start_stop.clone(),
            self.cfg.hotkeys.save_clip.clone(),
            self.cfg.hotkeys.screenshot.clone(),
            self.cfg.hotkeys.bookmark.clone(),
            self.cfg.hotkeys.mute_mic.clone(),
            self.cfg.hotkeys.toggle_replay.clone(),
        );
        if desired == self.active_hotkeys && self.hotkeys.is_some() {
            return;
        }
        self.apply_hotkey_tuple(desired);
    }

    fn apply_hotkey_tuple(&mut self, desired: (String, String, String, String, String, String)) {
        for (label, spec) in [
            ("start_stop", &desired.0),
            ("save_clip", &desired.1),
            ("screenshot", &desired.2),
            ("bookmark", &desired.3),
            ("mute_mic", &desired.4),
            ("toggle_replay", &desired.5),
        ] {
            if !spec.trim().is_empty()
                && let Err(e) = crate::hotkeys::parse_hotkey(spec)
            {
                self.log(format!("Invalid {label} hotkey '{spec}': {e}"));
                self.status_banner = format!("Hotkey error: {e}");
                self.push_toast(self.status_banner.clone(), ToastKind::Error);
                if self.hotkeys.is_none() {
                    self.restore_previous_hotkeys();
                }
                return;
            }
        }
        self.hotkeys = None;
        match HotkeyListener::start_with_wakeup(
            &desired.0,
            &desired.1,
            &desired.2,
            &desired.3,
            &desired.4,
            &desired.5,
            Some(Arc::clone(&self.wakeup)),
        ) {
            Ok(hk) => {
                for w in &hk.warnings {
                    self.log(format!("Hotkey warning: {w}"));
                    self.push_toast(format!("Hotkey warning: {w}"), ToastKind::Warning);
                }
                self.hotkeys = Some(hk);
                self.active_hotkeys = desired;
                self.log("Updated global hotkeys");
            }
            Err(e) => {
                self.log(format!("Hotkey registration failed: {e}"));
                self.status_banner = format!("Hotkey error: {e}");
                self.push_toast(self.status_banner.clone(), ToastKind::Error);
                // Rollback to previous working hotkeys so user isn't left without bindings.
                self.restore_previous_hotkeys();
            }
        }
    }

    fn effective_config_for_persist(&self) -> Config {
        let mut clone = self.cfg.clone();
        if self.ptt_owns_mute() || self.pre_ptt_mic_muted.is_some() {
            clone.audio.mic_muted = self
                .pre_ptt_mic_muted
                .unwrap_or(self.saved_cfg.audio.mic_muted);
        }
        clone
    }

    pub(crate) fn is_config_dirty(&self) -> bool {
        self.effective_config_for_persist() != self.saved_cfg
    }

    fn validate_for_save(&mut self) -> bool {
        let invalid_hotkey = [
            ("start_stop", &self.cfg.hotkeys.start_stop),
            ("save_clip", &self.cfg.hotkeys.save_clip),
            ("screenshot", &self.cfg.hotkeys.screenshot),
            ("bookmark", &self.cfg.hotkeys.bookmark),
            ("mute_mic", &self.cfg.hotkeys.mute_mic),
            ("toggle_replay", &self.cfg.hotkeys.toggle_replay),
        ]
        .into_iter()
        .find_map(|(label, spec)| {
            if spec.trim().is_empty() {
                None
            } else {
                crate::hotkeys::parse_hotkey(spec)
                    .err()
                    .map(|e| format!("Invalid {label} hotkey '{spec}': {e}"))
            }
        });
        let invalid_ptt = if !self.cfg.hotkeys.ptt.trim().is_empty() {
            crate::hotkeys::parse_hold_key(&self.cfg.hotkeys.ptt)
                .err()
                .map(|e| format!("Invalid PTT hold key '{}': {e}", self.cfg.hotkeys.ptt))
        } else {
            None
        };
        if let Some(msg) = invalid_hotkey.or(invalid_ptt) {
            self.log(msg.clone());
            self.status_banner = msg.clone();
            self.push_toast(msg, ToastKind::Error);
            return false;
        }
        let blank_dir = [
            ("record_dir", &self.cfg.output.record_dir),
            ("replay_dir", &self.cfg.output.replay_dir),
            ("clip_dir", &self.cfg.output.clip_dir),
            ("screenshot_dir", &self.cfg.output.screenshot_dir),
        ]
        .into_iter()
        .find(|(_, v)| v.trim().is_empty())
        .map(|(label, _)| format!("Output directory '{label}' cannot be blank"));
        if let Some(msg) = blank_dir {
            self.log(msg.clone());
            self.status_banner = msg.clone();
            self.push_toast(msg, ToastKind::Error);
            return false;
        }
        if !self.cfg.stream.output_resolution.trim().is_empty()
            && crate::config::parse_resolution(&self.cfg.stream.output_resolution).is_none()
        {
            let msg = format!(
                "Stream resolution '{}' is invalid (expected WxH with even dimensions)",
                self.cfg.stream.output_resolution
            );
            self.log(msg.clone());
            self.status_banner = msg.clone();
            self.push_toast(msg, ToastKind::Error);
            return false;
        }
        if self.cfg.stream.output_fps != 0 && !(15..=120).contains(&self.cfg.stream.output_fps) {
            let msg = format!(
                "Stream FPS {} is invalid (expected 0 or 15..=120)",
                self.cfg.stream.output_fps
            );
            self.log(msg.clone());
            self.status_banner = msg.clone();
            self.push_toast(msg, ToastKind::Error);
            return false;
        }
        true
    }

    pub(crate) fn save_config(&mut self) {
        if !self.validate_for_save() {
            return;
        }
        let persist_cfg = self.effective_config_for_persist();
        let dirs_changed = persist_cfg.output.record_dir != self.saved_cfg.output.record_dir
            || persist_cfg.output.clip_dir != self.saved_cfg.output.clip_dir
            || persist_cfg.output.screenshot_dir != self.saved_cfg.output.screenshot_dir
            || persist_cfg.output.replay_dir != self.saved_cfg.output.replay_dir;
        match persist_cfg.save(&self.config_path) {
            Ok(()) => {
                self.saved_cfg = persist_cfg;
                self.broken_auto_profiles.clear();
                self.status_banner = format!("Saved {}", self.config_path.display());
                self.log(self.status_banner.clone());
                self.push_toast(self.status_banner.clone(), ToastKind::Success);
                self.reload_hotkeys_if_changed();
                if dirs_changed {
                    self.refresh_library();
                }
            }
            Err(e) => {
                self.status_banner = format!("Error: {e}");
                self.push_toast(self.status_banner.clone(), ToastKind::Error);
            }
        }
    }

    pub(crate) fn reload_config(&mut self) {
        if self.kind != ActiveKind::Idle || self.stopping {
            return;
        }
        match Config::load(&self.config_path) {
            Ok(c) => {
                self.cancel_mic_check();
                let prev_root = normalize_media_key(&self.app_root());
                let watch_changed = c.capture.watch_exes != self.cfg.capture.watch_exes
                    || c.capture.profile_rules != self.cfg.capture.profile_rules;
                self.watch_exes_text = c.capture.watch_exes.join(", ");
                self.cfg = c;
                self.saved_cfg = self.cfg.clone();
                let next_root = self.app_root();
                if normalize_media_key(&next_root) != prev_root {
                    self.pinned_media = crate::replay::load_pinned_keys(&next_root);
                    self.library_cache = super::library_scan::LibraryCache::load(&next_root);
                    self.meta_attempted.clear();
                }
                self.hotkeys_suspended = false;
                self.pre_ptt_mic_muted = None;
                self.ptt_tracker.reset();
                self.poll_ptt_step();
                self.sync_ui_prefs = true;
                self.auto_profile_dirty_warned = false;
                self.broken_auto_profiles.clear();
                self.unsupported_loopback_warned = false;
                if watch_changed {
                    self.auto_arm_suppressed = false;
                    self.auto_arm_fast_failures = 0;
                }
                if self.cfg.capture.watch_exes.is_empty()
                    && self.cfg.capture.profile_rules.is_empty()
                {
                    self.auto_armed = false;
                    self.auto_arm_suppressed = false;
                    self.auto_arm_fast_failures = 0;
                }
                self.status_banner = format!("Loaded {}", self.config_path.display());
                self.push_toast(self.status_banner.clone(), ToastKind::Info);
                self.apply_live_audio_settings();
                self.reload_hotkeys_if_changed();
                self.refresh_library();
                self.refresh_profiles();
            }
            Err(e) => {
                self.status_banner = format!("Error: {e}");
                self.push_toast(self.status_banner.clone(), ToastKind::Warning);
            }
        }
    }

    fn apply_live_audio_settings(&self) {
        if let Some(p) = &self.proc {
            p.set_mic_muted(self.cfg.audio.mic_muted);
            p.set_mic_gain_db(self.cfg.audio.mic_gain_db);
            p.set_mic_gate_db(self.cfg.audio.mic_gate_db);
            p.set_desktop_gain_db(self.cfg.audio.desktop_gain_db);
        } else {
            if let Some(m) = &self.idle_mic_mon {
                m.set_muted(self.cfg.audio.mic_muted);
                m.set_gain_db(self.cfg.audio.mic_gain_db);
                m.set_gate_db(self.cfg.audio.mic_gate_db);
            }
            if let Some(m) = &self.idle_desktop_mon {
                m.set_gain_db(self.cfg.audio.desktop_gain_db);
            }
        }
    }

    pub(crate) fn app_root(&self) -> PathBuf {
        self.cfg
            .base_dir
            .clone()
            .or_else(|| crate::config::resolve_base_dir(&self.config_path))
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub(crate) fn profiles_dir(&self) -> PathBuf {
        self.app_root().join("profiles")
    }

    pub(crate) fn default_config_path(&self) -> PathBuf {
        self.root_config_path.clone()
    }

    pub(crate) fn is_custom_profile(&self, path: &Path) -> bool {
        let norm = normalize_config_path(path);
        let is_rec_toml = norm
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("rec.toml"));
        let in_profiles_dir = norm
            .parent()
            .is_some_and(|p| normalize_media_key(p) == normalize_media_key(&self.profiles_dir()));
        in_profiles_dir
            && normalize_media_key(&norm) != normalize_media_key(&self.default_config_path())
            && !is_rec_toml
    }

    pub(crate) fn refresh_profiles(&mut self) {
        self.broken_auto_profiles.clear();
        self.profiles = self.list_profiles();
    }

    pub(crate) fn list_profiles(&self) -> Vec<(String, PathBuf)> {
        let mut out = Vec::new();
        let def = self.default_config_path();
        let def_name = def
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("rec.toml");
        out.push((format!("Default ({def_name})"), def));

        let pdir = self.profiles_dir();
        if let Ok(entries) = fs::read_dir(&pdir) {
            let mut custom: Vec<(String, PathBuf)> = entries
                .flatten()
                .map(|e| normalize_config_path(&e.path()))
                .filter(|p| p.is_file())
                .filter(|p| {
                    p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
                })
                .filter(|p| self.is_custom_profile(p))
                .filter_map(|p| {
                    let stem = p.file_stem()?.to_str()?.to_string();
                    Some((stem, p))
                })
                .collect();
            custom.sort_by_key(|(name, _)| name.to_ascii_lowercase());
            out.extend(custom);
        }
        out
    }

    pub(crate) fn resolve_profile_rule_path(&self, profile: &str) -> Option<PathBuf> {
        let trimmed = profile.trim();
        if trimmed.is_empty() || trimmed.contains(['/', '\\', ':']) || trimmed.contains("..") {
            return None;
        }
        let stem = strip_toml_suffix_ci(trimmed);
        if stem.is_empty() || stem.contains(['/', '\\', ':']) || stem.contains("..") {
            return None;
        }
        let is_default = stem.eq_ignore_ascii_case("default") || stem.eq_ignore_ascii_case("rec");
        let candidate = if is_default {
            self.default_config_path()
        } else {
            self.profiles_dir().join(format!("{stem}.toml"))
        };
        let norm = normalize_config_path(&candidate);
        if !norm.is_file() {
            return None;
        }
        if !is_default && !self.is_custom_profile(&norm) {
            return None;
        }
        Some(norm)
    }

    pub(crate) fn reset_auto_arm_state(&mut self) {
        self.auto_arm_suppressed = false;
        self.auto_arm_fast_failures = 0;
        self.auto_switched_from = None;
        self.active_rule_exe = None;
        self.auto_profile_dirty_warned = false;
        self.broken_auto_profiles.clear();
    }

    fn collect_profile_rule_candidates(&self) -> Vec<(usize, String, PathBuf)> {
        self.cfg
            .capture
            .profile_rules
            .iter()
            .enumerate()
            .filter_map(|(idx, r)| {
                if r.exe.trim().is_empty() {
                    return None;
                }
                let path = self.resolve_profile_rule_path(&r.profile)?;
                Some((idx, r.exe.clone(), path))
            })
            .collect()
    }

    fn accept_or_skip_rule(&mut self, candidate: &(usize, String, PathBuf)) -> Option<usize> {
        let (idx, _, path) = candidate;
        match Config::load(path) {
            Ok(_) => Some(*idx),
            Err(e) => {
                if self.broken_auto_profiles.insert(path.clone()) {
                    let msg = format!("Skipped invalid auto-profile '{}': {e}", path.display());
                    self.log(msg.clone());
                    self.push_toast(msg, ToastKind::Warning);
                }
                None
            }
        }
    }

    pub(crate) fn select_matching_profile_rule(&mut self) -> Option<usize> {
        let valid_rules = self.collect_profile_rule_candidates();
        let mut start = 0;
        while start < valid_rules.len() {
            let rule_exes: Vec<String> = valid_rules[start..]
                .iter()
                .map(|(_, e, _)| e.clone())
                .collect();
            let matched_exe = self.telemetry.first_matching_exe(&rule_exes)?;
            let pos = start
                + valid_rules[start..]
                    .iter()
                    .position(|(_, e, _)| e.trim().eq_ignore_ascii_case(matched_exe.trim()))?;
            if let Some(idx) = self.accept_or_skip_rule(&valid_rules[pos]) {
                return Some(idx);
            }
            start = pos + 1;
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn select_matching_profile_rule_with<F>(
        &mut self,
        mut first_match: F,
    ) -> Option<usize>
    where
        F: FnMut(&[String]) -> Option<String>,
    {
        let valid_rules = self.collect_profile_rule_candidates();
        let mut start = 0;
        while start < valid_rules.len() {
            let rule_exes: Vec<String> = valid_rules[start..]
                .iter()
                .map(|(_, e, _)| e.clone())
                .collect();
            let matched_exe = first_match(&rule_exes)?;
            let pos = start
                + valid_rules[start..]
                    .iter()
                    .position(|(_, e, _)| e.trim().eq_ignore_ascii_case(matched_exe.trim()))?;
            if let Some(idx) = self.accept_or_skip_rule(&valid_rules[pos]) {
                return Some(idx);
            }
            start = pos + 1;
        }
        None
    }

    pub(super) fn try_auto_arm_replay(&mut self, log_msg: &str) {
        self.log(log_msg);
        self.start_replay();
        if self.kind == ActiveKind::Replay {
            self.auto_armed = true;
        } else {
            self.auto_arm_fast_failures = self.auto_arm_fast_failures.saturating_add(1);
            if self.auto_arm_fast_failures >= 3 {
                self.auto_arm_suppressed = true;
                let msg = "Auto-arm paused after 3 failed FFmpeg starts";
                self.log(msg);
                self.push_toast(msg, ToastKind::Warning);
            }
        }
    }

    pub(crate) fn restore_auto_switched_profile_if_idle(&mut self) -> bool {
        if self.kind == ActiveKind::Idle
            && !self.stopping
            && self.active_rule_exe.is_none()
            && let Some(orig) = self.auto_switched_from.take()
        {
            let target = if orig.exists() {
                orig.clone()
            } else {
                self.default_config_path()
            };
            if super::normalize_media_key(&target) == super::normalize_media_key(&self.config_path)
            {
                if !orig.exists() {
                    self.log("Matched game exited — previous profile was deleted");
                }
                return false;
            }
            if self.is_config_dirty() {
                if !self.auto_profile_dirty_warned {
                    let msg = "Skipped auto-profile restore: unsaved settings";
                    self.log(msg);
                    self.push_toast(msg, ToastKind::Warning);
                    self.auto_profile_dirty_warned = true;
                }
                self.auto_switched_from = Some(target);
                return false;
            }
            let ok = self.switch_profile_inner(target);
            if ok {
                if orig.exists() {
                    self.log("Matched game exited — restored previous profile");
                } else {
                    self.log(
                        "Matched game exited — previous profile was deleted, restored default profile",
                    );
                }
            }
            return ok;
        }
        false
    }

    pub(crate) fn evaluate_auto_watch_step(
        &mut self,
        matched_rule_idx: Option<usize>,
        rule_still_running: bool,
        watch_running: bool,
    ) -> bool {
        if self.active_rule_exe.is_some() || self.auto_switched_from.is_some() {
            if !rule_still_running {
                self.active_rule_exe = None;
                self.auto_arm_suppressed = false;
                self.auto_arm_fast_failures = 0;
                if self.auto_armed && self.kind == ActiveKind::Replay {
                    self.log("Matched game exited — stopping auto-armed replay buffer");
                    self.stop_active();
                    self.auto_armed = false;
                    self.auto_arm_suppressed = false;
                    return true;
                }
                return self.restore_auto_switched_profile_if_idle();
            }
            return false;
        }

        if let Some(idx) = matched_rule_idx
            && let Some(rule) = self.cfg.capture.profile_rules.get(idx).cloned()
            && !self.auto_arm_suppressed
            && self.kind == ActiveKind::Idle
            && !self.stopping
            && let Some(target) = self.resolve_profile_rule_path(&rule.profile)
        {
            if super::normalize_media_key(&target) != super::normalize_media_key(&self.config_path)
            {
                if self.is_config_dirty() {
                    if !self.auto_profile_dirty_warned {
                        let msg = "Skipped auto-profile switch: unsaved settings";
                        self.log(msg);
                        self.push_toast(msg, ToastKind::Warning);
                        self.auto_profile_dirty_warned = true;
                        return true;
                    }
                    return false;
                }
                let orig = self.config_path.clone();
                if self.switch_profile_inner(target) {
                    self.auto_switched_from = Some(orig);
                    self.active_rule_exe = Some(rule.exe.clone());
                    self.log(format!("Auto-switched to profile '{}'", rule.profile));
                    if rule.auto_replay {
                        self.try_auto_arm_replay(
                            "Matched game detected — auto-arming replay buffer",
                        );
                    }
                    return true;
                }
            } else {
                self.active_rule_exe = Some(rule.exe.clone());
                if rule.auto_replay {
                    self.try_auto_arm_replay("Matched game detected — auto-arming replay buffer");
                }
                return true;
            }
        } else if !self.is_config_dirty() {
            self.auto_profile_dirty_warned = false;
        }

        if matched_rule_idx.is_none() && !watch_running {
            self.auto_arm_suppressed = false;
            self.auto_arm_fast_failures = 0;
        }
        if self.cfg.capture.watch_exes.is_empty() {
            return false;
        }
        if watch_running
            && !self.auto_arm_suppressed
            && self.kind == ActiveKind::Idle
            && !self.stopping
        {
            self.try_auto_arm_replay("Watched game detected — auto-arming replay buffer");
            true
        } else if !watch_running {
            if matched_rule_idx.is_none() {
                self.auto_arm_suppressed = false;
                self.auto_arm_fast_failures = 0;
            }
            if self.auto_armed && self.kind == ActiveKind::Replay {
                self.log("Watched game exited — stopping auto-armed replay buffer");
                self.stop_active();
                self.auto_armed = false;
                self.auto_arm_suppressed = false;
                true
            } else {
                false
            }
        } else {
            false
        }
    }

    pub(crate) fn switch_profile(&mut self, path: PathBuf) {
        if self.switch_profile_inner(path) {
            self.auto_switched_from = None;
            self.active_rule_exe = None;
            self.auto_profile_dirty_warned = false;
        }
    }

    pub(super) fn switch_profile_inner(&mut self, path: PathBuf) -> bool {
        if self.kind != ActiveKind::Idle || self.stopping {
            return false;
        }
        let norm = normalize_config_path(&path);
        match Config::load(&norm) {
            Ok(c) => {
                self.cancel_mic_check();
                let prev_root = normalize_media_key(&self.app_root());
                let watch_changed = c.capture.watch_exes != self.cfg.capture.watch_exes
                    || c.capture.profile_rules != self.cfg.capture.profile_rules;
                self.config_path = norm;
                self.watch_exes_text = c.capture.watch_exes.join(", ");
                self.cfg = c;
                self.saved_cfg = self.cfg.clone();
                let next_root = self.app_root();
                if normalize_media_key(&next_root) != prev_root {
                    self.pinned_media = crate::replay::load_pinned_keys(&next_root);
                    self.library_cache = super::library_scan::LibraryCache::load(&next_root);
                    self.meta_attempted.clear();
                }
                self.hotkeys_suspended = false;
                self.pre_ptt_mic_muted = None;
                self.ptt_tracker.reset();
                self.poll_ptt_step();
                self.sync_ui_prefs = true;
                self.auto_profile_dirty_warned = false;
                self.broken_auto_profiles.clear();
                self.unsupported_loopback_warned = false;
                if watch_changed {
                    self.auto_arm_suppressed = false;
                    self.auto_arm_fast_failures = 0;
                }
                if self.cfg.capture.watch_exes.is_empty()
                    && self.cfg.capture.profile_rules.is_empty()
                {
                    self.auto_armed = false;
                    self.auto_arm_suppressed = false;
                    self.auto_arm_fast_failures = 0;
                }
                self.status_banner = format!("Loaded {}", self.config_path.display());
                self.push_toast(self.status_banner.clone(), ToastKind::Info);
                self.apply_live_audio_settings();
                self.reload_hotkeys_if_changed();
                self.refresh_library();
                self.refresh_profiles();
                true
            }
            Err(e) => {
                self.status_banner = format!("Error: {e}");
                self.push_toast(self.status_banner.clone(), ToastKind::Error);
                false
            }
        }
    }

    pub(crate) fn save_profile_as(&mut self, raw_name: &str) -> bool {
        if self.kind != ActiveKind::Idle || self.stopping {
            return false;
        }
        let trimmed = raw_name.trim();
        let stripped = strip_toml_suffix_ci(trimmed);
        let clean: String = stripped
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let clean = clean.trim_matches(['_', '-']);
        let reserved = matches!(
            clean.to_ascii_lowercase().as_str(),
            "con"
                | "prn"
                | "aux"
                | "nul"
                | "com1"
                | "com2"
                | "com3"
                | "com4"
                | "com5"
                | "com6"
                | "com7"
                | "com8"
                | "com9"
                | "lpt1"
                | "lpt2"
                | "lpt3"
                | "lpt4"
                | "lpt5"
                | "lpt6"
                | "lpt7"
                | "lpt8"
                | "lpt9"
        );
        if clean.is_empty()
            || !clean.chars().any(|c| c.is_ascii_alphanumeric())
            || clean.eq_ignore_ascii_case("rec")
            || clean.eq_ignore_ascii_case("default")
            || reserved
        {
            self.status_banner = "Enter a valid non-reserved profile name".into();
            self.push_toast(self.status_banner.clone(), ToastKind::Warning);
            return false;
        }
        self.update_watch_exes_from_text();
        if !self.validate_for_save() {
            return false;
        }
        let target = normalize_config_path(&self.profiles_dir().join(format!("{clean}.toml")));
        let mut candidate = self.effective_config_for_persist();
        if candidate.base_dir.is_none() {
            candidate.base_dir = Some(self.app_root());
        }
        match candidate.save(&target) {
            Ok(()) => {
                self.config_path = normalize_config_path(&target);
                self.cfg.base_dir = candidate.base_dir.clone();
                self.saved_cfg = candidate;
                self.auto_switched_from = None;
                self.active_rule_exe = None;
                self.auto_profile_dirty_warned = false;
                self.auto_arm_suppressed = false;
                self.auto_arm_fast_failures = 0;
                self.status_banner = format!("Saved {}", self.config_path.display());
                self.log(self.status_banner.clone());
                self.push_toast(self.status_banner.clone(), ToastKind::Success);
                self.apply_live_audio_settings();
                self.reload_hotkeys_if_changed();
                self.refresh_library();
                self.refresh_profiles();
                true
            }
            Err(e) => {
                self.status_banner = format!("Error: {e}");
                self.push_toast(self.status_banner.clone(), ToastKind::Error);
                false
            }
        }
    }

    pub(crate) fn save_window_preset_and_rule(&mut self, auto_replay: bool) -> bool {
        if self.kind != ActiveKind::Idle || self.stopping {
            return false;
        }
        let exe = clean_exe_from_window_config(&self.cfg.capture.window_exe);
        let fallback_title = self.cfg.capture.window_title.trim();
        let rule_exe = if !exe.is_empty() {
            exe.clone()
        } else if !fallback_title.is_empty() {
            fallback_title.to_string()
        } else {
            self.push_toast(
                "Pick an open window or enter an exe first",
                ToastKind::Warning,
            );
            return false;
        };
        let stem_base = rule_exe
            .strip_suffix(".exe")
            .or_else(|| rule_exe.strip_suffix(".EXE"))
            .unwrap_or(&rule_exe);
        let stem: String = stem_base
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stem = stem.trim_matches(['_', '-']).to_string();
        let profile_name = if stem.is_empty()
            || stem.eq_ignore_ascii_case("rec")
            || stem.eq_ignore_ascii_case("default")
        {
            format!("win_{}", stem.trim_matches(['_', '-']))
                .trim_end_matches('_')
                .to_string()
        } else {
            stem
        };
        if !self.save_profile_as(&profile_name) {
            return false;
        }
        if let Some(existing) = self
            .cfg
            .capture
            .profile_rules
            .iter_mut()
            .find(|r| r.exe.trim().eq_ignore_ascii_case(&rule_exe))
        {
            existing.profile = profile_name.clone();
            existing.auto_replay = auto_replay;
        } else {
            self.cfg
                .capture
                .profile_rules
                .push(crate::config::AutoProfileRule {
                    exe: rule_exe.clone(),
                    profile: profile_name.clone(),
                    auto_replay,
                });
        }
        self.reset_auto_arm_state();
        self.save_config();
        self.status_banner = format!("Saved preset '{profile_name}' and rule for {rule_exe}");
        self.push_toast(self.status_banner.clone(), ToastKind::Success);
        true
    }

    pub(crate) fn open_profiles_folder(&mut self) {
        let dir = self.profiles_dir();
        if let Err(e) = fs::create_dir_all(&dir) {
            let msg = format!("Failed to create profiles folder: {e}");
            self.log(msg.clone());
            self.push_toast(msg, ToastKind::Error);
            return;
        }
        #[cfg(windows)]
        {
            let clean = crate::config::clean_windows_path_string(&dir);
            if let Err(e) = std::process::Command::new("explorer.exe").arg(clean).spawn() {
                let msg = format!("Failed to open profiles folder: {e}");
                self.log(msg.clone());
                self.push_toast(msg, ToastKind::Error);
            }
        }
    }

    pub(crate) fn apply_toml_draft(&mut self, raw: &str) -> Result<(), String> {
        if self.kind != ActiveKind::Idle || self.stopping {
            return Err("Stop recording before loading a TOML preset".into());
        }
        let mut parsed = Config::parse_preset_toml(raw)?;
        let pasted_key = parsed.stream.key.trim();
        if (pasted_key.is_empty() || pasted_key == "***") && !self.cfg.stream.key.trim().is_empty()
        {
            parsed.stream.key = self.cfg.stream.key.clone();
        }
        let watch_changed = parsed.capture.watch_exes != self.cfg.capture.watch_exes
            || parsed.capture.profile_rules != self.cfg.capture.profile_rules;
        parsed.base_dir = self.cfg.base_dir.clone();
        self.cfg = parsed;
        self.watch_exes_text = self.cfg.capture.watch_exes.join(", ");
        self.hotkeys_suspended = false;
        self.pre_ptt_mic_muted = None;
        self.ptt_tracker.reset();
        self.poll_ptt_step();
        self.sync_ui_prefs = true;
        self.auto_profile_dirty_warned = false;
        if watch_changed {
            self.reset_auto_arm_state();
        }
        let msg = "Loaded TOML preset into editor — tweak as needed, then Save or Save As .toml";
        self.log(msg);
        self.status_banner = msg.into();
        self.push_toast(msg, ToastKind::Success);
        Ok(())
    }

    pub(crate) fn delete_profile(&mut self, path: &Path) {
        if self.kind != ActiveKind::Idle || self.stopping || !self.is_custom_profile(path) {
            return;
        }
        let norm = normalize_config_path(path);
        if normalize_media_key(&self.config_path) == normalize_media_key(&norm)
            && self.is_config_dirty()
        {
            let msg = "Save or discard unsaved settings before deleting the active profile";
            self.log(msg);
            self.status_banner = msg.into();
            self.push_toast(msg, ToastKind::Warning);
            return;
        }
        match fs::remove_file(&norm) {
            Ok(()) => {
                let deleted_key = normalize_media_key(&norm);
                if self
                    .auto_switched_from
                    .as_deref()
                    .map(normalize_media_key)
                    .as_ref()
                    == Some(&deleted_key)
                {
                    let def_path = self.default_config_path();
                    if normalize_media_key(&self.config_path) == normalize_media_key(&def_path) {
                        self.auto_switched_from = None;
                    } else {
                        self.auto_switched_from = Some(def_path);
                    }
                }
                let msg = format!(
                    "Deleted profile {}",
                    norm.file_name().and_then(|n| n.to_str()).unwrap_or("")
                );
                self.log(msg.clone());
                self.status_banner = msg.clone();
                self.push_toast(msg, ToastKind::Info);
                if normalize_media_key(&self.config_path) == normalize_media_key(&norm) {
                    self.switch_profile(self.default_config_path());
                }
                self.refresh_profiles();
            }
            Err(e) => {
                self.status_banner = format!("Delete profile failed: {e}");
                self.push_toast(self.status_banner.clone(), ToastKind::Error);
            }
        }
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;
    use crate::ui::state::ProfileTargetScope;

    #[test]
    fn clean_exe_from_window_config_strips_regex_wrappers() {
        assert_eq!(clean_exe_from_window_config(r"(?i)^cs2\.exe$"), "cs2.exe");
        assert_eq!(clean_exe_from_window_config("notepad.exe"), "notepad.exe");
        assert_eq!(clean_exe_from_window_config("  "), "");
    }

    #[test]
    fn read_profile_target_scope_and_badge_classify_desktop_and_window() {
        let dir = std::env::temp_dir().join(format!("rec_scope_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let desk_path = dir.join("desk.toml");
        let mut desk = Config::default();
        desk.capture.mode = "desktop".into();
        desk.capture.monitor_index = 1;
        desk.capture.hdr_passthrough = true;
        desk.save(&desk_path).unwrap();

        let scope = read_profile_target_scope(&desk_path);
        assert_eq!(
            scope,
            ProfileTargetScope::Desktop {
                monitor_index: 1,
                hdr_enabled: true,
            }
        );
        let monitors = vec![
            crate::windows_enum::MonitorEntry {
                index: 0,
                left: 0,
                top: 0,
                width: 2560,
                height: 1440,
                is_primary: true,
                is_hdr_active: true,
                name: "Mon0".into(),
            },
            crate::windows_enum::MonitorEntry {
                index: 1,
                left: 0,
                top: -2160,
                width: 3840,
                height: 2160,
                is_primary: false,
                is_hdr_active: false,
                name: "Mon1".into(),
            },
        ];
        assert_eq!(profile_scope_badge(&scope, &monitors), "Mon 1 · HDR→SDR");

        let win_path = dir.join("win.toml");
        let mut win = Config::default();
        win.capture.mode = "window".into();
        win.capture.window_exe = r"(?i)^game\.exe$".into();
        win.save(&win_path).unwrap();

        let win_scope = read_profile_target_scope(&win_path);
        assert_eq!(
            win_scope,
            ProfileTargetScope::Window {
                label: "game.exe".into()
            }
        );
        assert_eq!(profile_scope_badge(&win_scope, &monitors), "Win · game.exe");

        let _ = fs::remove_dir_all(&dir);
    }
}
