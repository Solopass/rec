use crate::gui::{ActiveKind, RecState};
use crate::ui::state::{LogFilter, ToastKind, UiState};
use crate::ui::theme::Tokens;
use crate::ui::widgets;
use eframe::egui;
use std::time::Instant;

pub fn draw(st: &mut RecState, ui_state: &mut UiState, t: &Tokens, ui: &mut egui::Ui) {
    let now = Instant::now();

    egui::ScrollArea::vertical()
        .id_salt("md3_recorder_scroll")
        .show(ui, |ui| {
            if let Some(err) = st.ffmpeg_error.clone() {
                widgets::card(ui, t, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("FFmpeg Tools Unavailable")
                                .size(14.5)
                                .strong()
                                .color(t.error),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::pill_button(ui, t, "Retry Check", Some(t.error), true)
                                .clicked()
                            {
                                st.recheck_ffmpeg_tools();
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(err).size(12.5).color(t.on_surface));
                });
                ui.add_space(12.0);
            }
            draw_hero_card(st, t, ui);
            ui.add_space(12.0);
            draw_audio_mixer(st, ui_state, t, now, ui);
            ui.add_space(12.0);
            draw_telemetry_row(st, ui_state, t, ui);
            ui.add_space(12.0);
            draw_log_drawer(st, ui_state, t, ui);
        });
}

fn draw_hero_card(st: &mut RecState, t: &Tokens, ui: &mut egui::Ui) {
    widgets::card(ui, t, |ui| {
        ui.horizontal(|ui| {
            let timer = crate::gui::format_elapsed(st.last_stats.out_time_ms);
            ui.monospace(egui::RichText::new(timer).size(30.0).strong().color(
                if st.kind == ActiveKind::Idle {
                    t.on_surface_variant
                } else {
                    t.on_surface
                },
            ));

            ui.add_space(14.0);
            ui.vertical(|ui| {
                let target_desc = if st.cfg.capture.mode.eq_ignore_ascii_case("window") {
                    if !st.cfg.capture.window_exe.is_empty() {
                        format!("Window: {}", st.cfg.capture.window_exe)
                    } else if !st.cfg.capture.window_title.is_empty() {
                        format!("Window title: {}", st.cfg.capture.window_title)
                    } else {
                        "Window capture (not set)".to_string()
                    }
                } else {
                    format!(
                        "Monitor {} ({} fps)",
                        st.cfg.capture.monitor_index, st.cfg.capture.framerate
                    )
                };
                ui.label(
                    egui::RichText::new(target_desc)
                        .size(14.0)
                        .strong()
                        .color(t.on_surface),
                );
                let enc_desc = format!(
                    "{} • {} • Audio {}",
                    st.cfg.video.codec,
                    st.cfg.video.rate_control.to_uppercase(),
                    if st.cfg.audio.enabled { "ON" } else { "OFF" }
                );
                ui.label(
                    egui::RichText::new(enc_desc)
                        .size(12.0)
                        .color(t.on_surface_variant),
                );
            });
        });

        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            let idle = st.kind == ActiveKind::Idle && !st.stopping;

            if st.kind == ActiveKind::Recording {
                if widgets::pill_button(ui, t, "Stop Recording", Some(t.primary), true).clicked() {
                    st.stop_active();
                }
            } else {
                let r = widgets::pill_button(ui, t, "Start Record", Some(t.primary), idle);
                if st.stopping {
                    r.on_hover_text("Stopping previous session...");
                } else if !idle {
                    r.on_hover_text("Stop the active session first");
                } else if r.clicked() {
                    st.start_record();
                }
            }

            if st.kind == ActiveKind::Replay {
                if widgets::pill_button(ui, t, "Stop Replay", Some(t.tertiary), true).clicked() {
                    st.stop_active();
                }
            } else {
                let r = widgets::pill_button(ui, t, "Start Replay", None, idle);
                if st.stopping {
                    r.on_hover_text("Stopping previous session...");
                } else if !idle {
                    r.on_hover_text("Stop the active session first");
                } else if r.clicked() {
                    st.start_replay();
                }
            }

            let session_clip_ready = matches!(st.kind, ActiveKind::Recording | ActiveKind::Replay);
            let clip_busy = st.clip_rx.is_some() || st.pending_clip_at.is_some();
            let can_clip = session_clip_ready && !clip_busy;
            let clip_lbl = if st.clip_rx.is_some() {
                "Saving Clip..."
            } else if st.pending_clip_at.is_some() {
                "Clip Queued..."
            } else {
                "Save Clip"
            };
            let clip_resp = widgets::pill_button(
                ui,
                t,
                clip_lbl,
                if can_clip { Some(t.tertiary) } else { None },
                can_clip,
            );
            if !session_clip_ready {
                clip_resp.on_hover_text("Start Recording or Replay Buffer to save a clip");
            } else if clip_busy {
                clip_resp.on_hover_text("Clip save already in progress");
            } else if clip_resp.clicked() {
                st.queue_clip();
            }

            if st.kind == ActiveKind::Streaming {
                if widgets::pill_button(ui, t, "Stop Stream", Some(t.error), true).clicked() {
                    st.stop_active();
                }
            } else {
                let r = widgets::pill_button(ui, t, "Go Live", None, idle);
                if st.stopping {
                    r.on_hover_text("Stopping previous session...");
                } else if !idle {
                    r.on_hover_text("Stop the active session first");
                } else if r.clicked() {
                    st.start_stream();
                }
            }

            let shot_resp = widgets::pill_button(ui, t, "Screenshot", None, st.shot_rx.is_none());
            if shot_resp.clicked() {
                st.take_screenshot();
            }

            let has_mic = crate::session::has_mic_configured(&st.cfg);
            let ptt_owns_mute = st.ptt_owns_mute();
            let mic_lbl = if st.cfg.audio.mic_muted {
                "Unmute Mic"
            } else {
                "Mute Mic"
            };
            let mic_resp = widgets::pill_button(
                ui,
                t,
                mic_lbl,
                if has_mic && st.cfg.audio.mic_muted {
                    Some(t.warning)
                } else {
                    None
                },
                has_mic && !ptt_owns_mute,
            );
            if !has_mic {
                mic_resp.on_hover_text("Configure a microphone in Settings first");
            } else if ptt_owns_mute {
                mic_resp.on_hover_text("Controlled by Push-to-Talk / Push-to-Mute");
            } else if mic_resp.clicked() {
                st.toggle_mic_mute();
            }
        });
    });
}

