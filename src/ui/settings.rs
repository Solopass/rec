use crate::config::{
    AudioConfig, CaptureConfig, Config, HotkeysConfig, MicKeyMode, StreamConfig, UiAccent,
    VideoConfig, parse_bitrate_mbps,
};
use crate::gui::{ActiveKind, RecState};
use crate::ui::state::{
    ProfileScopeFilter, ProfileTargetScope, SettingsSection, ToastKind, UiState,
};
use crate::ui::theme::Tokens;
use crate::ui::widgets::{self, truncate};
use crate::windows_enum;
use eframe::egui;
use std::collections::HashSet;

pub fn detect_vlc_path() -> &'static str {
    for candidate in [
        r"C:\Program Files\VideoLAN\VLC\vlc.exe",
        r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe",
    ] {
        if std::path::Path::new(candidate).exists() {
            return candidate;
        }
    }
    "vlc"
}

pub(crate) fn egui_key_to_hotkey_name(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    match key {
        Key::A => Some("A"),
        Key::B => Some("B"),
        Key::C => Some("C"),
        Key::D => Some("D"),
        Key::E => Some("E"),
        Key::F => Some("F"),
        Key::G => Some("G"),
        Key::H => Some("H"),
        Key::I => Some("I"),
        Key::J => Some("J"),
        Key::K => Some("K"),
        Key::L => Some("L"),
        Key::M => Some("M"),
        Key::N => Some("N"),
        Key::O => Some("O"),
        Key::P => Some("P"),
        Key::Q => Some("Q"),
        Key::R => Some("R"),
        Key::S => Some("S"),
        Key::T => Some("T"),
        Key::U => Some("U"),
        Key::V => Some("V"),
        Key::W => Some("W"),
        Key::X => Some("X"),
        Key::Y => Some("Y"),
        Key::Z => Some("Z"),
        Key::Num0 => Some("0"),
        Key::Num1 => Some("1"),
        Key::Num2 => Some("2"),
        Key::Num3 => Some("3"),
        Key::Num4 => Some("4"),
        Key::Num5 => Some("5"),
        Key::Num6 => Some("6"),
        Key::Num7 => Some("7"),
        Key::Num8 => Some("8"),
        Key::Num9 => Some("9"),
        Key::F1 => Some("F1"),
        Key::F2 => Some("F2"),
        Key::F3 => Some("F3"),
        Key::F4 => Some("F4"),
        Key::F5 => Some("F5"),
        Key::F6 => Some("F6"),
        Key::F7 => Some("F7"),
        Key::F8 => Some("F8"),
        Key::F9 => Some("F9"),
        Key::F10 => Some("F10"),
        Key::F11 => Some("F11"),
        Key::F12 => Some("F12"),
        Key::F13 => Some("F13"),
        Key::F14 => Some("F14"),
        Key::F15 => Some("F15"),
        Key::F16 => Some("F16"),
        Key::F17 => Some("F17"),
        Key::F18 => Some("F18"),
        Key::F19 => Some("F19"),
        Key::F20 => Some("F20"),
        Key::Space => Some("Space"),
        Key::Enter => Some("Enter"),
        Key::Escape => Some("Esc"),
        Key::Tab => Some("Tab"),
        Key::Insert => Some("Insert"),
        Key::Delete => Some("Delete"),
        Key::Home => Some("Home"),
        Key::End => Some("End"),
        Key::PageUp => Some("PageUp"),
        Key::PageDown => Some("PageDown"),
        Key::ArrowUp => Some("Up"),
        Key::ArrowDown => Some("Down"),
        Key::ArrowLeft => Some("Left"),
        Key::ArrowRight => Some("Right"),
        Key::Backtick => Some("Backtick"),
        Key::Minus => Some("-"),
        Key::Equals => Some("="),
        Key::OpenBracket => Some("["),
        Key::CloseBracket => Some("]"),
        Key::Semicolon => Some(";"),
        Key::Quote => Some("'"),
        Key::Comma => Some(","),
        Key::Period => Some("."),
        Key::Slash => Some("/"),
        _ => None,
    }
}

/// Whether an unmodified key is safe to bind globally without a modifier
/// (avoids hijacking ordinary typing/navigation while keeping F-keys and Nav keys handy).
pub(crate) fn is_safe_unmodified_hotkey_key(key: egui::Key) -> bool {
    matches!(
        key,
        egui::Key::F1
            | egui::Key::F2
            | egui::Key::F3
            | egui::Key::F4
            | egui::Key::F5
            | egui::Key::F6
            | egui::Key::F7
            | egui::Key::F8
            | egui::Key::F9
            | egui::Key::F10
            | egui::Key::F11
            | egui::Key::F12
            | egui::Key::F13
            | egui::Key::F14
            | egui::Key::F15
            | egui::Key::F16
            | egui::Key::F17
            | egui::Key::F18
            | egui::Key::F19
            | egui::Key::F20
            | egui::Key::Insert
            | egui::Key::Delete
            | egui::Key::Home
            | egui::Key::End
            | egui::Key::PageUp
            | egui::Key::PageDown
    )
}

pub(crate) fn can_capture_hotkey_combo(
    key: egui::Key,
    ctrl: bool,
    shift: bool,
    alt: bool,
    win: bool,
) -> bool {
    ctrl || shift || alt || win || is_safe_unmodified_hotkey_key(key)
}