fn draw_audio_mixer(
    st: &mut RecState,
    ui_state: &mut UiState,
    t: &Tokens,
    now: Instant,
    ui: &mut egui::Ui,
) {
    widgets::card(ui, t, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Audio Mixer")
                    .size(15.0)
                    .strong()
                    .color(t.on_surface),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let aec_tag = if st.cfg.audio.mic_aec {
                    "AEC ON"
                } else {
                    "AEC OFF"
                };
                ui.label(
                    egui::RichText::new(aec_tag)
                        .size(11.5)
                        .color(t.on_surface_variant),
                );
                if st.ptt_owns_mute() {
                    let ptt_lbl = match st.cfg.audio.mic_key_mode {
                        crate::config::MicKeyMode::PushToTalk => {
                            format!("PTT ({})", st.cfg.hotkeys.ptt.trim())
                        }
                        crate::config::MicKeyMode::PushToMute => {
                            format!("PTM ({})", st.cfg.hotkeys.ptt.trim())
                        }
                        crate::config::MicKeyMode::Toggle => unreachable!(),
                    };
                    ui.add_space(6.0);
                    widgets::status_pill(ui, t, &ptt_lbl, t.primary);
                }
                if st.kind == ActiveKind::Idle
                    && (st.idle_desktop_mon.is_some() || st.idle_mic_mon.is_some())
                {
                    ui.add_space(6.0);
                    widgets::status_pill(ui, t, "LIVE PREVIEW", t.tertiary);
                }
            });
        });
        ui.add_space(8.0);

        // Desktop Audio row
        let desk_db = ui_state.desktop_meter.level_db;
        widgets::audio_meter(
            ui,
            t,
            "Desktop Audio",
            desk_db,
            ui_state.desktop_meter.peak_db,
            ui_state.desktop_meter.is_clipping(now),
            !st.cfg.audio.enabled || !st.cfg.audio.desktop_loopback,
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Desktop Gain")
                    .size(12.0)
                    .color(t.on_surface_variant),
            );
            if ui
                .add(
                    egui::Slider::new(&mut st.cfg.audio.desktop_gain_db, -20.0..=20.0)
                        .suffix(" dB"),
                )
                .changed()
            {
                st.set_desktop_gain_db(st.cfg.audio.desktop_gain_db);
            }
        });

        ui.add_space(8.0);

        // Mic Audio row
        let mic_db = ui_state.mic_meter.level_db;
        let mic_trimmed = st.cfg.audio.device.trim();
        let mic_off = !st.cfg.audio.enabled
            || mic_trimmed.is_empty()
            || mic_trimmed.eq_ignore_ascii_case("(none)")
            || st.cfg.audio.mic_muted;
        widgets::audio_meter(
            ui,
            t,
            "Microphone",
            mic_db,
            ui_state.mic_meter.peak_db,
            ui_state.mic_meter.is_clipping(now),
            mic_off,
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new("Mic Gain")
                    .size(12.0)
                    .color(t.on_surface_variant),
            );
            if ui
                .add(egui::Slider::new(&mut st.cfg.audio.mic_gain_db, -20.0..=20.0).suffix(" dB"))
                .changed()
            {
                st.set_mic_gain_db(st.cfg.audio.mic_gain_db);
            }
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("Mute")
                    .size(12.0)
                    .color(t.on_surface_variant),
            );
            let has_mic = crate::session::has_mic_configured(&st.cfg);
            let ptt_owns_mute = st.ptt_owns_mute();
            let mut muted = st.cfg.audio.mic_muted;
            let mute_resp = widgets::md_switch(ui, t, &mut muted, has_mic && !ptt_owns_mute);
            if !has_mic {
                mute_resp.on_hover_text("Configure a microphone in Settings first");
            } else if ptt_owns_mute {
                mute_resp.on_hover_text("Controlled by Push-to-Talk / Push-to-Mute");
            } else if mute_resp.changed() {
                st.toggle_mic_mute();
            }
        });
    });
}

fn draw_telemetry_row(st: &RecState, ui_state: &UiState, t: &Tokens, ui: &mut egui::Ui) {
    let active = st.kind != ActiveKind::Idle;
    let fps_str = if active && st.last_stats.fps > 0.0 {
        format!("{:.1} fps", st.last_stats.fps)
    } else {
        "—".into()
    };
    let br_str = if active && st.last_stats.bitrate_kbps > 0.0 {
        format!("{:.1} Mbps", st.last_stats.bitrate_kbps / 1000.0)
    } else {
        "—".into()
    };
    let gpu_str = format!(
        "{:.0}% / {:.0}%",
        st.last_telemetry.gpu_3d_pct, st.last_telemetry.gpu_vcn_pct
    );
    let mem_str = format!(
        "{:.2} GB VRAM • {:.1}/{:.0} GB RAM",
        st.last_telemetry.gpu_vram_gb,
        st.last_telemetry.sys_mem_used_gb,
        st.last_telemetry.sys_mem_total_gb
    );
    let cpu_str = format!(
        "Sys {:.0}% • rec {:.0}% ({:.0}M) • FF {:.0}%",
        st.last_telemetry.sys_cpu_pct,
        st.last_telemetry.rec_cpu_pct,
        st.last_telemetry.rec_mem_mb,
        st.last_telemetry.ffmpeg_cpu_pct
    );

    let cols = if ui.available_width() < 640.0 { 2 } else { 4 };
    let show_sparks = st.cfg.ui.show_sparklines;
    let fps_hist = show_sparks.then_some(&ui_state.fps_history);
    let br_hist = show_sparks.then_some(&ui_state.bitrate_history);
    let mem_cpu = format!("{mem_str}\n{cpu_str}");

    let encode_warn = if active {
        let has_drops = st.last_stats.drop_frames > 0;
        let slow_speed = st.last_stats.speed > 0.0 && st.last_stats.speed < 0.95;
        match (has_drops, slow_speed) {
            (true, true) => Some(format!(
                "Dropped: {} • {:.2}x",
                st.last_stats.drop_frames, st.last_stats.speed
            )),
            (true, false) => Some(format!("Dropped: {}", st.last_stats.drop_frames)),
            (false, true) => Some(format!("Speed: {:.2}x", st.last_stats.speed)),
            (false, false) => None,
        }
    } else {
        None
    };
    let audio_warn = active
        .then(|| st.last_telemetry.format_audio_label())
        .flatten();

    if cols == 4 {
        ui.columns(4, |c| {
            kpi_card(
                &mut c[0],
                t,
                "Encode FPS",
                &fps_str,
                encode_warn.as_deref(),
                fps_hist,
                t.tertiary,
            );
            kpi_card(&mut c[1], t, "Bitrate", &br_str, None, br_hist, t.primary);
            kpi_card(
                &mut c[2],
                t,
                "GPU 3D / VCN",
                &gpu_str,
                None,
                None,
                t.tertiary,
            );
            kpi_card(
                &mut c[3],
                t,
                "Memory & CPU",
                &mem_cpu,
                audio_warn.as_deref(),
                None,
                t.on_surface,
            );
        });
    } else {
        ui.columns(2, |c| {
            kpi_card(
                &mut c[0],
                t,
                "Encode FPS",
                &fps_str,
                encode_warn.as_deref(),
                fps_hist,
                t.tertiary,
            );
            kpi_card(&mut c[1], t, "Bitrate", &br_str, None, br_hist, t.primary);
        });
        ui.add_space(8.0);
        ui.columns(2, |c| {
            kpi_card(
                &mut c[0],
                t,
                "GPU 3D / VCN",
                &gpu_str,
                None,
                None,
                t.tertiary,
            );
            kpi_card(
                &mut c[1],
                t,
                "Memory & CPU",
                &mem_cpu,
                audio_warn.as_deref(),
                None,
                t.on_surface,
            );
        });
    }
}