/// Interactive press-to-bind hotkey recorder button with clear and manual-edit fallback.
pub(crate) fn hotkey_capture_widget(
    ui: &mut egui::Ui,
    slot: usize,
    capturing_slot: &mut Option<usize>,
    value: &mut String,
    active_accent: egui::Color32,
) {
    let edit_id = ui.make_persistent_id(("hk_manual_edit", slot));
    let mut manual_edit = ui.data_mut(|d| d.get_temp::<bool>(edit_id).unwrap_or(false));
    let mut just_finished = false;
    let is_recording = *capturing_slot == Some(slot);
    let mut suppress_btn_click = false;
    if is_recording {
        manual_edit = false;
        ui.input_mut(|i| {
            i.events.retain(|ev| {
                let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } = ev
                else {
                    return true;
                };
                if just_finished {
                    return false;
                }
                let win = if cfg!(target_os = "macos") {
                    modifiers.mac_cmd
                } else {
                    crate::hotkeys::is_vk_pressed(0x5B) || crate::hotkeys::is_vk_pressed(0x5C)
                };
                if *key == egui::Key::Escape
                    && !modifiers.ctrl
                    && !modifiers.shift
                    && !modifiers.alt
                    && !win
                {
                    *capturing_slot = None;
                    just_finished = true;
                    return false;
                }
                if matches!(*key, egui::Key::Space | egui::Key::Enter) {
                    suppress_btn_click = true;
                }
                if *repeat {
                    return false;
                }
                if !can_capture_hotkey_combo(
                    *key,
                    modifiers.ctrl,
                    modifiers.shift,
                    modifiers.alt,
                    win,
                ) {
                    return false;
                }
                if let Some(key_name) = egui_key_to_hotkey_name(*key) {
                    let candidate = crate::hotkeys::format_hotkey(
                        modifiers.ctrl,
                        modifiers.shift,
                        modifiers.alt,
                        win,
                        key_name,
                    );
                    if crate::hotkeys::parse_hotkey(&candidate).is_ok() {
                        *value = candidate;
                        *capturing_slot = None;
                        just_finished = true;
                    }
                }
                false
            });
        });
    }

    let is_recording = *capturing_slot == Some(slot);
    let btn_label = if is_recording {
        "Press keys... (Esc cancels)".to_string()
    } else if value.trim().is_empty() {
        "(Unbound — click to set)".to_string()
    } else {
        value.clone()
    };

    ui.horizontal(|ui| {
        if manual_edit {
            let resp = ui.add(
                egui::TextEdit::singleline(value)
                    .desired_width(150.0)
                    .hint_text("e.g. Win+PrintScreen"),
            );
            let confirm_enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Done").clicked() || confirm_enter {
                manual_edit = false;
                if *capturing_slot == Some(slot) {
                    *capturing_slot = None;
                }
                resp.surrender_focus();
            }
            if ui.button("Bind").clicked() {
                manual_edit = false;
                *capturing_slot = Some(slot);
                resp.surrender_focus();
            }
        } else {
            let mut btn = egui::Button::new(btn_label).min_size(egui::vec2(190.0, 24.0));
            if is_recording {
                btn = btn.stroke(egui::Stroke::new(1.5, active_accent));
            }
            let btn_resp = ui.add(btn);
            if just_finished {
                btn_resp.surrender_focus();
            } else if !suppress_btn_click && btn_resp.clicked() {
                *capturing_slot = if is_recording { None } else { Some(slot) };
                if *capturing_slot == Some(slot) {
                    btn_resp.surrender_focus();
                }
            } else if suppress_btn_click {
                btn_resp.surrender_focus();
            }
            if ui.button("Edit").clicked() {
                manual_edit = true;
                *capturing_slot = None;
            }
        }
        if ui
            .add_enabled(!value.trim().is_empty(), egui::Button::new("Clear"))
            .clicked()
        {
            value.clear();
            if *capturing_slot == Some(slot) {
                *capturing_slot = None;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(edit_id, manual_edit));
}

/// Interactive press-to-bind hold-key recorder for Push-to-Talk / Push-to-Mute.
/// Accepts single keyboard keys, left/right modifiers, CapsLock, and Mouse4/Mouse5/MiddleMouse.
pub(crate) const HOLD_CAPTURE_VKS: [(&str, u32); 10] = [
    ("CapsLock", 0x14),
    ("LeftShift", 0xA0),
    ("RightShift", 0xA1),
    ("LeftCtrl", 0xA2),
    ("RightCtrl", 0xA3),
    ("LeftAlt", 0xA4),
    ("RightAlt", 0xA5),
    ("Mouse4", 0x05),
    ("Mouse5", 0x06),
    ("MiddleMouse", 0x04),
];

fn current_hold_vk_mask() -> u16 {
    let mut mask = 0u16;
    for (idx, (_, vk)) in HOLD_CAPTURE_VKS.iter().enumerate() {
        if crate::hotkeys::is_vk_pressed(*vk) {
            mask |= 1u16 << idx;
        }
    }
    mask
}

fn hold_key_capture_widget(
    ui: &mut egui::Ui,
    t: &Tokens,
    slot: usize,
    capturing_slot: &mut Option<usize>,
    value: &mut String,
) -> bool {
    let prev_value = value.clone();
    let edit_id = ui.make_persistent_id(("hold_manual_edit", slot));
    let prev_vk_mask_id = ui.make_persistent_id(("hold_vk_mask", slot));
    let mut manual_edit = ui.data_mut(|d| d.get_temp::<bool>(edit_id).unwrap_or(false));
    let mut just_finished = false;
    let is_recording = *capturing_slot == Some(slot);
    if is_recording {
        manual_edit = false;
        let mut captured: Option<String> = None;
        let mut cancelled = false;
        ui.input_mut(|i| {
            i.events.retain(|ev| match ev {
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    ..
                } => {
                    if !cancelled && captured.is_none() && !*repeat {
                        if *key == egui::Key::Escape {
                            *capturing_slot = None;
                            cancelled = true;
                            just_finished = true;
                        } else if let Some(name) = egui_key_to_hotkey_name(*key) {
                            captured = Some(name.to_string());
                        }
                    }
                    false
                }
                egui::Event::PointerButton {
                    button,
                    pressed: true,
                    ..
                } => {
                    let name = match button {
                        egui::PointerButton::Extra1 => Some("Mouse4"),
                        egui::PointerButton::Extra2 => Some("Mouse5"),
                        egui::PointerButton::Middle => Some("MiddleMouse"),
                        _ => None,
                    };
                    if let Some(n) = name {
                        if !cancelled && captured.is_none() {
                            captured = Some(n.to_string());
                        }
                        false
                    } else {
                        true
                    }
                }
                _ => true,
            });
        });
        if !cancelled && captured.is_none() {
            let prev_mask = ui.data_mut(|d| d.get_temp::<u16>(prev_vk_mask_id).unwrap_or(0));
            let cur_mask = current_hold_vk_mask();
            for (idx, (name, _)) in HOLD_CAPTURE_VKS.iter().enumerate() {
                let bit = 1u16 << idx;
                if (cur_mask & bit) != 0 && (prev_mask & bit) == 0 {
                    captured = Some((*name).to_string());
                    break;
                }
            }
            ui.data_mut(|d| d.insert_temp(prev_vk_mask_id, cur_mask));
        }
        if !cancelled
            && let Some(cand) = captured
            && crate::hotkeys::parse_hold_key(&cand).is_ok()
        {
            *value = cand;
            *capturing_slot = None;
            just_finished = true;
        }
        if *capturing_slot == Some(slot) {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
        } else {
            ui.data_mut(|d| d.remove::<u16>(prev_vk_mask_id));
        }
    } else {
        ui.data_mut(|d| d.remove::<u16>(prev_vk_mask_id));
    }

    let is_recording = *capturing_slot == Some(slot);
    let btn_label = if is_recording {
        "Press key or Mouse4/5... (Esc cancels)".to_string()
    } else if value.trim().is_empty() {
        "(Unbound — click to set)".to_string()
    } else {
        value.clone()
    };

    ui.horizontal_wrapped(|ui| {
        if manual_edit {
            let resp = ui.add(
                egui::TextEdit::singleline(value)
                    .desired_width(140.0)
                    .hint_text("e.g. V, Mouse4, LeftAlt"),
            );
            let confirm_enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Done").clicked() || confirm_enter {
                manual_edit = false;
                if *capturing_slot == Some(slot) {
                    *capturing_slot = None;
                }
                resp.surrender_focus();
            }
            if ui.button("Bind").clicked() {
                manual_edit = false;
                *capturing_slot = Some(slot);
                ui.data_mut(|d| d.insert_temp(prev_vk_mask_id, current_hold_vk_mask()));
                resp.surrender_focus();
            }
        } else {
            let mut btn = egui::Button::new(btn_label).min_size(egui::vec2(190.0, 24.0));
            if is_recording {
                btn = btn.stroke(egui::Stroke::new(1.5, t.primary));
            }
            let btn_resp = ui.add(btn);
            if just_finished {
                btn_resp.surrender_focus();
            } else if btn_resp.clicked() {
                *capturing_slot = if is_recording { None } else { Some(slot) };
                if *capturing_slot == Some(slot) {
                    ui.data_mut(|d| d.insert_temp(prev_vk_mask_id, current_hold_vk_mask()));
                    btn_resp.surrender_focus();
                } else {
                    ui.data_mut(|d| d.remove::<u16>(prev_vk_mask_id));
                }
            }
            if ui.button("Edit").clicked() {
                manual_edit = true;
                *capturing_slot = None;
            }
        }
        for preset in ["Mouse4", "Mouse5"] {
            if widgets::filter_chip(ui, t, preset, value.eq_ignore_ascii_case(preset)).clicked() {
                *value = preset.to_string();
                manual_edit = false;
                *capturing_slot = None;
            }
        }
        if ui
            .add_enabled(!value.trim().is_empty(), egui::Button::new("Clear"))
            .clicked()
        {
            value.clear();
            if *capturing_slot == Some(slot) {
                *capturing_slot = None;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(edit_id, manual_edit));
    *value != prev_value
}

fn normalize_hotkey_for_dup(spec: &str) -> String {
    let mut parts: Vec<String> = spec
        .split('+')
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() > 1 {
        let last = parts.len() - 1;
        parts[..last].sort();
    }
    parts.join("+")
}

pub fn find_duplicate_hotkeys(h: &HotkeysConfig) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut reported = HashSet::new();
    let mut dups = Vec::new();
    for key in [
        &h.start_stop,
        &h.save_clip,
        &h.screenshot,
        &h.bookmark,
        &h.mute_mic,
        &h.toggle_replay,
    ] {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = match crate::hotkeys::parse_hotkey(trimmed) {
            Ok((mods, vk)) => format!("{mods:#x}:{vk:#x}"),
            Err(_) => normalize_hotkey_for_dup(trimmed),
        };
        if norm.is_empty() {
            continue;
        }
        if !seen.insert(norm.clone()) && reported.insert(norm) {
            dups.push(trimmed.to_string());
        }
    }
    dups
}

pub fn validate_settings(cfg: &Config) -> Vec<String> {
    let mut issues = Vec::new();
    if !cfg.video.rate_control.eq_ignore_ascii_case("cqp") {
        for (label, val) in [
            ("Video bitrate", &cfg.video.bitrate),
            ("Video max bitrate", &cfg.video.max_bitrate),
            ("Video bufsize", &cfg.video.bufsize),
        ] {
            if parse_bitrate_mbps(val).is_none() {
                issues.push(format!(
                    "{label} '{val}' is invalid (expected e.g. 6M, 500k)"
                ));
            }
        }
    }
    if cfg.audio.enabled && parse_bitrate_mbps(&cfg.audio.bitrate).is_none() {
        issues.push(format!(
            "Audio bitrate '{}' is invalid (expected e.g. 192k)",
            cfg.audio.bitrate
        ));
    }
    if cfg.audio.enabled
        && cfg.audio.desktop_loopback
        && cfg.audio.desktop_mode != crate::config::DesktopAudioMode::AllDesktop
        && cfg.audio.desktop_target_exe.trim().is_empty()
    {
        issues.push(
            "Desktop process loopback mode requires a target executable (e.g. cs2.exe)".into(),
        );
    }
    for (label, val) in [
        ("Stream bitrate", &cfg.stream.bitrate),
        ("Stream max bitrate", &cfg.stream.max_bitrate),
        ("Stream bufsize", &cfg.stream.bufsize),
        ("Stream audio bitrate", &cfg.stream.audio_bitrate),
    ] {
        if parse_bitrate_mbps(val).is_none() {
            issues.push(format!(
                "{label} '{val}' is invalid (expected e.g. 6M, 128k)"
            ));
        }
    }
    if !cfg.stream.output_resolution.trim().is_empty()
        && crate::config::parse_resolution(&cfg.stream.output_resolution).is_none()
    {
        issues.push(format!(
            "Stream resolution '{}' is invalid (expected WxH with even dimensions, e.g. 1280x720)",
            cfg.stream.output_resolution
        ));
    }
    if cfg.stream.output_fps != 0 && !(15..=120).contains(&cfg.stream.output_fps) {
        issues.push(format!(
            "Stream FPS {} is invalid (expected 0 to match capture or 15..=120)",
            cfg.stream.output_fps
        ));
    }
    if cfg.stream.codec.trim().is_empty() {
        issues.push("Stream codec cannot be blank".into());
    }
    let rtmp = cfg.stream.rtmp_url.trim();
    if !rtmp.is_empty() && !crate::config::is_valid_rtmp_url(rtmp) {
        issues.push("Stream URL must start with rtmp:// or rtmps://".into());
    }
    if !cfg.stream.key.trim().is_empty()
        && cfg.stream.key.trim().chars().any(char::is_whitespace)
    {
        issues.push("Stream key must not contain whitespace".into());
    }
    for (label, dir) in [
        ("Recordings dir", &cfg.output.record_dir),
        ("Replay dir", &cfg.output.replay_dir),
        ("Clips dir", &cfg.output.clip_dir),
        ("Screenshots dir", &cfg.output.screenshot_dir),
    ] {
        if dir.trim().is_empty() {
            issues.push(format!("{label} cannot be blank"));
        }
    }
    if cfg.capture.mode.eq_ignore_ascii_case("window")
        && cfg.capture.window_exe.trim().is_empty()
        && cfg.capture.window_title.trim().is_empty()
    {
        issues.push("Window capture mode requires window_exe or window_title".into());
    }
    for (label, spec) in [
        ("start_stop", &cfg.hotkeys.start_stop),
        ("save_clip", &cfg.hotkeys.save_clip),
        ("screenshot", &cfg.hotkeys.screenshot),
        ("bookmark", &cfg.hotkeys.bookmark),
        ("mute_mic", &cfg.hotkeys.mute_mic),
        ("toggle_replay", &cfg.hotkeys.toggle_replay),
    ] {
        if !spec.trim().is_empty()
            && let Err(e) = crate::hotkeys::parse_hotkey(spec)
        {
            issues.push(format!("Invalid {label} hotkey: {e}"));
        }
    }
    let dups = find_duplicate_hotkeys(&cfg.hotkeys);
    if !dups.is_empty() {
        issues.push(format!("Duplicate hotkey(s): {}", dups.join(", ")));
    }
    if !cfg.hotkeys.ptt.trim().is_empty() {
        match crate::hotkeys::parse_hold_key(&cfg.hotkeys.ptt) {
            Err(e) => {
                issues.push(format!("Invalid PTT hold key: {e}"));
            }
            Ok(ptt_vk) if cfg.audio.mic_key_mode != MicKeyMode::Toggle => {
                for (label, spec) in [
                    ("start_stop", &cfg.hotkeys.start_stop),
                    ("save_clip", &cfg.hotkeys.save_clip),
                    ("screenshot", &cfg.hotkeys.screenshot),
                    ("bookmark", &cfg.hotkeys.bookmark),
                    ("mute_mic", &cfg.hotkeys.mute_mic),
                    ("toggle_replay", &cfg.hotkeys.toggle_replay),
                ] {
                    if !spec.trim().is_empty()
                        && let Ok((mods, vk)) = crate::hotkeys::parse_hotkey(spec)
                        && (mods & 0x000F) == 0
                        && vk == ptt_vk
                    {
                        issues.push(format!(
                            "PTT hold key '{}' collides with global hotkey '{label}'",
                            cfg.hotkeys.ptt
                        ));
                    }
                }
            }
            Ok(_) => {}
        }
    }
    if cfg.audio.mic_key_mode != MicKeyMode::Toggle && cfg.hotkeys.ptt.trim().is_empty() {
        issues.push("Push-to-Talk / Push-to-Mute mode requires a PTT hold key".into());
    }
    for (i, rule) in cfg.capture.profile_rules.iter().enumerate() {
        if rule.exe.trim().is_empty() || rule.profile.trim().is_empty() {
            issues.push(format!(
                "Auto-profile rule #{} requires both an executable name and a target profile",
                i + 1
            ));
        }
    }
    issues
}

fn section_card(
    ui: &mut egui::Ui,
    t: &Tokens,
    jump: &mut Option<SettingsSection>,
    section: SettingsSection,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let resp = widgets::card(ui, t, add_contents).response;
    if *jump == Some(section) {
        ui.scroll_to_rect(resp.rect, Some(egui::Align::TOP));
        *jump = None;
    }
}

pub fn draw(
    st: &mut RecState,
    ui_state: &mut UiState,
    t: &Tokens,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    let dirty = st.is_config_dirty();
    let locked = st.kind != ActiveKind::Idle || st.stopping;
    if ui_state.capturing_hotkey == Some(6) && st.cfg.audio.mic_key_mode == MicKeyMode::Toggle {
        ui_state.capturing_hotkey = None;
    }
    let active_file = st
        .config_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rec.toml")
        .to_string();

    // Sticky action bar + Category jump bar
    widgets::card(ui, t, |ui| {
        ui.horizontal_wrapped(|ui| {
            let save_accent = if dirty { Some(t.primary) } else { None };
            if widgets::pill_button(ui, t, &format!("Save ({active_file})"), save_accent, true)
                .clicked()
            {
                ui_state.capturing_hotkey = None;
                st.set_hotkeys_suspended(false);
                st.update_watch_exes_from_text();
                st.save_config();
            }
            if widgets::pill_button(ui, t, "Reload", None, !locked).clicked() {
                ui_state.capturing_hotkey = None;
                st.reload_config();
            }
            if widgets::pill_button(ui, t, "Copy FFmpeg Command", None, true).clicked() {
                st.copy_ffmpeg_command(ctx);
            }
            if widgets::pill_button(ui, t, "Copy Diagnostics", None, true).clicked() {
                st.copy_diagnostics(ctx);
            }
            if dirty {
                widgets::status_pill(ui, t, "Unsaved changes", t.warning);
            }
            if locked {
                widgets::status_pill(ui, t, "Session active (some settings locked)", t.tertiary);
            }
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new("Jump:")
                    .size(12.0)
                    .color(t.on_surface_variant),
            );
            for (sec, lbl) in [
                (SettingsSection::Profiles, "Profiles"),
                (SettingsSection::Appearance, "Appearance"),
                (SettingsSection::Capture, "Capture"),
                (SettingsSection::Video, "Video"),
                (SettingsSection::AudioInput, "Mic Input"),
                (SettingsSection::AudioOutput, "Audio Output"),
                (SettingsSection::AudioMixing, "Audio Mixing"),
                (SettingsSection::Output, "Output"),
                (SettingsSection::StreamHotkeys, "Stream & Hotkeys"),
            ] {
                if widgets::filter_chip(ui, t, lbl, false).clicked() {
                    ui_state.settings_jump = Some(sec);
                }
            }
        });
        if !st.status_banner.is_empty() {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(&st.status_banner)
                    .size(12.5)
                    .color(t.tertiary),
            );
        }
        let issues = validate_settings(&st.cfg);
        if !issues.is_empty() {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                widgets::status_pill(
                    ui,
                    t,
                    &format!("{} setting issue(s)", issues.len()),
                    t.warning,
                );
                for issue in issues.iter().take(3) {
                    ui.colored_label(t.warning, issue);
                }
            });
        }
    });

    ui.add_space(10.0);

    egui::ScrollArea::vertical()
        .id_salt("md3_settings_scroll")
        .show(ui, |ui| {
            // Profiles (.toml)
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::Profiles,
                |ui| {
                    ui.label(
                        egui::RichText::new("Config Profiles (.toml)")
                            .size(15.0)
                            .strong()
                            .color(t.on_surface),
                    );
                    ui.add_space(8.0);
                    let profiles = st.profiles.clone();
                    // Cache parsed target scope per profile by mtime so dropdown rendering stays cheap.
                    let profile_scopes: Vec<(String, std::path::PathBuf, ProfileTargetScope)> =
                        profiles
                            .iter()
                            .map(|(name, path)| {
                                let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
                                let scope = match ui_state.profile_scope_cache.get(path) {
                                    Some((cached_mtime, cached_scope))
                                        if *cached_mtime == mtime =>
                                    {
                                        cached_scope.clone()
                                    }
                                    _ => {
                                        let parsed = crate::gui::read_profile_target_scope(path);
                                        ui_state
                                            .profile_scope_cache
                                            .insert(path.clone(), (mtime, parsed.clone()));
                                        parsed
                                    }
                                };
                                (name.clone(), path.clone(), scope)
                            })
                            .collect();
                    ui_state
                        .profile_scope_cache
                        .retain(|k, _| profiles.iter().any(|(_, p)| p == k));

                    let is_custom = st.is_custom_profile(&st.config_path);
                    egui::Grid::new("md3_prof_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Filter by target:");
                            ui.horizontal_wrapped(|ui| {
                                if widgets::filter_chip(
                                    ui,
                                    t,
                                    "All",
                                    ui_state.profile_scope_filter == ProfileScopeFilter::All,
                                )
                                .clicked()
                                {
                                    ui_state.profile_scope_filter = ProfileScopeFilter::All;
                                }
                                let mut monitor_ids: Vec<u32> = if st.monitors.is_empty() {
                                    let mut ids = Vec::new();
                                    for (_, _, scope) in &profile_scopes {
                                        if let ProfileTargetScope::Desktop { monitor_index, .. } =
                                            *scope
                                            && !ids.contains(&monitor_index)
                                        {
                                            ids.push(monitor_index);
                                        }
                                    }
                                    ids.sort();
                                    ids
                                } else {
                                    st.monitors.iter().map(|m| m.index).collect()
                                };
                                if !monitor_ids.contains(&st.cfg.capture.monitor_index)
                                    && st.cfg.capture.mode.trim().eq_ignore_ascii_case("desktop")
                                {
                                    monitor_ids.push(st.cfg.capture.monitor_index);
                                    monitor_ids.sort();
                                }
                                for idx in monitor_ids {
                                    let chip_label = if !st.monitors.is_empty() {
                                        if windows_enum::monitor_hdr_active(&st.monitors, idx) {
                                            format!("Mon {idx} (HDR)")
                                        } else {
                                            format!("Mon {idx} (SDR)")
                                        }
                                    } else {
                                        format!("Mon {idx}")
                                    };
                                    let active = ui_state.profile_scope_filter
                                        == ProfileScopeFilter::Monitor(idx);
                                    if widgets::filter_chip(ui, t, &chip_label, active).clicked() {
                                        ui_state.profile_scope_filter =
                                            ProfileScopeFilter::Monitor(idx);
                                    }
                                }
                                if widgets::filter_chip(
                                    ui,
                                    t,
                                    "Window",
                                    ui_state.profile_scope_filter == ProfileScopeFilter::Window,
                                )
                                .clicked()
                                {
                                    ui_state.profile_scope_filter = ProfileScopeFilter::Window;
                                }
                            });
                            ui.end_row();

                            ui.label("Active profile:");
                            ui.horizontal_wrapped(|ui| {
                                ui.add_enabled_ui(!locked, |ui| {
                                    let active_key =
                                        crate::gui::normalize_media_key(&st.config_path);
                                    let current_name = profiles
                                        .iter()
                                        .find(|(_, p)| {
                                            crate::gui::normalize_media_key(p) == active_key
                                        })
                                        .map(|(n, _)| n.clone())
                                        .unwrap_or_else(|| active_file.clone());
                                    egui::ComboBox::from_id_salt("md3_prof_picker")
                                        .selected_text(current_name)
                                        .show_ui(ui, |ui| {
                                            let mut shown = 0usize;
                                            for (name, path, scope) in &profile_scopes {
                                                let matches_filter =
                                                    match ui_state.profile_scope_filter {
                                                        ProfileScopeFilter::All => true,
                                                        ProfileScopeFilter::Monitor(idx) => {
                                                            matches!(
                                                                scope,
                                                                ProfileTargetScope::Desktop {
                                                                    monitor_index,
                                                                    ..
                                                                } if *monitor_index == idx
                                                            )
                                                        }
                                                        ProfileScopeFilter::Window => {
                                                            matches!(
                                                                scope,
                                                                ProfileTargetScope::Window { .. }
                                                            )
                                                        }
                                                    };
                                                if !matches_filter {
                                                    continue;
                                                }
                                                shown += 1;
                                                let selected =
                                                    crate::gui::normalize_media_key(path)
                                                        == active_key;
                                                let badge = crate::gui::profile_scope_badge(
                                                    scope,
                                                    &st.monitors,
                                                );
                                                let display = if badge.is_empty() {
                                                    name.clone()
                                                } else {
                                                    format!("{name}  ·  {badge}")
                                                };
                                                if ui
                                                    .selectable_label(selected, display)
                                                    .clicked()
                                                    && !selected
                                                {
                                                    ui_state.capturing_hotkey = None;
                                                    st.switch_profile(path.to_path_buf());
                                                }
                                            }
                                            if shown == 0 {
                                                ui.colored_label(
                                                    t.on_surface_variant,
                                                    "(no profiles match this target filter)",
                                                );
                                            }
                                        });
                                    if ui
                                        .add_enabled(
                                            is_custom,
                                            egui::Button::new(
                                                egui::RichText::new("Delete").color(t.error),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        ui_state.capturing_hotkey = None;
                                        let p = st.config_path.clone();
                                        st.delete_profile(&p);
                                    }
                                });
                                if widgets::filter_chip(ui, t, "Refresh", false).clicked() {
                                    st.refresh_profiles();
                                }
                                if widgets::filter_chip(ui, t, "Open Folder", false).clicked() {
                                    st.open_profiles_folder();
                                }
                            });
                            ui.end_row();

                            ui.label("Save as new profile:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut ui_state.new_profile_name)
                                            .desired_width(180.0)
                                            .hint_text("e.g. competitive, streaming..."),
                                    );
                                    if widgets::filter_chip(ui, t, "Save As .toml", false).clicked() {
                                        ui_state.capturing_hotkey = None;
                                        if st.save_profile_as(&ui_state.new_profile_name) {
                                            ui_state.new_profile_name.clear();
                                        }
                                    }
                                });
                            });
                            ui.end_row();

                            ui.label("AI / TOML:");
                            ui.horizontal_wrapped(|ui| {
                                if widgets::filter_chip(ui, t, "Copy AI Prompt", false).clicked() {
                                    ui.ctx().copy_text(st.cfg.ai_preset_prompt());
                                    st.push_toast(
                                        "Copied AI preset prompt (stream key redacted)",
                                        ToastKind::Success,
                                    );
                                }
                                if widgets::filter_chip(ui, t, "Copy TOML", false).clicked() {
                                    match st.cfg.to_shareable_toml() {
                                        Ok(text) => {
                                            ui.ctx().copy_text(text);
                                            st.push_toast(
                                                "Copied current TOML (stream key redacted)",
                                                ToastKind::Success,
                                            );
                                        }
                                        Err(e) => st.push_toast(e, ToastKind::Error),
                                    }
                                }
                                if widgets::filter_chip(
                                    ui,
                                    t,
                                    "Import / Edit TOML",
                                    ui_state.show_profile_toml,
                                )
                                .clicked()
                                {
                                    ui_state.show_profile_toml = !ui_state.show_profile_toml;
                                    if ui_state.show_profile_toml
                                        && ui_state.profile_toml_draft.trim().is_empty()
                                        && let Ok(text) = st.cfg.to_shareable_toml()
                                    {
                                        ui_state.profile_toml_draft = text;
                                    }
                                }
                            });
                            ui.end_row();
                        });
                    if ui_state.show_profile_toml {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(
                                "Paste AI-generated TOML below, click Load into UI to tweak with normal controls, then Save or Save As .toml.",
                            )
                            .size(11.5)
                            .color(t.on_surface_variant),
                        );
                        ui.add_space(4.0);
                        ui.add_enabled_ui(!locked, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("profile_toml_scroll")
                                .max_height(210.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(&mut ui_state.profile_toml_draft)
                                            .code_editor()
                                            .desired_width(f32::INFINITY)
                                            .desired_rows(10),
                                    );
                                });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                if widgets::filter_chip(ui, t, "Load into UI", false).clicked() {
                                    ui_state.capturing_hotkey = None;
                                    if let Err(e) = st.apply_toml_draft(&ui_state.profile_toml_draft)
                                    {
                                        st.log(format!("TOML import failed: {e}"));
                                        st.status_banner = e.clone();
                                        st.push_toast(e, ToastKind::Error);
                                    }
                                }
                                if widgets::filter_chip(ui, t, "Load Current", false).clicked() {
                                    match st.cfg.to_shareable_toml() {
                                        Ok(text) => ui_state.profile_toml_draft = text,
                                        Err(e) => st.push_toast(e, ToastKind::Error),
                                    }
                                }
                                if widgets::filter_chip(ui, t, "Clear", false).clicked() {
                                    ui_state.profile_toml_draft.clear();
                                }
                            });
                        });
                    }
                },
            );

            ui.add_space(10.0);

            // 0. Appearance, Scaling & QOL
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::Appearance,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Appearance, Scaling & QOL")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Reset").clicked() {
                                st.reset_appearance();
                            }
                        });
                    });
                    ui.add_space(8.0);
                    egui::Grid::new("md3_ui_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("UI Scale:");
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(
                                        egui::Slider::new(&mut st.cfg.ui.scale, 0.80..=1.75)
                                            .step_by(0.05)
                                            .suffix("x"),
                                    )
                                    .changed()
                                {
                                    st.cfg.ui.scale = (st.cfg.ui.scale * 100.0).round() / 100.0;
                                }
                                for (val, lbl) in [
                                    (0.90_f32, "0.9x"),
                                    (1.00, "1.0x"),
                                    (1.15, "1.15x"),
                                    (1.25, "1.25x"),
                                    (1.50, "1.5x"),
                                ] {
                                    let selected = (st.cfg.ui.scale - val).abs() < 0.02;
                                    if widgets::filter_chip(ui, t, lbl, selected).clicked() {
                                        st.cfg.ui.scale = val;
                                    }
                                }
                            });
                            ui.end_row();

                            ui.label("Theme & Density:");
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Light mode");
                                widgets::md_switch(ui, t, &mut st.cfg.ui.light_mode, true);
                                ui.add_space(12.0);
                                ui.label("Compact layout");
                                widgets::md_switch(ui, t, &mut st.cfg.ui.compact, true);
                            });
                            ui.end_row();

                            ui.label("Accent color:");
                            ui.horizontal_wrapped(|ui| {
                                for (acc, lbl) in [
                                    (UiAccent::Crimson, "Crimson"),
                                    (UiAccent::Teal, "Teal"),
                                    (UiAccent::Violet, "Violet"),
                                    (UiAccent::Amber, "Amber"),
                                    (UiAccent::Emerald, "Emerald"),
                                ] {
                                    if widgets::filter_chip(ui, t, lbl, st.cfg.ui.accent == acc)
                                        .clicked()
                                    {
                                        st.cfg.ui.accent = acc;
                                    }
                                }
                            });
                            ui.end_row();

                            ui.label("Telemetry sparklines:");
                            ui.horizontal_wrapped(|ui| {
                                widgets::md_switch(ui, t, &mut st.cfg.ui.show_sparklines, true);
                                ui.add_space(12.0);
                                ui.label("Confirm before delete");
                                widgets::md_switch(ui, t, &mut st.cfg.ui.confirm_delete, true);
                            });
                            ui.end_row();

                            ui.label("Live stats in title bar:");
                            widgets::md_switch(ui, t, &mut st.cfg.ui.title_stats, true);
                            ui.end_row();

                            ui.label("In-game status HUD:");
                            ui.horizontal_wrapped(|ui| {
                                widgets::md_switch(ui, t, &mut st.cfg.ui.hud_enabled, true);
                                ui.add_space(12.0);
                                ui.label("Show when idle");
                                widgets::md_switch(
                                    ui,
                                    t,
                                    &mut st.cfg.ui.hud_show_when_idle,
                                    st.cfg.ui.hud_enabled,
                                );
                            });
                            ui.end_row();

                            if st.cfg.ui.hud_enabled {
                                ui.label("HUD corner / monitor / alpha:");
                                ui.horizontal_wrapped(|ui| {
                                    for (c, lbl) in [
                                        (crate::config::HudCorner::TopLeft, "Top-Left"),
                                        (crate::config::HudCorner::TopRight, "Top-Right"),
                                        (crate::config::HudCorner::BottomLeft, "Bottom-Left"),
                                        (crate::config::HudCorner::BottomRight, "Bottom-Right"),
                                    ] {
                                        if widgets::filter_chip(
                                            ui,
                                            t,
                                            lbl,
                                            st.cfg.ui.hud_corner == c,
                                        )
                                        .clicked()
                                        {
                                            st.cfg.ui.hud_corner = c;
                                        }
                                    }
                                    egui::ComboBox::from_id_salt("md3_hud_mon")
                                        .selected_text(format!(
                                            "Mon {}",
                                            st.cfg.ui.hud_monitor_index
                                        ))
                                        .show_ui(ui, |ui| {
                                            for m in &st.monitors {
                                                ui.selectable_value(
                                                    &mut st.cfg.ui.hud_monitor_index,
                                                    m.index,
                                                    m.label(),
                                                );
                                            }
                                        });
                                    if ui.button("Refresh").clicked() {
                                        st.monitors = crate::windows_enum::list_monitors();
                                    }
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut st.cfg.ui.hud_opacity, 0.30..=1.0)
                                                .step_by(0.05)
                                                .fixed_decimals(2),
                                        )
                                        .changed()
                                    {
                                        st.cfg.ui.hud_opacity =
                                            (st.cfg.ui.hud_opacity * 100.0).round() / 100.0;
                                    }
                                });
                                ui.end_row();
                            }
                        });
                },
            );

            ui.add_space(10.0);

            // 1. Capture
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::Capture,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Capture")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!locked, egui::Button::new("Reset"))
                                .clicked()
                            {
                                st.cfg.capture = CaptureConfig::default();
                                st.watch_exes_text.clear();
                                st.auto_armed = false;
                                st.reset_auto_arm_state();
                            }
                        });
                    });
                    ui.add_space(8.0);
                    ui.add_enabled_ui(!locked, |ui| {
                        egui::Grid::new("md3_cap_grid")
                            .num_columns(2)
                            .spacing([16.0, 8.0])
                            .show(ui, |ui| {
                                ui.label("Mode:");
                                egui::ComboBox::from_id_salt("md3_cap_mode")
                                    .selected_text(&st.cfg.capture.mode)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut st.cfg.capture.mode,
                                            "desktop".into(),
                                            "desktop",
                                        );
                                        ui.selectable_value(
                                            &mut st.cfg.capture.mode,
                                            "window".into(),
                                            "window",
                                        );
                                    });
                                ui.end_row();

                                ui.label("Monitor:");
                                ui.horizontal(|ui| {
                                    let current_label = st
                                        .monitors
                                        .iter()
                                        .find(|m| m.index == st.cfg.capture.monitor_index)
                                        .map(|m| m.label())
                                        .unwrap_or_else(|| {
                                            format!("Monitor {}", st.cfg.capture.monitor_index)
                                        });
                                    egui::ComboBox::from_id_salt("md3_mon_picker")
                                        .selected_text(current_label)
                                        .show_ui(ui, |ui| {
                                            for m in &st.monitors {
                                                if ui
                                                    .selectable_label(
                                                        st.cfg.capture.monitor_index == m.index,
                                                        m.label(),
                                                    )
                                                    .clicked()
                                                {
                                                    st.cfg.capture.monitor_index = m.index;
                                                    st.cfg.capture.mode = "desktop".into();
                                                }
                                            }
                                        });
                                    ui.add(
                                        egui::DragValue::new(&mut st.cfg.capture.monitor_index)
                                            .range(0..=8),
                                    );
                                    if ui.button("Refresh").clicked() {
                                        st.monitors = windows_enum::list_monitors();
                                    }
                                });
                                ui.end_row();

                                ui.label("Framerate:");
                                ui.add(
                                    egui::DragValue::new(&mut st.cfg.capture.framerate)
                                        .range(15..=240),
                                );
                                ui.end_row();

                                ui.label("Pick open window:");
                                ui.horizontal(|ui| {
                                    let preview = if st.cfg.capture.window_exe.is_empty() {
                                        "(select window)".to_string()
                                    } else {
                                        st.cfg.capture.window_exe.clone()
                                    };
                                    egui::ComboBox::from_id_salt("md3_win_picker")
                                        .selected_text(preview)
                                        .show_ui(ui, |ui| {
                                            for w in &st.open_windows {
                                                let label = format!(
                                                    "{} — {}",
                                                    w.exe,
                                                    truncate(&w.title, 36)
                                                );
                                                let regex = w.exe_regex();
                                                if ui
                                                    .selectable_label(
                                                        st.cfg.capture.window_exe == regex,
                                                        label,
                                                    )
                                                    .clicked()
                                                {
                                                    st.cfg.capture.window_exe = regex;
                                                    st.cfg.capture.window_title.clear();
                                                    st.cfg.capture.mode = "window".into();
                                                }
                                            }
                                        });
                                    if ui.button("Refresh").clicked() {
                                        st.open_windows = windows_enum::list_visible_windows();
                                    }
                                    let has_window_target =
                                        !st.cfg.capture.window_exe.trim().is_empty()
                                            || !st.cfg.capture.window_title.trim().is_empty();
                                    if ui
                                        .add_enabled(
                                            has_window_target,
                                            egui::Button::new("Save Preset + Rule"),
                                        )
                                        .on_hover_text(
                                            "Saves current settings as profiles/<app>.toml and adds/updates an auto-switch rule for this window",
                                        )
                                        .clicked()
                                    {
                                        ui_state.capturing_hotkey = None;
                                        st.save_window_preset_and_rule(true);
                                    }
                                });
                                ui.end_row();

                                ui.label("Window exe / title regex:");
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.capture.window_exe)
                                            .desired_width(140.0)
                                            .hint_text("exe regex"),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(
                                            &mut st.cfg.capture.window_title,
                                        )
                                        .desired_width(140.0)
                                        .hint_text("title regex"),
                                    );
                                });
                                ui.end_row();

                                ui.label("Capture cursor:");
                                widgets::md_switch(
                                    ui,
                                    t,
                                    &mut st.cfg.capture.capture_cursor,
                                    !locked,
                                );
                                ui.end_row();

                                ui.label("HDR processing:");
                                let is_desktop_mode = st
                                    .cfg
                                    .capture
                                    .mode
                                    .trim()
                                    .eq_ignore_ascii_case("desktop");
                                let monitor_hdr_active = crate::windows_enum::monitor_hdr_active(
                                    &st.monitors,
                                    st.cfg.capture.monitor_index,
                                );
                                let hdr_blocked_by_sdr =
                                    is_desktop_mode && !st.monitors.is_empty() && !monitor_hdr_active;
                                let hdr_controls_enabled = !locked && !hdr_blocked_by_sdr;
                                ui.vertical(|ui| {
                                    if hdr_blocked_by_sdr {
                                        let msg = if st.cfg.capture.hdr_tonemap
                                            || st.cfg.capture.hdr_passthrough
                                        {
                                            format!(
                                                "Monitor {} is SDR-only — HDR settings are disabled here and will fall back to SDR on capture",
                                                st.cfg.capture.monitor_index
                                            )
                                        } else {
                                            format!(
                                                "Monitor {} is SDR-only — select an HDR-active monitor to enable HDR settings",
                                                st.cfg.capture.monitor_index
                                            )
                                        };
                                        ui.colored_label(t.warning, msg);
                                        ui.add_space(2.0);
                                    } else if is_desktop_mode && monitor_hdr_active {
                                        ui.colored_label(
                                            t.success,
                                            format!(
                                                "Monitor {} has HDR active",
                                                st.cfg.capture.monitor_index
                                            ),
                                        );
                                        ui.add_space(2.0);
                                    }
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label("HDR -> SDR tonemap");
                                        if widgets::md_switch(
                                            ui,
                                            t,
                                            &mut st.cfg.capture.hdr_tonemap,
                                            hdr_controls_enabled,
                                        )
                                        .on_disabled_hover_text(if hdr_blocked_by_sdr {
                                            "Selected monitor is SDR-only"
                                        } else {
                                            "Stop recording to change HDR settings"
                                        })
                                        .changed()
                                            && st.cfg.capture.hdr_tonemap
                                        {
                                            st.cfg.capture.hdr_passthrough = false;
                                        }
                                        ui.add_space(12.0);
                                        ui.label("HDR 10-bit passthrough");
                                        if widgets::md_switch(
                                            ui,
                                            t,
                                            &mut st.cfg.capture.hdr_passthrough,
                                            hdr_controls_enabled,
                                        )
                                        .on_disabled_hover_text(if hdr_blocked_by_sdr {
                                            "Selected monitor is SDR-only"
                                        } else {
                                            "Stop recording to change HDR settings"
                                        })
                                        .changed()
                                            && st.cfg.capture.hdr_passthrough
                                        {
                                            st.cfg.capture.hdr_tonemap = false;
                                        }
                                    });
                                    if !hdr_blocked_by_sdr
                                        && st.cfg.capture.hdr_passthrough
                                        && !st.cfg.video.codec.eq_ignore_ascii_case("av1_amf")
                                        && !st.cfg.video.codec.eq_ignore_ascii_case("hevc_amf")
                                    {
                                        ui.colored_label(
                                            t.warning,
                                            "10-bit passthrough requires av1_amf or hevc_amf (falls back to tonemap)",
                                        );
                                    }
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.label("HDR backend:");
                                        let backend_label = if st
                                            .cfg
                                            .capture
                                            .hdr_backend
                                            .eq_ignore_ascii_case("libplacebo")
                                        {
                                            "GPU (libplacebo)"
                                        } else {
                                            "CPU (zscale)"
                                        };
                                        ui.add_enabled_ui(hdr_controls_enabled, |ui| {
                                            egui::ComboBox::from_id_salt("hdr_backend_combo")
                                                .selected_text(backend_label)
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(
                                                        &mut st.cfg.capture.hdr_backend,
                                                        "zscale".to_string(),
                                                        "CPU (zscale)",
                                                    );
                                                    ui.selectable_value(
                                                        &mut st.cfg.capture.hdr_backend,
                                                        "libplacebo".to_string(),
                                                        "GPU (libplacebo)",
                                                    );
                                                });
                                        });
                                    });
                                });
                                ui.end_row();

                                ui.label("Auto-arm exes (csv):");
                                if ui.text_edit_singleline(&mut st.watch_exes_text).changed() {
                                    st.update_watch_exes_from_text();
                                }
                                ui.end_row();

                                ui.label("Auto-profile rules:");
                                ui.vertical(|ui| {
                                    let mut rules_changed = false;
                                    let mut remove_idx = None;
                                    let profile_options: Vec<(String, String)> = st
                                        .profiles
                                        .iter()
                                        .map(|(label, path)| {
                                            if st.is_custom_profile(path) {
                                                let stem = path
                                                    .file_stem()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or(label.as_str())
                                                    .to_string();
                                                (stem.clone(), stem)
                                            } else {
                                                ("default".to_string(), label.clone())
                                            }
                                        })
                                        .collect();
                                    for (idx, rule) in
                                        st.cfg.capture.profile_rules.iter_mut().enumerate()
                                    {
                                        ui.horizontal_wrapped(|ui| {
                                            if ui
                                                .add(
                                                    egui::TextEdit::singleline(&mut rule.exe)
                                                        .desired_width(115.0)
                                                        .hint_text("game.exe"),
                                                )
                                                .changed()
                                            {
                                                rules_changed = true;
                                            }
                                            let trimmed_prof = rule.profile.trim();
                                            let match_prof = trimmed_prof
                                                .len()
                                                .checked_sub(5)
                                                .filter(|&i| {
                                                    trimmed_prof.is_char_boundary(i)
                                                        && trimmed_prof[i..]
                                                            .eq_ignore_ascii_case(".toml")
                                                })
                                                .map_or(trimmed_prof, |i| &trimmed_prof[..i])
                                                .to_string();
                                            let matched_label = profile_options
                                                .iter()
                                                .find(|(val, _)| {
                                                    val.eq_ignore_ascii_case(&match_prof)
                                                        || (val == "default"
                                                            && match_prof
                                                                .eq_ignore_ascii_case("rec"))
                                                })
                                                .map(|(_, label)| label.clone());
                                            let is_missing = !trimmed_prof.is_empty()
                                                && matched_label.is_none();
                                            let selected_text = if trimmed_prof.is_empty() {
                                                "Select profile...".to_string()
                                            } else if let Some(label) = matched_label {
                                                label
                                            } else {
                                                format!("{trimmed_prof} (missing)")
                                            };
                                            egui::ComboBox::from_id_salt(("auto_rule_prof", idx))
                                                .width(125.0)
                                                .selected_text(if is_missing {
                                                    egui::RichText::new(selected_text)
                                                        .color(t.warning)
                                                } else {
                                                    egui::RichText::new(selected_text)
                                                })
                                                .show_ui(ui, |ui| {
                                                    for (val, label) in &profile_options {
                                                        let selected = match_prof
                                                            .eq_ignore_ascii_case(val)
                                                            || (val == "default"
                                                                && match_prof
                                                                    .eq_ignore_ascii_case("rec"));
                                                        if ui
                                                            .selectable_label(selected, label)
                                                            .clicked()
                                                            && !selected
                                                        {
                                                            rule.profile = val.clone();
                                                            rules_changed = true;
                                                        }
                                                    }
                                                });
                                            if ui
                                                .checkbox(&mut rule.auto_replay, "Auto-replay")
                                                .changed()
                                            {
                                                rules_changed = true;
                                            }
                                            if ui.button("×").clicked() {
                                                remove_idx = Some(idx);
                                            }
                                        });
                                    }
                                    if let Some(idx) = remove_idx {
                                        st.cfg.capture.profile_rules.remove(idx);
                                        rules_changed = true;
                                    }
                                    if ui.button("+ Add rule").clicked() {
                                        st.cfg.capture.profile_rules.push(
                                            crate::config::AutoProfileRule {
                                                exe: String::new(),
                                                profile: String::new(),
                                                auto_replay: true,
                                            },
                                        );
                                        rules_changed = true;
                                    }
                                    if rules_changed {
                                        st.reset_auto_arm_state();
                                    }
                                });
                                ui.end_row();
                                ui.label("Capture preview:");
                                ui.horizontal_wrapped(|ui| {
                                    let preview_was_enabled = st.cfg.ui.preview_enabled;
                                    widgets::md_switch(
                                        ui,
                                        t,
                                        &mut st.cfg.ui.preview_enabled,
                                        true,
                                    );
                                    if !preview_was_enabled && st.cfg.ui.preview_enabled {
                                        ui_state.preview_error = None;
                                    }
                                    let rate_label = match st.cfg.ui.preview_fps {
                                        0 => "Manual",
                                        1 => "1 FPS",
                                        2 => "2 FPS",
                                        _ => "5 FPS",
                                    };
                                    egui::ComboBox::from_id_salt("preview_fps_combo")
                                        .width(82.0)
                                        .selected_text(rate_label)
                                        .show_ui(ui, |ui| {
                                            for (fps, lbl) in [
                                                (0u32, "Manual"),
                                                (1, "1 FPS"),
                                                (2, "2 FPS"),
                                                (5, "5 FPS"),
                                            ] {
                                                ui.selectable_value(
                                                    &mut st.cfg.ui.preview_fps,
                                                    fps,
                                                    lbl,
                                                );
                                            }
                                        });
                                    let width_label = format!("{}px", st.cfg.ui.preview_width);
                                    egui::ComboBox::from_id_salt("preview_width_combo")
                                        .width(74.0)
                                        .selected_text(width_label)
                                        .show_ui(ui, |ui| {
                                            for w in [480u32, 640, 960] {
                                                ui.selectable_value(
                                                    &mut st.cfg.ui.preview_width,
                                                    w,
                                                    format!("{w}px"),
                                                );
                                            }
                                        });
                                    let can_refresh = !locked && ui_state.preview_rx.is_none();
                                    let refresh_clicked = ui
                                        .add_enabled(can_refresh, egui::Button::new("Refresh Now"))
                                        .clicked();
                                    if refresh_clicked {
                                        let cfg = st.cfg.clone();
                                        let ctx = ui.ctx().clone();
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        ui_state.preview_rx = Some(rx);
                                        ui_state.preview_error = None;
                                        ui_state.preview_last_at = Some(std::time::Instant::now());
                                        std::thread::spawn(move || {
                                            let _ =
                                                tx.send(crate::ffmpeg::capture_preview_frame(&cfg));
                                            ctx.request_repaint();
                                        });
                                    }
                                });
                                ui.end_row();
                            });

                        // Poll in-flight preview frame capture
                        if let Some(rx) = &ui_state.preview_rx {
                            match rx.try_recv() {
                                Ok(Ok(ppm_bytes)) => {
                                    ui_state.preview_rx = None;
                                    match crate::ffmpeg::decode_ppm_p6(&ppm_bytes) {
                                        Ok((w, h, rgb)) => {
                                            let color = egui::ColorImage::from_rgb([w, h], rgb);
                                            ui_state.preview_tex = Some(ui.ctx().load_texture(
                                                "settings_capture_preview",
                                                color,
                                                egui::TextureOptions::LINEAR,
                                            ));
                                            ui_state.preview_error = None;
                                        }
                                        Err(e) => {
                                            ui_state.preview_error =
                                                Some(format!("Failed to decode preview: {e}"));
                                        }
                                    }
                                }
                                Ok(Err(e)) => {
                                    ui_state.preview_rx = None;
                                    ui_state.preview_error = Some(e);
                                }
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    ui_state.preview_rx = None;
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                            }
                        }

                        // Auto-refresh preview when enabled and idle (pause after errors until manual Refresh Now)
                        if !locked
                            && !st.window_hidden
                            && st.cfg.ui.preview_enabled
                            && st.cfg.ui.preview_fps > 0
                            && ui_state.preview_rx.is_none()
                            && ui_state.preview_error.is_none()
                        {
                            let interval = std::time::Duration::from_secs_f64(
                                1.0 / st.cfg.ui.preview_fps as f64,
                            );
                            let due = ui_state
                                .preview_last_at
                                .is_none_or(|t0| t0.elapsed() >= interval);
                            if due {
                                let cfg = st.cfg.clone();
                                let ctx = ui.ctx().clone();
                                let (tx, rx) = std::sync::mpsc::channel();
                                ui_state.preview_rx = Some(rx);
                                ui_state.preview_last_at = Some(std::time::Instant::now());
                                std::thread::spawn(move || {
                                    let _ = tx.send(crate::ffmpeg::capture_preview_frame(&cfg));
                                    ctx.request_repaint();
                                });
                            } else if let Some(t0) = ui_state.preview_last_at {
                                ui.ctx()
                                    .request_repaint_after(interval.saturating_sub(t0.elapsed()));
                            }
                        }

                        if ui_state.preview_tex.is_some() || ui_state.preview_error.is_some() {
                            ui.add_space(6.0);
                            if let Some(tex) = &ui_state.preview_tex {
                                let [w, h] = tex.resolution();
                                if w > 0 && h > 0 {
                                    let aspect = w as f32 / h as f32;
                                    let avail_w = ui.available_width().min(420.0);
                                    let draw_h = (avail_w / aspect).min(220.0);
                                    let draw_w = draw_h * aspect;
                                    ui.image((tex.id(), egui::vec2(draw_w, draw_h)));
                                }
                            }
                            if let Some(err) = &ui_state.preview_error {
                                ui.colored_label(t.error, format!("Preview error: {err}"));
                            }
                            if st.cfg.ui.preview_enabled {
                                ui.label(
                                    egui::RichText::new(
                                        "Shows framing, cursor, and HDR tonemap/backend colors (not codec compression). Auto-pauses while recording.",
                                    )
                                    .size(11.0)
                                    .color(t.on_surface_variant),
                                );
                            }
                        }
                    });
                },
            );

            ui.add_space(10.0);

            // 2. Video Encoder
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::Video,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Video Encoder (AMF)")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!locked, egui::Button::new("Reset"))
                                .clicked()
                            {
                                st.cfg.video = VideoConfig::default();
                            }
                        });
                    });
                    ui.add_space(8.0);
                    ui.add_enabled_ui(!locked, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Presets:");
                            for (id, lbl) in [
                                ("rx9070xt", "RX 9070 XT Optimal"),
                                ("high_quality", "High Quality AV1"),
                                ("balanced", "Balanced AV1"),
                                ("compact", "Compact VBR"),
                                ("stream", "Stream H.264"),
                            ] {
                                if widgets::filter_chip(ui, t, lbl, false).clicked() {
                                    st.cfg.apply_preset(id);
                                }
                            }
                        });
                        ui.add_space(8.0);
                        egui::Grid::new("md3_vid_grid")
                            .num_columns(2)
                            .spacing([16.0, 8.0])
                            .show(ui, |ui| {
                                ui.label("Codec:");
                                let codec_before = st.cfg.video.codec.clone();
                                egui::ComboBox::from_id_salt("md3_vid_codec")
                                    .selected_text(&st.cfg.video.codec)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut st.cfg.video.codec,
                                            "av1_amf".into(),
                                            "av1_amf",
                                        );
                                        ui.selectable_value(
                                            &mut st.cfg.video.codec,
                                            "hevc_amf".into(),
                                            "hevc_amf",
                                        );
                                        ui.selectable_value(
                                            &mut st.cfg.video.codec,
                                            "h264_amf".into(),
                                            "h264_amf",
                                        );
                                    });
                                if st.cfg.video.codec != codec_before {
                                    crate::config::clamp_qp_for_codec(&mut st.cfg.video);
                                }
                                ui.end_row();

                                ui.label("Rate control:");
                                let rc_before = st.cfg.video.rate_control.clone();
                                egui::ComboBox::from_id_salt("md3_vid_rc")
                                    .selected_text(&st.cfg.video.rate_control)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut st.cfg.video.rate_control,
                                            "cqp".into(),
                                            "cqp",
                                        );
                                        ui.selectable_value(
                                            &mut st.cfg.video.rate_control,
                                            "vbr_peak".into(),
                                            "vbr_peak",
                                        );
                                        ui.selectable_value(
                                            &mut st.cfg.video.rate_control,
                                            "cbr".into(),
                                            "cbr",
                                        );
                                    });
                                if st.cfg.video.rate_control != rc_before
                                    && st.cfg.video.rate_control.eq_ignore_ascii_case("cqp")
                                {
                                    st.cfg.video.preencode = false;
                                    st.cfg.video.preanalysis = false;
                                }
                                ui.end_row();

                                ui.label("Bitrate / Max / Buf:");
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.video.bitrate)
                                            .desired_width(72.0),
                                    );
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(
                                                &mut st.cfg.video.max_bitrate,
                                            )
                                            .desired_width(72.0),
                                        )
                                        .changed()
                                    {
                                        st.cfg.video.bufsize = st.cfg.video.max_bitrate.clone();
                                    }
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.video.bufsize)
                                            .desired_width(72.0),
                                    );
                                });
                                ui.end_row();

                                ui.label("Est. size:");
                                if st.cfg.video.rate_control.eq_ignore_ascii_case("cqp") {
                                    ui.label("Varies by scene (CQP)");
                                } else if let Some(v_mbps) =
                                    parse_bitrate_mbps(&st.cfg.video.bitrate)
                                {
                                    let a_mbps = if st.cfg.audio.enabled {
                                        parse_bitrate_mbps(&st.cfg.audio.bitrate).unwrap_or(0.192)
                                    } else {
                                        0.0
                                    };
                                    let mb_per_min = (v_mbps + a_mbps) * 60.0 / 8.0;
                                    let gb_per_hr = mb_per_min * 60.0 / 1024.0;
                                    ui.monospace(format!(
                                        "~{mb_per_min:.1} MB/min (~{gb_per_hr:.2} GB/hr)"
                                    ));
                                } else {
                                    ui.colored_label(t.error, "Invalid bitrate");
                                }
                                ui.end_row();
                            });

                        ui.add_space(6.0);
                        egui::CollapsingHeader::new("Advanced AMF Encoder Settings")
                            .default_open(false)
                            .show(ui, |ui| {
                                let qp_max = if st.cfg.video.codec.eq_ignore_ascii_case("av1_amf") {
                                    255
                                } else {
                                    51
                                };
                                egui::Grid::new("md3_vid_adv_grid")
                                    .num_columns(2)
                                    .spacing([16.0, 8.0])
                                    .show(ui, |ui| {
                                        ui.label("QP (I / P / B):");
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::DragValue::new(&mut st.cfg.video.qp_i)
                                                    .range(0..=qp_max),
                                            );
                                            ui.add(
                                                egui::DragValue::new(&mut st.cfg.video.qp_p)
                                                    .range(0..=qp_max),
                                            );
                                            ui.add(
                                                egui::DragValue::new(&mut st.cfg.video.qp_b)
                                                    .range(0..=qp_max),
                                            );
                                        });
                                        ui.end_row();

                                        ui.label("GOP / B-frames / Pattern:");
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::DragValue::new(&mut st.cfg.video.gop)
                                                    .range(1..=3600),
                                            );
                                            ui.add(
                                                egui::DragValue::new(&mut st.cfg.video.b_frames)
                                                    .range(0..=3),
                                            );
                                            ui.add(
                                                egui::DragValue::new(&mut st.cfg.video.bf_pattern)
                                                    .range(0..=3),
                                            );
                                        });
                                        ui.end_row();

                                        ui.label("AQ / PAQ / TAQ:");
                                        ui.horizontal(|ui| {
                                            egui::ComboBox::from_id_salt("md3_vid_aq")
                                                .selected_text(&st.cfg.video.aq_mode)
                                                .show_ui(ui, |ui| {
                                                    for mode in ["none", "vbaq", "caq"] {
                                                        ui.selectable_value(
                                                            &mut st.cfg.video.aq_mode,
                                                            mode.into(),
                                                            mode,
                                                        );
                                                    }
                                                });
                                            egui::ComboBox::from_id_salt("md3_vid_paq")
                                                .selected_text(&st.cfg.video.pa_paq_mode)
                                                .show_ui(ui, |ui| {
                                                    for mode in ["none", "caq"] {
                                                        ui.selectable_value(
                                                            &mut st.cfg.video.pa_paq_mode,
                                                            mode.into(),
                                                            mode,
                                                        );
                                                    }
                                                });
                                            ui.add(
                                                egui::DragValue::new(&mut st.cfg.video.pa_taq_mode)
                                                    .range(0..=2)
                                                    .prefix("TAQ "),
                                            );
                                        });
                                        ui.end_row();

                                        ui.label("High motion boost:");
                                        widgets::md_switch(
                                            ui,
                                            t,
                                            &mut st.cfg.video.high_motion_boost,
                                            !locked,
                                        );
                                        ui.end_row();

                                        let is_cqp =
                                            st.cfg.video.rate_control.eq_ignore_ascii_case("cqp");
                                        ui.label("Preencode / Preanalysis:");
                                        ui.horizontal(|ui| {
                                            widgets::md_switch(
                                                ui,
                                                t,
                                                &mut st.cfg.video.preencode,
                                                !locked && !is_cqp,
                                            )
                                            .on_disabled_hover_text(
                                                "Preencode requires VBR or CBR rate control",
                                            );
                                            widgets::md_switch(
                                                ui,
                                                t,
                                                &mut st.cfg.video.preanalysis,
                                                !locked && !is_cqp,
                                            )
                                            .on_hover_text(
                                                "AMF omits -preanalysis true on direct GPU frames (no hwdownload) to avoid encoder init error 4",
                                            )
                                            .on_disabled_hover_text(
                                                "Preanalysis requires VBR or CBR rate control (and is omitted by AMF on direct GPU frames without hwdownload)",
                                            );
                                        });
                                        ui.end_row();
                                    });
                                // Poll in-flight test encode
                                if let Some(rx) = &ui_state.test_encode_rx {
                                    match rx.try_recv() {
                                        Ok(Ok(res)) => {
                                            ui_state.test_encode_rx = None;
                                            ui_state.test_encode_error = None;
                                            let mb = res.size_bytes as f64 / (1024.0 * 1024.0);
                                            st.push_toast(
                                                format!(
                                                    "Test encode ready: {mb:.2} MB ({:.2} Mbps)",
                                                    res.avg_mbps
                                                ),
                                                ToastKind::Success,
                                            );
                                            ui_state.test_encode_result = Some(res);
                                        }
                                        Ok(Err(e)) => {
                                            ui_state.test_encode_rx = None;
                                            ui_state.test_encode_error = Some(e.clone());
                                            st.push_toast(
                                                format!("Test encode failed: {e}"),
                                                ToastKind::Error,
                                            );
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                            ui_state.test_encode_rx = None;
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                                    }
                                }
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Test encode:");
                                    egui::ComboBox::from_id_salt("test_encode_secs_combo")
                                        .width(64.0)
                                        .selected_text(format!("{}s", st.cfg.ui.test_encode_secs))
                                        .show_ui(ui, |ui| {
                                            for s in [3u32, 5, 10] {
                                                ui.selectable_value(
                                                    &mut st.cfg.ui.test_encode_secs,
                                                    s,
                                                    format!("{s}s"),
                                                );
                                            }
                                        });
                                    let running = ui_state.test_encode_rx.is_some();
                                    let can_run = !locked && !running;
                                    if ui
                                        .add_enabled(
                                            can_run,
                                            egui::Button::new(if running {
                                                "Encoding..."
                                            } else {
                                                "Run Test"
                                            }),
                                        )
                                        .clicked()
                                    {
                                        let cfg = st.cfg.clone();
                                        let secs = st.cfg.ui.test_encode_secs;
                                        let ctx = ui.ctx().clone();
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        ui_state.test_encode_rx = Some(rx);
                                        ui_state.test_encode_error = None;
                                        std::thread::spawn(move || {
                                            let _ =
                                                tx.send(crate::ffmpeg::run_test_encode(&cfg, secs));
                                            ctx.request_repaint();
                                        });
                                    }
                                    if let Some(res) = &ui_state.test_encode_result {
                                        let mb = res.size_bytes as f64 / (1024.0 * 1024.0);
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{mb:.2} MB · {:.2} Mbps · {}s",
                                                res.avg_mbps, res.duration_secs
                                            ))
                                            .size(11.5)
                                            .color(t.on_surface_variant),
                                        );
                                        if widgets::filter_chip(ui, t, "Open Clip", false).clicked()
                                        {
                                            st.reveal_in_explorer(&res.path);
                                        }
                                    }
                                    if let Some(err) = &ui_state.test_encode_error {
                                        ui.colored_label(t.error, err);
                                    }
                                });
                                let _ = qp_max;
                            });
                    });
                },
            );

            ui.add_space(10.0);

            // 3A. Audio Input (Microphone)
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::AudioInput,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Audio Input (Microphone)")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!locked, egui::Button::new("Reset"))
                                .clicked()
                            {
                                ui_state.capturing_hotkey = None;
                                reset_audio_input(st);
                            }
                        });
                    });
                    ui.add_space(8.0);
                    egui::Grid::new("md3_aud_in_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Microphone (WASAPI):");
                            ui.horizontal(|ui| {
                                ui.add_enabled_ui(!locked, |ui| {
                                    let trimmed_mic = st.cfg.audio.device.trim();
                                    let is_none_mic = trimmed_mic.is_empty()
                                        || trimmed_mic.eq_ignore_ascii_case("(none)");
                                    let is_default_mic = trimmed_mic
                                        .eq_ignore_ascii_case("default")
                                        || trimmed_mic.eq_ignore_ascii_case("(windows default)");
                                    let current = if is_none_mic {
                                        "(none)".to_string()
                                    } else if is_default_mic {
                                        "(Windows Default)".to_string()
                                    } else {
                                        trimmed_mic.to_string()
                                    };
                                    let prev_mic = st.cfg.audio.device.clone();
                                    egui::ComboBox::from_id_salt("md3_mic_picker")
                                        .selected_text(current)
                                        .show_ui(ui, |ui| {
                                            if ui.selectable_label(is_none_mic, "(none)").clicked()
                                            {
                                                st.cfg.audio.device.clear();
                                            }
                                            if ui
                                                .selectable_label(
                                                    is_default_mic,
                                                    "(Windows Default)",
                                                )
                                                .clicked()
                                            {
                                                st.cfg.audio.device = "default".to_string();
                                            }
                                            for dev in &st.audio_devices {
                                                ui.selectable_value(
                                                    &mut st.cfg.audio.device,
                                                    dev.clone(),
                                                    dev,
                                                );
                                            }
                                        });
                                    if st.cfg.audio.device != prev_mic {
                                        st.poll_ptt_step();
                                    }
                                    if ui
                                        .add_enabled(
                                            st.devices_rx.is_none(),
                                            egui::Button::new("Refresh"),
                                        )
                                        .clicked()
                                    {
                                        st.refresh_audio_devices_async();
                                    }
                                });
                                let mic_check_active = st.mic_check_rx.is_some();
                                let has_mic = crate::session::has_mic_configured(&st.cfg);
                                if mic_check_active {
                                    if widgets::pill_button(
                                        ui,
                                        t,
                                        "Stop Check",
                                        Some(t.error),
                                        true,
                                    )
                                    .clicked()
                                    {
                                        st.cancel_mic_check();
                                    }
                                } else {
                                    let can_check = !locked && has_mic;
                                    let r = widgets::pill_button(
                                        ui,
                                        t,
                                        "5s Mic Check",
                                        Some(t.tertiary),
                                        can_check,
                                    );
                                    let r = if !has_mic {
                                        r.on_hover_text("Configure a microphone above first")
                                    } else if locked {
                                        r.on_hover_text("Stop the active capture session first")
                                    } else {
                                        r.on_hover_text(
                                            "Record 5s through your mic DSP chain and play it back",
                                        )
                                    };
                                    if r.clicked() {
                                        st.start_mic_check();
                                    }
                                }
                            });
                            ui.end_row();

                            if let Some(stage) = st.mic_check_stage {
                                ui.label("Self-test status:");
                                let lbl = match stage {
                                    crate::gui::MicCheckStage::Recording => {
                                        "Recording 5s mic check..."
                                    }
                                    crate::gui::MicCheckStage::Playing => {
                                        "Playing back mic check..."
                                    }
                                };
                                ui.label(egui::RichText::new(lbl).color(t.tertiary));
                                ui.end_row();
                            }

                            ui.label("Mute mic:");
                            let has_mic = crate::session::has_mic_configured(&st.cfg);
                            let ptt_owns_mute = st.ptt_owns_mute();
                            let mute_resp = widgets::md_switch(
                                ui,
                                t,
                                &mut st.cfg.audio.mic_muted,
                                has_mic && !ptt_owns_mute,
                            );
                            let mute_resp = if !has_mic {
                                mute_resp.on_hover_text("Configure a microphone above first")
                            } else if ptt_owns_mute {
                                mute_resp
                                    .on_hover_text("Controlled by Push-to-Talk / Push-to-Mute")
                            } else {
                                mute_resp
                            };
                            if mute_resp.changed() {
                                st.set_mic_muted(st.cfg.audio.mic_muted);
                            }
                            ui.end_row();

                            ui.label("Mic key mode:");
                            ui.horizontal_wrapped(|ui| {
                                for (mode, lbl) in [
                                    (MicKeyMode::Toggle, "Toggle"),
                                    (MicKeyMode::PushToTalk, "Push-to-Talk"),
                                    (MicKeyMode::PushToMute, "Push-to-Mute"),
                                ] {
                                    if widgets::filter_chip(
                                        ui,
                                        t,
                                        lbl,
                                        st.cfg.audio.mic_key_mode == mode,
                                    )
                                    .clicked()
                                    {
                                        st.cfg.audio.mic_key_mode = mode;
                                        if mode == MicKeyMode::Toggle {
                                            ui_state.capturing_hotkey = None;
                                        }
                                        st.poll_ptt_step();
                                    }
                                }
                            });
                            ui.end_row();

                            if st.cfg.audio.mic_key_mode != MicKeyMode::Toggle {
                                ui.label("PTT / PTM hold key:");
                                if hold_key_capture_widget(
                                    ui,
                                    t,
                                    6,
                                    &mut ui_state.capturing_hotkey,
                                    &mut st.cfg.hotkeys.ptt,
                                ) {
                                    st.poll_ptt_step();
                                }
                                ui.end_row();

                                ui.label("PTT release delay (ms):");
                                ui.add(
                                    egui::Slider::new(
                                        &mut st.cfg.audio.ptt_release_delay_ms,
                                        0..=2000,
                                    )
                                    .suffix(" ms"),
                                );
                                ui.end_row();
                            }

                            ui.label("Mic gain (dB):");
                            if ui
                                .add(egui::Slider::new(
                                    &mut st.cfg.audio.mic_gain_db,
                                    -20.0..=20.0,
                                ))
                                .changed()
                            {
                                st.set_mic_gain_db(st.cfg.audio.mic_gain_db);
                            }
                            ui.end_row();

                            ui.label("Mono downmix:");
                            widgets::md_switch(ui, t, &mut st.cfg.audio.mic_mono, !locked);
                            ui.end_row();

                            ui.label("Echo cancellation (AEC):");
                            ui.horizontal(|ui| {
                                widgets::md_switch(
                                    ui,
                                    t,
                                    &mut st.cfg.audio.mic_aec,
                                    !locked && st.cfg.audio.desktop_loopback,
                                );
                                if !st.cfg.audio.desktop_loopback {
                                    ui.label(
                                        egui::RichText::new("(requires Desktop loopback)")
                                            .size(11.5)
                                            .color(t.on_surface_variant),
                                    );
                                }
                            });
                            ui.end_row();

                            ui.label("Mic noise suppression:");
                            widgets::md_switch(ui, t, &mut st.cfg.audio.mic_denoise, !locked);
                            ui.end_row();

                            ui.label("Mic speaker gate:");
                            widgets::md_switch(ui, t, &mut st.cfg.audio.mic_speaker_gate, !locked);
                            ui.end_row();

                            ui.label("Mic noise gate (dB):");
                            if ui
                                .add(
                                    egui::Slider::new(&mut st.cfg.audio.mic_gate_db, -80.0..=-20.0)
                                        .suffix(" dB"),
                                )
                                .changed()
                            {
                                st.set_mic_gate_db(st.cfg.audio.mic_gate_db);
                            }
                            ui.end_row();
                        });
                },
            );

            ui.add_space(10.0);

            // 3B. Audio Output (Desktop Loopback)
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::AudioOutput,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Audio Output (Desktop Loopback)")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!locked, egui::Button::new("Reset"))
                                .clicked()
                            {
                                reset_audio_output(st);
                            }
                        });
                    });
                    ui.add_space(8.0);
                    egui::Grid::new("md3_aud_out_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Desktop loopback (WASAPI):");
                            if widgets::md_switch(
                                ui,
                                t,
                                &mut st.cfg.audio.desktop_loopback,
                                !locked,
                            )
                            .changed()
                                && !st.cfg.audio.desktop_loopback
                            {
                                st.cfg.audio.mic_aec = false;
                            }
                            ui.end_row();

                            ui.label("Desktop capture mode:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for (mode, lbl) in [
                                        (
                                            crate::config::DesktopAudioMode::AllDesktop,
                                            "All Desktop",
                                        ),
                                        (
                                            crate::config::DesktopAudioMode::IncludeProcess,
                                            "Single App Only",
                                        ),
                                        (
                                            crate::config::DesktopAudioMode::ExcludeProcess,
                                            "Exclude App",
                                        ),
                                    ] {
                                        if widgets::filter_chip(
                                            ui,
                                            t,
                                            lbl,
                                            st.cfg.audio.desktop_mode == mode,
                                        )
                                        .clicked()
                                        {
                                            st.cfg.audio.desktop_mode = mode;
                                        }
                                    }
                                });
                            });
                            ui.end_row();

                            if st.cfg.audio.desktop_mode
                                != crate::config::DesktopAudioMode::AllDesktop
                            {
                                ui.label("Target app (.exe):");
                                ui.add_enabled_ui(!locked, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut st.cfg.audio.desktop_target_exe,
                                            )
                                            .desired_width(140.0)
                                            .hint_text("e.g. cs2.exe"),
                                        );
                                        let mut exes: Vec<String> = st
                                            .open_windows
                                            .iter()
                                            .map(|w| w.exe.clone())
                                            .collect();
                                        exes.sort_by_key(|s| s.to_ascii_lowercase());
                                        exes.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
                                        egui::ComboBox::from_id_salt("md3_desk_app_picker")
                                            .selected_text("Pick app")
                                            .show_ui(ui, |ui| {
                                                if ui
                                                    .selectable_label(
                                                        st.cfg
                                                            .audio
                                                            .desktop_target_exe
                                                            .trim()
                                                            .eq_ignore_ascii_case("@rule"),
                                                        "@rule (Active Game)",
                                                    )
                                                    .clicked()
                                                {
                                                    st.cfg.audio.desktop_target_exe =
                                                        "@rule".to_string();
                                                }
                                                if ui
                                                    .selectable_label(
                                                        st.cfg
                                                            .audio
                                                            .desktop_target_exe
                                                            .trim()
                                                            .eq_ignore_ascii_case("@window"),
                                                        "@window (Capture Target)",
                                                    )
                                                    .clicked()
                                                {
                                                    st.cfg.audio.desktop_target_exe =
                                                        "@window".to_string();
                                                }
                                                if !exes.is_empty() {
                                                    ui.separator();
                                                }
                                                for exe in exes {
                                                    if ui
                                                        .selectable_label(
                                                            st.cfg
                                                                .audio
                                                                .desktop_target_exe
                                                                .trim()
                                                                .eq_ignore_ascii_case(&exe),
                                                            &exe,
                                                        )
                                                        .clicked()
                                                    {
                                                        st.cfg.audio.desktop_target_exe = exe;
                                                    }
                                                }
                                            });
                                        if ui.button("Refresh").clicked() {
                                            st.open_windows = windows_enum::list_visible_windows();
                                        }
                                    });
                                });
                                ui.end_row();

                                if !crate::audio::is_process_loopback_supported() {
                                    ui.label("");
                                    ui.colored_label(
                                        t.warning,
                                        "Requires Windows 10 20348+ / Windows 11 (falls back to All Desktop)",
                                    );
                                    ui.end_row();
                                }
                            } else {
                                ui.label("Desktop playback device:");
                                ui.add_enabled_ui(!locked, |ui| {
                                    ui.horizontal(|ui| {
                                        let trimmed_desk = st.cfg.audio.desktop_device.trim();
                                        let is_default_desk = trimmed_desk.is_empty()
                                            || trimmed_desk.eq_ignore_ascii_case("default")
                                            || trimmed_desk
                                                .eq_ignore_ascii_case("(windows default)");
                                        let current = if is_default_desk {
                                            "(Windows default)".to_string()
                                        } else {
                                            trimmed_desk.to_string()
                                        };
                                        egui::ComboBox::from_id_salt("md3_desk_picker")
                                            .selected_text(current)
                                            .show_ui(ui, |ui| {
                                                if ui
                                                    .selectable_label(
                                                        is_default_desk,
                                                        "(Windows default)",
                                                    )
                                                    .clicked()
                                                {
                                                    st.cfg.audio.desktop_device.clear();
                                                }
                                                for dev in &st.playback_devices {
                                                    ui.selectable_value(
                                                        &mut st.cfg.audio.desktop_device,
                                                        dev.clone(),
                                                        dev,
                                                    );
                                                }
                                            });
                                        if ui
                                            .add_enabled(
                                                st.devices_rx.is_none(),
                                                egui::Button::new("Refresh"),
                                            )
                                            .clicked()
                                        {
                                            st.refresh_audio_devices_async();
                                        }
                                    });
                                });
                                ui.end_row();
                            }

                            ui.label("Desktop gain (dB):");
                            if ui
                                .add(egui::Slider::new(
                                    &mut st.cfg.audio.desktop_gain_db,
                                    -20.0..=20.0,
                                ))
                                .changed()
                            {
                                st.set_desktop_gain_db(st.cfg.audio.desktop_gain_db);
                            }
                            ui.end_row();
                        });
                },
            );

            ui.add_space(10.0);

            // 3C. Audio Mixing & Encoding
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::AudioMixing,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Audio Mixing & Encoding")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!locked, egui::Button::new("Reset"))
                                .clicked()
                            {
                                let def = AudioConfig::default();
                                st.cfg.audio.enabled = def.enabled;
                                st.cfg.audio.separate_tracks = def.separate_tracks;
                                st.cfg.audio.mix_limiter = def.mix_limiter;
                                st.cfg.audio.bitrate = def.bitrate;
                                st.poll_ptt_step();
                            }
                        });
                    });
                    ui.add_space(8.0);
                    egui::Grid::new("md3_aud_mix_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Enable audio:");
                            if widgets::md_switch(ui, t, &mut st.cfg.audio.enabled, !locked)
                                .changed()
                            {
                                st.poll_ptt_step();
                            }
                            ui.end_row();

                            ui.label("Separate MKV tracks:");
                            widgets::md_switch(ui, t, &mut st.cfg.audio.separate_tracks, !locked);
                            ui.end_row();

                            ui.label("Mix soft limiter:");
                            widgets::md_switch(ui, t, &mut st.cfg.audio.mix_limiter, !locked);
                            ui.end_row();

                            ui.label("Audio bitrate:");
                            ui.add_enabled(
                                !locked,
                                egui::TextEdit::singleline(&mut st.cfg.audio.bitrate),
                            );
                            ui.end_row();
                        });
                },
            );

            ui.add_space(10.0);

            // 4. Output & Replay
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::Output,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Output & Replay")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!locked, egui::Button::new("Reset"))
                                .clicked()
                            {
                                st.reset_output_settings();
                            }
                        });
                    });
                    ui.add_space(8.0);
                    egui::Grid::new("md3_out_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Record / Replay dirs:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.output.record_dir)
                                            .desired_width(140.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.output.replay_dir)
                                            .desired_width(140.0),
                                    );
                                });
                            });
                            ui.end_row();

                            ui.label("Clip / Screenshot dirs:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.output.clip_dir)
                                            .desired_width(140.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(
                                            &mut st.cfg.output.screenshot_dir,
                                        )
                                        .desired_width(140.0),
                                    );
                                });
                            });
                            ui.end_row();

                            ui.label("Replay / Segment / Tail (s):");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(
                                            &mut st.cfg.output.replay_buffer_seconds,
                                        )
                                        .range(5..=300),
                                    );
                                    ui.add(
                                        egui::DragValue::new(
                                            &mut st.cfg.output.replay_segment_seconds,
                                        )
                                        .range(1..=30),
                                    );
                                    ui.add(
                                        egui::DragValue::new(&mut st.cfg.output.post_clip_seconds)
                                            .range(0..=30),
                                    );
                                });
                            });
                            ui.end_row();

                            ui.label("App naming:");
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Auto-name");
                                widgets::md_switch(
                                    ui,
                                    t,
                                    &mut st.cfg.output.auto_name_by_app,
                                    true,
                                );
                                ui.add_space(12.0);
                                ui.label("Auto-folder");
                                widgets::md_switch(
                                    ui,
                                    t,
                                    &mut st.cfg.output.auto_folder_by_app,
                                    true,
                                );
                            });
                            ui.end_row();

                            ui.label("Notifications:");
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Audio cues");
                                widgets::md_switch(ui, t, &mut st.cfg.output.audio_cues, true);
                                ui.add_space(12.0);
                                ui.label("Visual toasts");
                                widgets::md_switch(ui, t, &mut st.cfg.output.visual_toast, true);
                            });
                            ui.end_row();

                            ui.label("Startup:");
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Start minimized");
                                widgets::md_switch(ui, t, &mut st.cfg.output.start_minimized, true);
                                ui.add_space(12.0);
                                ui.label("Start with Windows");
                                if widgets::md_switch(
                                    ui,
                                    t,
                                    &mut st.cfg.output.start_with_windows,
                                    true,
                                )
                                .changed()
                                {
                                    st.apply_startup_with_windows(st.cfg.output.start_with_windows);
                                }
                            });
                            ui.end_row();

                            ui.label("Max storage cap (GB, 0=off):");
                            ui.add(
                                egui::DragValue::new(&mut st.cfg.output.max_storage_gb)
                                    .speed(1.0)
                                    .range(0.0..=2000.0),
                            );
                            ui.end_row();

                            ui.label("Low-disk warning (GB, 0=off):");
                            ui.add(
                                egui::DragValue::new(&mut st.cfg.output.low_disk_warning_gb)
                                    .speed(0.5)
                                    .range(0.0..=500.0),
                            );
                            ui.end_row();

                            ui.label("Media player (exe/path):");
                            ui.horizontal_wrapped(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut st.cfg.output.media_player)
                                        .desired_width(220.0)
                                        .hint_text("System default"),
                                );
                                if widgets::filter_chip(
                                    ui,
                                    t,
                                    "Default",
                                    st.cfg.output.media_player.trim().is_empty(),
                                )
                                .clicked()
                                {
                                    st.cfg.output.media_player.clear();
                                }
                                let is_vlc = st
                                    .cfg
                                    .output
                                    .media_player
                                    .to_ascii_lowercase()
                                    .contains("vlc");
                                if widgets::filter_chip(ui, t, "VLC", is_vlc).clicked() {
                                    st.cfg.output.media_player = detect_vlc_path().to_string();
                                }
                                let is_mpv = st
                                    .cfg
                                    .output
                                    .media_player
                                    .to_ascii_lowercase()
                                    .contains("mpv");
                                if widgets::filter_chip(ui, t, "mpv", is_mpv).clicked() {
                                    st.cfg.output.media_player = "mpv".to_string();
                                }
                            });
                            ui.end_row();

                            ui.label("Auto-copy compressed clip:");
                            widgets::md_switch(
                                ui,
                                t,
                                &mut st.cfg.output.auto_copy_compressed,
                                true,
                            );
                            ui.end_row();
                        });
                },
            );

            ui.add_space(10.0);

            // 5. Stream & Hotkeys
            section_card(
                ui,
                t,
                &mut ui_state.settings_jump,
                SettingsSection::StreamHotkeys,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Stream & Hotkeys")
                                .size(15.0)
                                .strong()
                                .color(t.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!locked, egui::Button::new("Reset"))
                                .clicked()
                            {
                                let prev_ptt = std::mem::take(&mut st.cfg.hotkeys.ptt);
                                st.cfg.stream = StreamConfig::default();
                                st.cfg.hotkeys = HotkeysConfig::default();
                                st.cfg.hotkeys.ptt = prev_ptt;
                                ui_state.capturing_hotkey = None;
                            }
                        });
                    });
                    let dups = find_duplicate_hotkeys(&st.cfg.hotkeys);
                    if !dups.is_empty() {
                        ui.add_space(4.0);
                        ui.colored_label(
                            t.warning,
                            format!("Duplicate hotkey binding(s): {}", dups.join(", ")),
                        );
                    }
                    ui.add_space(8.0);
                    ui.add_enabled_ui(!locked, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Stream presets:");
                            for (id, lbl) in [
                                ("twitch_1080p60", "Twitch 1080p60"),
                                ("twitch_720p60", "Twitch 720p60"),
                                ("youtube_1440p60", "YouTube 1440p60"),
                            ] {
                                if widgets::filter_chip(ui, t, lbl, false).clicked() {
                                    st.cfg.apply_stream_preset(id);
                                }
                            }
                        });
                    });
                    ui.add_space(8.0);
                    egui::Grid::new("md3_stm_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Stream codec / RTMP URL:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.stream.codec)
                                            .desired_width(100.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.stream.rtmp_url)
                                            .desired_width(190.0),
                                    );
                                });
                            });
                            ui.end_row();

                            ui.label("Stream bitrate / Max / Buf:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.stream.bitrate)
                                            .desired_width(72.0),
                                    );
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(
                                                &mut st.cfg.stream.max_bitrate,
                                            )
                                            .desired_width(72.0),
                                        )
                                        .changed()
                                    {
                                        st.cfg.stream.bufsize = st.cfg.stream.max_bitrate.clone();
                                    }
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.cfg.stream.bufsize)
                                            .desired_width(72.0),
                                    );
                                });
                            });
                            ui.end_row();

                            ui.label("Stream GOP / Audio:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut st.cfg.stream.gop)
                                            .range(1..=1200),
                                    );
                                    ui.text_edit_singleline(&mut st.cfg.stream.audio_bitrate);
                                });
                            });
                            ui.end_row();

                            ui.label("Stream resolution / FPS:");
                            ui.add_enabled_ui(!locked, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    let res_label =
                                        if st.cfg.stream.output_resolution.trim().is_empty() {
                                            "Native".to_string()
                                        } else {
                                            st.cfg.stream.output_resolution.clone()
                                        };
                                    egui::ComboBox::from_id_salt("md3_stm_res")
                                        .selected_text(res_label)
                                        .show_ui(ui, |ui| {
                                            for (val, lbl) in [
                                                ("", "Native"),
                                                ("2560x1440", "1440p (2560x1440)"),
                                                ("1920x1080", "1080p (1920x1080)"),
                                                ("1664x936", "936p (1664x936)"),
                                                ("1280x720", "720p (1280x720)"),
                                            ] {
                                                if ui
                                                    .selectable_label(
                                                        st.cfg.stream.output_resolution.trim()
                                                            == val,
                                                        lbl,
                                                    )
                                                    .clicked()
                                                {
                                                    st.cfg.stream.output_resolution = val.into();
                                                }
                                            }
                                        });
                                    ui.label("FPS (0=match):");
                                    let prev_fps = st.cfg.stream.output_fps;
                                    if ui
                                        .add(
                                            egui::DragValue::new(&mut st.cfg.stream.output_fps)
                                                .range(0..=120),
                                        )
                                        .changed()
                                    {
                                        let v = st.cfg.stream.output_fps;
                                        if v > 0 && v < 15 {
                                            st.cfg.stream.output_fps =
                                                if prev_fps >= 15 { 0 } else { 15 };
                                        }
                                    }
                                });
                            });
                            ui.end_row();

                            ui.label("Stream key:");
                            ui.add_enabled(
                                !locked,
                                egui::TextEdit::singleline(&mut st.cfg.stream.key).password(true),
                            );
                            ui.end_row();

                            ui.label("Start/Stop hotkey:");
                            hotkey_capture_widget(
                                ui,
                                0,
                                &mut ui_state.capturing_hotkey,
                                &mut st.cfg.hotkeys.start_stop,
                                t.primary,
                            );
                            ui.end_row();

                            ui.label("Save clip hotkey:");
                            hotkey_capture_widget(
                                ui,
                                1,
                                &mut ui_state.capturing_hotkey,
                                &mut st.cfg.hotkeys.save_clip,
                                t.primary,
                            );
                            ui.end_row();

                            ui.label("Screenshot hotkey:");
                            hotkey_capture_widget(
                                ui,
                                2,
                                &mut ui_state.capturing_hotkey,
                                &mut st.cfg.hotkeys.screenshot,
                                t.primary,
                            );
                            ui.end_row();

                            ui.label("Bookmark hotkey:");
                            hotkey_capture_widget(
                                ui,
                                3,
                                &mut ui_state.capturing_hotkey,
                                &mut st.cfg.hotkeys.bookmark,
                                t.primary,
                            );
                            ui.end_row();

                            ui.label("Mute mic hotkey:");
                            hotkey_capture_widget(
                                ui,
                                4,
                                &mut ui_state.capturing_hotkey,
                                &mut st.cfg.hotkeys.mute_mic,
                                t.primary,
                            );
                            ui.end_row();

                            ui.label("Toggle replay hotkey:");
                            hotkey_capture_widget(
                                ui,
                                5,
                                &mut ui_state.capturing_hotkey,
                                &mut st.cfg.hotkeys.toggle_replay,
                                t.primary,
                            );
                            ui.end_row();
                        });
                },
            );
        });
}