fn kpi_card(
    ui: &mut egui::Ui,
    t: &Tokens,
    title: &str,
    value: &str,
    warning_subtext: Option<&str>,
    history: Option<&std::collections::VecDeque<f32>>,
    accent: egui::Color32,
) {
    widgets::card(ui, t, |ui| {
        ui.set_min_height(92.0);
        ui.label(
            egui::RichText::new(title)
                .size(11.5)
                .color(t.on_surface_variant),
        );
        ui.add_space(2.0);
        ui.monospace(
            egui::RichText::new(value)
                .size(14.5)
                .strong()
                .color(t.on_surface),
        );
        if let Some(sub) = warning_subtext {
            ui.label(
                egui::RichText::new(sub)
                    .size(11.0)
                    .strong()
                    .color(t.warning),
            );
        }
        if let Some(hist) = history {
            ui.add_space(4.0);
            widgets::sparkline(ui, t, hist, accent);
        }
    });
}

fn draw_log_drawer(st: &mut RecState, ui_state: &mut UiState, t: &Tokens, ui: &mut egui::Ui) {
    widgets::card(ui, t, |ui| {
        ui.horizontal_wrapped(|ui| {
            let toggle = if ui_state.log_open {
                "▼ Activity Log"
            } else {
                "▶ Activity Log"
            };
            if ui.button(egui::RichText::new(toggle).strong()).clicked() {
                ui_state.log_open = !ui_state.log_open;
                st.set_ui_layout_prefs(ui_state.nav_expanded, ui_state.log_open);
            }
            ui.label(
                egui::RichText::new(format!("({} entries)", st.logs.len()))
                    .size(12.0)
                    .color(t.on_surface_variant),
            );
            if ui_state.log_open {
                ui.separator();
                for (f, lbl) in [
                    (LogFilter::All, "All"),
                    (LogFilter::Warnings, "Warnings"),
                    (LogFilter::Errors, "Errors"),
                ] {
                    if widgets::filter_chip(ui, t, lbl, ui_state.log_filter == f).clicked() {
                        ui_state.log_filter = f;
                    }
                }
                if widgets::filter_chip(ui, t, "Auto-scroll", ui_state.log_auto_scroll).clicked() {
                    ui_state.log_auto_scroll = !ui_state.log_auto_scroll;
                }
                if widgets::filter_chip(ui, t, "Copy", false).clicked() {
                    let filtered = collect_filtered_log_lines(&st.logs, ui_state.log_filter);
                    if filtered.is_empty() {
                        st.push_toast("No matching log lines to copy", ToastKind::Warning);
                    } else {
                        ui.ctx().copy_text(filtered.join("\n"));
                        st.push_toast(
                            format!("Copied {} log line(s)", filtered.len()),
                            ToastKind::Info,
                        );
                    }
                }
            }
        });

        if ui_state.log_open {
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(180.0)
                .stick_to_bottom(ui_state.log_auto_scroll)
                .show(ui, |ui| {
                    for line in st.logs.iter().rev().take(500).rev() {
                        if log_matches_filter(line, ui_state.log_filter) {
                            let lower = line.to_ascii_lowercase();
                            let color = if log_matches_filter(line, LogFilter::Errors) {
                                t.error
                            } else if is_warning_log(&lower) {
                                t.warning
                            } else {
                                t.on_surface_variant
                            };
                            ui.monospace(egui::RichText::new(line).size(11.5).color(color));
                        }
                    }
                });
        }
    });
}

fn collect_filtered_log_lines(
    logs: &std::collections::VecDeque<String>,
    filter: LogFilter,
) -> Vec<String> {
    logs.iter()
        .rev()
        .take(500)
        .rev()
        .filter(|line| log_matches_filter(line, filter))
        .cloned()
        .collect()
}

fn is_warning_log(lower: &str) -> bool {
    lower.contains("warn")
        || lower.contains("stall")
        || lower.contains("overload")
        || lower.contains("auto-arm paused")
        || lower.contains("low disk")
        || lower.contains("skipped auto-profile")
        || lower.contains("skipped invalid auto-profile")
        || lower.contains("falling back to all desktop")
}

fn log_matches_filter(line: &str, filter: LogFilter) -> bool {
    let lower = line.to_ascii_lowercase();
    match filter {
        LogFilter::All => true,
        LogFilter::Warnings => {
            is_warning_log(&lower) || log_matches_filter(line, LogFilter::Errors)
        }
        LogFilter::Errors => {
            !lower.contains("auto-arm paused")
                && (lower.contains("error")
                    || lower
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|w| matches!(w, "fail" | "failed" | "failure"))
                    || (lower.contains("exited")
                        && !lower.contains("watched game exited")
                        && !lower.contains("matched game exited")
                        && !lower.contains("cleanly")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_matches_filter_excludes_matched_game_exited_from_errors() {
        assert!(!log_matches_filter(
            "Matched game exited — restored previous profile",
            LogFilter::Errors
        ));
        assert!(!log_matches_filter(
            "Matched game exited — stopping auto-armed replay buffer",
            LogFilter::Errors
        ));
        assert!(log_matches_filter(
            "FFmpeg exited (exit code: 1)",
            LogFilter::Errors
        ));
        assert!(!log_matches_filter(
            "Auto-arm paused after 3 fast FFmpeg failures",
            LogFilter::Errors
        ));
        assert!(log_matches_filter(
            "Auto-arm paused after 3 fast FFmpeg failures",
            LogFilter::Warnings
        ));
        assert!(log_matches_filter(
            "Clip save failed: disk full",
            LogFilter::Errors
        ));
        assert!(log_matches_filter(
            "FFmpeg failure: encoder unavailable",
            LogFilter::Errors
        ));
        assert!(!log_matches_filter(
            "Auto-arm paused after 3 failed FFmpeg starts",
            LogFilter::Errors
        ));
        assert!(log_matches_filter(
            "Auto-arm paused after 3 failed FFmpeg starts",
            LogFilter::Warnings
        ));
        assert!(!log_matches_filter(
            "Low disk space on D:\\recordings: 2.0 GB free (threshold 5.0 GB)",
            LogFilter::Errors
        ));
        assert!(log_matches_filter(
            "Low disk space on D:\\recordings: 2.0 GB free (threshold 5.0 GB)",
            LogFilter::Warnings
        ));
        assert!(log_matches_filter(
            "Skipped auto-profile switch: unsaved settings",
            LogFilter::Warnings
        ));
        assert!(log_matches_filter(
            "Per-app WASAPI loopback requires Windows 10 20348+ / Windows 11 — falling back to All Desktop",
            LogFilter::Warnings
        ));
    }

    #[test]
    fn draw_audio_mixer_disables_mute_without_mic_and_toggles_when_configured() {
        let ctx = egui::Context::default();
        let t = Tokens::dark_studio();
        let mut st = RecState::make_test_state(
            std::path::PathBuf::from("rec.toml"),
            crate::config::Config::default(),
        );
        st.cfg.audio.enabled = true;
        st.cfg.audio.device.clear();
        st.cfg.audio.mic_muted = false;
        let mut ui_state = UiState::default();
        let now = std::time::Instant::now();

        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let run_mixer = |st: &mut RecState, ui_state: &mut UiState, mut input: egui::RawInput| {
            input.screen_rect = Some(screen);
            let mut out = ctx.run_ui(input, |ui| {
                draw_audio_mixer(st, ui_state, &t, now, ui);
            });
            out.textures_delta.clear();
            out
        };

        let find_switch_pos = |out: &egui::FullOutput| {
            out.shapes
                .iter()
                .find_map(|s| {
                    if let egui::epaint::Shape::Rect(r) = &s.shape
                        && (r.rect.width() - 46.0).abs() < 0.5
                        && (r.rect.height() - 26.0).abs() < 0.5
                    {
                        Some(r.rect.center())
                    } else {
                        None
                    }
                })
                .expect("Mute switch should render")
        };
        let click_at = |st: &mut RecState, ui_state: &mut UiState, pos: egui::Pos2| {
            for pressed in [true, false] {
                let input = egui::RawInput {
                    events: vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                };
                let _ = run_mixer(st, ui_state, input);
            }
        };

        let out = run_mixer(&mut st, &mut ui_state, egui::RawInput::default());
        let switch_pos = find_switch_pos(&out);

        // Without configured mic, switch is disabled and does not mutate mic_muted.
        click_at(&mut st, &mut ui_state, switch_pos);
        assert!(!st.cfg.audio.mic_muted);
        assert!(st.hud_flash.is_none());

        // With configured mic, switch routes through toggle_mic_mute().
        st.cfg.audio.device = "USB Mic".into();
        let out_enabled = run_mixer(&mut st, &mut ui_state, egui::RawInput::default());
        let switch_pos_enabled = find_switch_pos(&out_enabled);
        click_at(&mut st, &mut ui_state, switch_pos_enabled);
        assert!(st.cfg.audio.mic_muted);
        assert_eq!(
            st.hud_flash.as_ref().map(|(s, _)| s.as_str()),
            Some("MIC MUTED")
        );
    }

    #[test]
    fn log_copy_warns_when_no_lines_match_filter() {
        let mut st = RecState::make_test_state(
            std::path::PathBuf::from("rec.toml"),
            crate::config::Config::default(),
        );
        st.logs.push_back("Recording started".into());
        st.logs.push_back("Saved clip.mkv".into());
        assert!(collect_filtered_log_lines(&st.logs, LogFilter::Errors).is_empty());

        let ctx = egui::Context::default();
        let t = Tokens::dark_studio();
        let mut ui_state = UiState {
            log_filter: LogFilter::Errors,
            log_open: true,
            ..Default::default()
        };
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let run_drawer = |st: &mut RecState, ui_state: &mut UiState, mut input: egui::RawInput| {
            input.screen_rect = Some(screen);
            let mut out = ctx.run_ui(input, |ui| {
                draw_log_drawer(st, ui_state, &t, ui);
            });
            out.textures_delta.clear();
            out
        };

        let out = run_drawer(&mut st, &mut ui_state, egui::RawInput::default());
        let copy_pos = out
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Text(text) = &s.shape
                    && text.galley.text() == "Copy"
                {
                    Some(s.shape.visual_bounding_rect().center())
                } else {
                    None
                }
            })
            .expect("Copy chip should render");

        for pressed in [true, false] {
            let _ = run_drawer(
                &mut st,
                &mut ui_state,
                egui::RawInput {
                    events: vec![
                        egui::Event::PointerMoved(copy_pos),
                        egui::Event::PointerButton {
                            pos: copy_pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
            );
        }
        assert!(st.pending_toasts.iter().any(|toast| {
            toast.kind == crate::ui::state::ToastKind::Warning
                && toast.message == "No matching log lines to copy"
        }));
    }

    #[test]
    fn overload_logs_match_warnings_filter_and_not_errors_filter() {
        let msg = "[20:00:00] Encoder overload — 15 dropped frames";
        assert!(log_matches_filter(msg, LogFilter::Warnings));
        assert!(!log_matches_filter(msg, LogFilter::Errors));
    }

    #[test]
    fn skipped_invalid_auto_profile_matches_warnings_filter_and_not_errors_filter() {
        let msg = "Skipped invalid auto-profile 'broken'";
        assert!(log_matches_filter(msg, LogFilter::Warnings));
        assert!(!log_matches_filter(msg, LogFilter::Errors));
    }
}