fn reset_audio_input(st: &mut RecState) {
    let def = AudioConfig::default();
    st.cancel_mic_check();
    st.cfg.audio.device = def.device;
    st.cfg.audio.mic_mono = def.mic_mono;
    st.cfg.audio.mic_aec = def.mic_aec && st.cfg.audio.desktop_loopback;
    st.cfg.audio.mic_denoise = def.mic_denoise;
    st.cfg.audio.mic_speaker_gate = def.mic_speaker_gate;
    st.cfg.audio.mic_gate_db = def.mic_gate_db;
    st.cfg.audio.mic_muted = def.mic_muted;
    st.cfg.audio.mic_gain_db = def.mic_gain_db;
    st.cfg.audio.mic_key_mode = def.mic_key_mode;
    st.cfg.audio.ptt_release_delay_ms = def.ptt_release_delay_ms;
    st.cfg.hotkeys.ptt.clear();
    st.ptt_tracker.reset();
    st.pre_ptt_mic_muted = None;
    st.set_mic_muted(def.mic_muted);
    st.set_mic_gain_db(def.mic_gain_db);
    st.set_mic_gate_db(def.mic_gate_db);
}

fn reset_audio_output(st: &mut RecState) {
    let def = AudioConfig::default();
    st.cfg.audio.desktop_loopback = def.desktop_loopback;
    if !st.cfg.audio.desktop_loopback {
        st.cfg.audio.mic_aec = false;
    }
    st.cfg.audio.desktop_device = def.desktop_device;
    st.cfg.audio.desktop_mode = def.desktop_mode;
    st.cfg.audio.desktop_target_exe = def.desktop_target_exe;
    st.cfg.audio.desktop_gain_db = def.desktop_gain_db;
    st.set_desktop_gain_db(def.desktop_gain_db);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_duplicate_hotkeys_case_insensitively() {
        let mut h = HotkeysConfig::default();
        assert!(find_duplicate_hotkeys(&h).is_empty());
        h.mute_mic = "ctrl+shift+r".into();
        let dups = find_duplicate_hotkeys(&h);
        assert_eq!(dups.len(), 1);
    }

    #[test]
    fn detects_duplicate_hotkeys_across_whitespace_order_and_dedups_three_way() {
        let h = HotkeysConfig {
            save_clip: "Shift + Ctrl + R".into(),
            bookmark: "  ctrl+shift+r ".into(),
            ..Default::default()
        };
        let dups = find_duplicate_hotkeys(&h);
        assert_eq!(dups.len(), 1);
    }

    #[test]
    fn detects_duplicate_hotkeys_across_key_aliases() {
        let h1 = HotkeysConfig {
            save_clip: "Control+Shift+R".into(),
            ..Default::default()
        };
        assert_eq!(find_duplicate_hotkeys(&h1).len(), 1);

        let h2 = HotkeysConfig {
            save_clip: "Ctrl+Del".into(),
            bookmark: "Ctrl+Delete".into(),
            ..Default::default()
        };
        assert_eq!(find_duplicate_hotkeys(&h2).len(), 1);
    }

    #[test]
    fn validate_settings_flags_invalid_inputs_and_passes_default() {
        assert!(validate_settings(&Config::default()).is_empty());

        let mut cfg = Config::default();
        cfg.video.rate_control = "vbr_peak".into();
        cfg.video.bitrate = "invalid".into();
        cfg.audio.enabled = true;
        cfg.audio.bitrate = "0k".into();
        cfg.stream.bufsize = "0M".into();
        cfg.stream.output_resolution = "1281x720".into();
        cfg.stream.output_fps = 10;
        cfg.stream.rtmp_url = "srt://bad.example/live".into();
        cfg.output.record_dir = "   ".into();
        cfg.capture.mode = "window".into();
        cfg.capture.window_exe.clear();
        cfg.capture.window_title.clear();
        cfg.hotkeys.save_clip = cfg.hotkeys.start_stop.clone();

        let issues = validate_settings(&cfg);
        assert!(issues.iter().any(|s| s.contains("Video bitrate")));
        assert!(issues.iter().any(|s| s.contains("Audio bitrate")));
        assert!(issues.iter().any(|s| s.contains("Stream bufsize")));
        assert!(issues.iter().any(|s| s.contains("Stream resolution")));
        assert!(issues.iter().any(|s| s.contains("Stream FPS")));
        assert!(issues.iter().any(|s| s.contains("rtmp:// or rtmps://")));
        assert!(issues.iter().any(|s| s.contains("cannot be blank")));
        assert!(issues.iter().any(|s| s.contains("Window capture")));
        assert!(issues.iter().any(|s| s.contains("Duplicate hotkey")));

        let mut ok_rtmps = Config::default();
        ok_rtmps.stream.rtmp_url = "RTMPS://live.twitch.tv/app".into();
        ok_rtmps.stream.output_resolution = "1280x720".into();
        ok_rtmps.stream.output_fps = 30;
        assert!(validate_settings(&ok_rtmps).is_empty());
    }

    #[test]
    fn captured_egui_keys_roundtrip_through_parse_hotkey() {
        for (key, ctrl, shift, alt, expected) in [
            (egui::Key::R, true, true, false, "Ctrl+Shift+R"),
            (egui::Key::F9, false, false, true, "Alt+F9"),
            (egui::Key::Delete, true, false, false, "Ctrl+Delete"),
            (egui::Key::Slash, true, false, true, "Ctrl+Alt+/"),
        ] {
            let name = egui_key_to_hotkey_name(key).expect("key should map");
            let spec = crate::hotkeys::format_hotkey(ctrl, shift, alt, false, name);
            assert_eq!(spec, expected);
            assert!(crate::hotkeys::parse_hotkey(&spec).is_ok());
        }
        let win_spec = crate::hotkeys::format_hotkey(false, false, false, true, "F9");
        assert_eq!(win_spec, "Win+F9");
        assert!(crate::hotkeys::parse_hotkey(&win_spec).is_ok());
    }

    #[test]
    fn hotkey_capture_requires_modifier_for_typing_keys_only() {
        for key in [
            egui::Key::R,
            egui::Key::Num1,
            egui::Key::Space,
            egui::Key::Enter,
            egui::Key::Tab,
            egui::Key::ArrowUp,
            egui::Key::Slash,
        ] {
            assert!(!can_capture_hotkey_combo(key, false, false, false, false));
            assert!(can_capture_hotkey_combo(key, true, false, false, false));
        }
        for key in [
            egui::Key::F1,
            egui::Key::F9,
            egui::Key::F20,
            egui::Key::Insert,
            egui::Key::Delete,
            egui::Key::Home,
            egui::Key::End,
            egui::Key::PageUp,
            egui::Key::PageDown,
        ] {
            assert!(can_capture_hotkey_combo(key, false, false, false, false));
        }
    }

    #[test]
    fn audio_reset_buttons_update_live_idle_monitors() {
        let mut st =
            RecState::make_test_state(std::path::PathBuf::from("rec.toml"), Config::default());
        let def = AudioConfig::default();

        st.cfg.audio.device = "USB Mic".into();
        st.cfg.audio.mic_mono = !def.mic_mono;
        st.cfg.audio.mic_aec = !def.mic_aec;
        st.cfg.audio.mic_denoise = !def.mic_denoise;
        st.cfg.audio.mic_speaker_gate = true;
        st.cfg.audio.mic_muted = !def.mic_muted;
        st.cfg.audio.mic_gain_db = 12.5;
        st.cfg.audio.mic_gate_db = -35.0;
        st.cfg.hotkeys.ptt = "Mouse4".into();
        st.idle_mic_mon = Some(crate::audio::WasapiPipe::for_test(
            st.cfg.audio.mic_muted,
            st.cfg.audio.mic_gain_db,
            st.cfg.audio.mic_gate_db,
        ));

        reset_audio_input(&mut st);
        assert!(st.cfg.hotkeys.ptt.is_empty());
        assert_eq!(st.cfg.audio.mic_muted, def.mic_muted);
        assert_eq!(st.cfg.audio.mic_gain_db, def.mic_gain_db);
        assert_eq!(st.cfg.audio.mic_gate_db, def.mic_gate_db);
        assert!(!st.cfg.audio.mic_speaker_gate);
        let mic_mon = st.idle_mic_mon.as_ref().unwrap();
        assert_eq!(mic_mon.is_muted(), def.mic_muted);
        assert_eq!(mic_mon.gain_db(), def.mic_gain_db);
        assert_eq!(mic_mon.gate_db(), def.mic_gate_db);

        st.cfg.audio.desktop_loopback = !def.desktop_loopback;
        st.cfg.audio.desktop_device = "Headphones".into();
        st.cfg.audio.desktop_gain_db = 9.5;
        st.idle_desktop_mon = Some(crate::audio::WasapiPipe::for_test(
            false,
            st.cfg.audio.desktop_gain_db,
            -80.0,
        ));

        reset_audio_output(&mut st);
        assert_eq!(st.cfg.audio.desktop_loopback, def.desktop_loopback);
        assert_eq!(st.cfg.audio.desktop_device, def.desktop_device);
        assert_eq!(st.cfg.audio.desktop_gain_db, def.desktop_gain_db);
        assert_eq!(
            st.idle_desktop_mon.as_ref().unwrap().gain_db(),
            def.desktop_gain_db
        );
    }

    #[test]
    fn find_duplicate_hotkeys_includes_toggle_replay() {
        let h = HotkeysConfig {
            toggle_replay: "Ctrl+Shift+C".into(), // matches save_clip
            ..Default::default()
        };
        let dups = find_duplicate_hotkeys(&h);
        assert_eq!(dups.len(), 1);
    }

    #[test]
    fn validate_settings_flags_invalid_toggle_replay_hotkey() {
        let mut cfg = Config::default();
        cfg.hotkeys.toggle_replay = "NotARealKeyCombo".into();
        let issues = validate_settings(&cfg);
        assert!(
            issues
                .iter()
                .any(|s| s.contains("Invalid toggle_replay hotkey")),
            "expected toggle_replay validation issue, got: {issues:?}"
        );
    }

    #[test]
    fn video_and_stream_preset_chips_produce_valid_configs() {
        for preset in ["rx9070xt", "high_quality", "balanced", "compact", "stream"] {
            let mut cfg = Config::default();
            cfg.apply_preset(preset);
            let issues = validate_settings(&cfg);
            assert!(
                issues.is_empty(),
                "video preset '{preset}' had issues: {issues:?}"
            );
        }
        for preset in ["twitch_1080p60", "twitch_720p60", "youtube_1440p60"] {
            let mut cfg = Config::default();
            cfg.apply_stream_preset(preset);
            let issues = validate_settings(&cfg);
            assert!(
                issues.is_empty(),
                "stream preset '{preset}' had issues: {issues:?}"
            );
            assert!(
                crate::config::parse_resolution(&cfg.stream.output_resolution).is_some(),
                "stream preset '{preset}' should have valid WxH resolution"
            );
        }
    }

    #[test]
    fn hotkey_capture_widget_manual_edit_supports_done_and_bind() {
        let ctx = egui::Context::default();
        let mut capturing = None;
        let mut value = "Win+PrintScreen".to_string();

        let run_frame = |input: egui::RawInput, f: &mut dyn FnMut(&mut egui::Ui)| {
            let mut out = ctx.run_ui(input, f);
            out.textures_delta.clear();
            out
        };

        // Enter manual edit mode for slot 0 and verify "Done" is rendered.
        let out = run_frame(egui::RawInput::default(), &mut |ui| {
            let edit_id = ui.make_persistent_id(("hk_manual_edit", 0usize));
            ui.data_mut(|d| d.insert_temp(edit_id, true));
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        let find_button_pos = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().find_map(|s| {
                if let egui::epaint::Shape::Text(text) = &s.shape
                    && text.galley.text() == label
                {
                    Some(s.shape.visual_bounding_rect().center())
                } else {
                    None
                }
            })
        };
        let done_pos = find_button_pos(&out, "Done")
            .expect("Done button should be rendered in manual_edit mode");

        // Click "Done" -> manual_edit becomes false, value preserved, capturing remains None.
        let click_at = |pos: egui::Pos2| egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = run_frame(click_at(done_pos), &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert_eq!(capturing, None);
        assert_eq!(value, "Win+PrintScreen");

        // On the next frame, "Done" should no longer be shown (exited manual edit mode).
        let out2 = run_frame(egui::RawInput::default(), &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert!(find_button_pos(&out2, "Done").is_none());

        // Re-enter manual edit mode and click "Bind" -> clears manual_edit and enters capture.
        let out3 = run_frame(egui::RawInput::default(), &mut |ui| {
            let edit_id = ui.make_persistent_id(("hk_manual_edit", 0usize));
            ui.data_mut(|d| d.insert_temp(edit_id, true));
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        let bind_pos = find_button_pos(&out3, "Bind")
            .expect("Bind button should be rendered in manual_edit mode");
        let _ = run_frame(click_at(bind_pos), &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert_eq!(capturing, Some(0));
        let out4 = run_frame(egui::RawInput::default(), &mut |ui| {
            let edit_id = ui.make_persistent_id(("hk_manual_edit", 0usize));
            assert!(!ui.data(|d| d.get_temp::<bool>(edit_id).unwrap_or(false)));
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert!(find_button_pos(&out4, "Done").is_none());
    }

    #[test]
    fn validate_settings_flags_incomplete_profile_rules() {
        let mut cfg = Config::default();
        cfg.capture
            .profile_rules
            .push(crate::config::AutoProfileRule {
                exe: "".into(),
                profile: "cs2".into(),
                auto_replay: true,
            });
        cfg.capture
            .profile_rules
            .push(crate::config::AutoProfileRule {
                exe: "cs2.exe".into(),
                profile: "   ".into(),
                auto_replay: false,
            });
        let issues = validate_settings(&cfg);
        assert!(issues.iter().any(|s| s.contains("Auto-profile rule #1")));
        assert!(issues.iter().any(|s| s.contains("Auto-profile rule #2")));
    }

    #[test]
    fn reset_audio_input_clears_ptt_hotkey() {
        let mut st =
            RecState::make_test_state(std::path::PathBuf::from("rec.toml"), Config::default());
        st.cfg.audio.mic_key_mode = MicKeyMode::PushToTalk;
        st.cfg.hotkeys.ptt = "CapsLock".into();
        reset_audio_input(&mut st);
        assert_eq!(st.cfg.audio.mic_key_mode, MicKeyMode::Toggle);
        assert!(st.cfg.hotkeys.ptt.is_empty());
    }

    #[test]
    fn hold_key_capture_widget_binds_space_and_enter_without_rearming() {
        let ctx = egui::Context::default();
        let t = crate::ui::theme::Tokens::dark_studio();
        let mut capturing = None;
        let mut value = "V".to_string();

        let run_frame = |input: egui::RawInput, f: &mut dyn FnMut(&mut egui::Ui)| {
            let mut out = ctx.run_ui(input, f);
            out.textures_delta.clear();
            out
        };

        // Click the capture button to focus it and enter recording mode.
        let out = run_frame(egui::RawInput::default(), &mut |ui| {
            hold_key_capture_widget(ui, &t, 0, &mut capturing, &mut value);
        });
        let btn_pos = out
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Text(text) = &s.shape
                    && text.galley.text() == "V"
                {
                    Some(s.shape.visual_bounding_rect().center())
                } else {
                    None
                }
            })
            .expect("capture button present");

        let click_input = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(btn_pos),
                egui::Event::PointerButton {
                    pos: btn_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: btn_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = run_frame(click_input, &mut |ui| {
            hold_key_capture_widget(ui, &t, 0, &mut capturing, &mut value);
        });
        assert_eq!(capturing, Some(0));

        // Pressing Space while button is focused must bind Space and stay out of capture mode.
        let space_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = run_frame(space_input, &mut |ui| {
            hold_key_capture_widget(ui, &t, 0, &mut capturing, &mut value);
        });
        assert_eq!(value, "Space");
        assert_eq!(capturing, None);

        // Re-arm and press Enter while focused: must bind Enter and stay out of capture mode.
        capturing = Some(0);
        let enter_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = run_frame(enter_input, &mut |ui| {
            hold_key_capture_widget(ui, &t, 0, &mut capturing, &mut value);
        });
        assert_eq!(value, "Enter");
        assert_eq!(capturing, None);
    }

    #[test]
    fn hotkey_capture_widget_updates_label_immediately_on_esc_and_capture_without_rearming() {
        let ctx = egui::Context::default();
        let mut capturing = None;
        let mut value = "Ctrl+Shift+R".to_string();

        let run_frame = |input: egui::RawInput, f: &mut dyn FnMut(&mut egui::Ui)| {
            let mut out = ctx.run_ui(input, f);
            out.textures_delta.clear();
            out
        };
        let has_label = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().any(|s| {
                matches!(
                    &s.shape,
                    egui::epaint::Shape::Text(text) if text.galley.text() == label
                )
            })
        };
        let find_label_pos = |out: &egui::FullOutput, label: &str| {
            out.shapes.iter().find_map(|s| {
                if let egui::epaint::Shape::Text(text) = &s.shape
                    && text.galley.text() == label
                {
                    Some(s.shape.visual_bounding_rect().center())
                } else {
                    None
                }
            })
        };

        let out = run_frame(egui::RawInput::default(), &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        let btn_pos = find_label_pos(&out, "Ctrl+Shift+R").expect("initial hotkey button");

        // Click to enter capture mode.
        let click_input = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(btn_pos),
                egui::Event::PointerButton {
                    pos: btn_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: btn_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = run_frame(click_input, &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert_eq!(capturing, Some(0));
        let out = run_frame(egui::RawInput::default(), &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert!(has_label(&out, "Press keys... (Esc cancels)"));

        // Press Esc: must exit capture mode and restore label on the SAME frame.
        let esc_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let out = run_frame(esc_input, &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert_eq!(capturing, None);
        assert!(has_label(&out, "Ctrl+Shift+R"));
        assert!(!has_label(&out, "Press keys... (Esc cancels)"));

        // Re-arm and press Ctrl+Space while focused: must capture and update label on the SAME frame.
        capturing = Some(0);
        let ctrl_space_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            }],
            ..Default::default()
        };
        let out = run_frame(ctrl_space_input, &mut |ui| {
            hotkey_capture_widget(ui, 0, &mut capturing, &mut value, egui::Color32::RED);
        });
        assert_eq!(capturing, None);
        assert_eq!(value, "Ctrl+Space");
        assert!(has_label(&out, "Ctrl+Space"));
        assert!(!has_label(&out, "Press keys... (Esc cancels)"));
    }

    #[test]
    fn hotkey_capture_widget_ignores_unmodified_space_and_enter_while_focused() {
        let ctx = egui::Context::default();
        let mut capturing: Option<usize> = Some(0);
        let mut value = "Ctrl+Shift+R".to_string();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(500.0, 120.0));

        let run_frame = |mut input: egui::RawInput,
                         capturing: &mut Option<usize>,
                         value: &mut String,
                         request_focus: bool| {
            input.screen_rect = Some(screen);
            let mut out = ctx.run_ui(input, |ui| {
                let id = ui.next_auto_id();
                hotkey_capture_widget(ui, 0, capturing, value, egui::Color32::RED);
                if request_focus {
                    ui.ctx().memory_mut(|m| m.request_focus(id));
                }
            });
            out.textures_delta.clear();
            out
        };

        // Initial frame to establish widget ID and focus.
        let out = run_frame(egui::RawInput::default(), &mut capturing, &mut value, true);
        let _ = out;

        for key in [egui::Key::Space, egui::Key::Enter] {
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let _ = run_frame(input, &mut capturing, &mut value, false);
            assert_eq!(
                capturing,
                Some(0),
                "unmodified {key:?} must not exit capture mode"
            );
        }
    }

    #[test]
    fn stop_check_button_remains_clickable_when_locked() {
        let dir = std::env::temp_dir().join(format!("rec_stop_check_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut st = RecState::make_test_state(dir.join("rec.toml"), Config::default());
        st.kind = ActiveKind::Recording; // locked = true
        let (_tx, rx) = std::sync::mpsc::channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        st.mic_check_rx = Some(rx);
        st.mic_check_cancel = Some(std::sync::Arc::clone(&cancel));
        let mut ui_state = UiState::default();
        let t = Tokens::dark_studio();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 3200.0));

        let run_settings =
            |st: &mut RecState, ui_state: &mut UiState, mut input: egui::RawInput| {
                input.screen_rect = Some(screen);
                let mut out = ctx.run_ui(input, |ui| {
                    draw(st, ui_state, &t, &ctx, ui);
                });
                out.textures_delta.clear();
                out
            };

        let out = run_settings(&mut st, &mut ui_state, egui::RawInput::default());
        let stop_pos = out
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Text(text) = &s.shape
                    && text.galley.text() == "Stop Check"
                {
                    Some(s.shape.visual_bounding_rect().center())
                } else {
                    None
                }
            })
            .expect("Stop Check button should render");

        let click_input = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(stop_pos),
                egui::Event::PointerButton {
                    pos: stop_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: stop_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = run_settings(&mut st, &mut ui_state, click_input);
        assert!(
            cancel.load(std::sync::atomic::Ordering::SeqCst),
            "Stop Check should cancel mic check even while locked"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_settings_flags_blank_stream_codec_and_ptt_collision() {
        let mut cfg = Config::default();
        cfg.stream.codec = "   ".into();
        let issues = validate_settings(&cfg);
        assert!(
            issues.iter().any(|i| i.contains("Stream codec")),
            "expected blank stream codec issue, got {issues:?}"
        );

        let mut cfg2 = Config::default();
        cfg2.audio.mic_key_mode = MicKeyMode::PushToTalk;
        cfg2.hotkeys.ptt = "F9".into();
        cfg2.hotkeys.start_stop = "F9".into();
        let issues2 = validate_settings(&cfg2);
        assert!(
            issues2.iter().any(|i| i.contains("collides")),
            "expected PTT collision issue, got {issues2:?}"
        );
    }

    #[test]
    fn validate_settings_flags_stream_key_whitespace() {
        let mut cfg = Config::default();
        cfg.stream.key = "live key".into();
        let issues = validate_settings(&cfg);
        assert!(
            issues.iter().any(|i| i.contains("Stream key must not contain whitespace")),
            "expected stream key whitespace issue, got {issues:?}"
        );

        let mut cfg_nl = Config::default();
        cfg_nl.stream.key = "live\nkey".into();
        let issues_nl = validate_settings(&cfg_nl);
        assert!(
            issues_nl.iter().any(|i| i.contains("Stream key must not contain whitespace")),
            "expected stream key newline issue, got {issues_nl:?}"
        );

        let mut cfg_trimmed = Config::default();
        cfg_trimmed.stream.key = "  live_123  ".into();
        let issues_trimmed = validate_settings(&cfg_trimmed);
        assert!(
            !issues_trimmed
                .iter()
                .any(|i| i.contains("Stream key must not contain whitespace")),
            "did not expect issue for padded key, got {issues_trimmed:?}"
        );
    }

    #[test]
    fn reset_audio_input_keeps_aec_off_when_desktop_loopback_disabled() {
        let dir = std::env::temp_dir().join(format!(
            "rec_reset_aec_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("rec.toml");
        let mut st = RecState::make_test_state(cfg_path, Config::default());
        st.cfg.audio.desktop_loopback = false;
        st.cfg.audio.mic_aec = true;

        reset_audio_input(&mut st);
        assert!(!st.cfg.audio.mic_aec);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
