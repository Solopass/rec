use crate::compress::{
    AnimatedFormat, AudioExportOptions, AudioTrackSelect, ExportAspect, ExportOptions,
};
use crate::gui::{MediaFile, RecState};
use crate::ui::state::{LibraryFilter, LibrarySort, Tab, ToastKind, UiState};
use crate::ui::theme::Tokens;
use crate::ui::widgets;
use chrono::{DateTime, Local};
use eframe::egui;
use std::cmp::Ordering;

pub fn filter_and_sort_indices(
    files: &[MediaFile],
    search: &str,
    filter: LibraryFilter,
    sort: LibrarySort,
) -> Vec<usize> {
    let q = search.trim().to_ascii_lowercase();
    let mut out: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            let kind_ok = match filter {
                LibraryFilter::All => true,
                LibraryFilter::Pinned => m.pinned,
                LibraryFilter::Recordings => m.kind == "Recording",
                LibraryFilter::Clips => m.kind == "Clip",
                LibraryFilter::Screenshots => m.kind == "Screenshot",
            };
            let q_ok = q.is_empty() || m.name.to_ascii_lowercase().contains(&q);
            kind_ok && q_ok
        })
        .map(|(i, _)| i)
        .collect();

    out.sort_by(|&ia, &ib| {
        let a = &files[ia];
        let b = &files[ib];
        match sort {
            LibrarySort::Newest => b.modified.cmp(&a.modified),
            LibrarySort::Size => b.size_mb.partial_cmp(&a.size_mb).unwrap_or(Ordering::Equal),
            LibrarySort::Name => a
                .name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase()),
        }
    });
    out
}

#[cfg(test)]
pub fn filter_and_sort(
    files: &[MediaFile],
    search: &str,
    filter: LibraryFilter,
    sort: LibrarySort,
) -> Vec<MediaFile> {
    filter_and_sort_indices(files, search, filter, sort)
        .into_iter()
        .map(|i| files[i].clone())
        .collect()
}

pub fn draw(st: &mut RecState, ui_state: &mut UiState, t: &Tokens, ui: &mut egui::Ui) {
    widgets::card(ui, t, |ui| {
        ui.horizontal_wrapped(|ui| {
            if widgets::filter_chip(ui, t, "Refresh", false).clicked() {
                st.clear_meta_probe_cache();
                ui_state.clear_failed_thumbnails();
                st.refresh_library();
                ui_state.delete_confirm = None;
                ui_state.bulk_delete_confirm = false;
            }
            if widgets::filter_chip(ui, t, "Recordings Dir", false).clicked() {
                st.open_recordings_folder();
            }
            if widgets::filter_chip(ui, t, "Clips Dir", false).clicked() {
                st.open_clips_folder();
            }
            if widgets::filter_chip(ui, t, "Shots Dir", false).clicked() {
                st.open_screenshots_folder();
            }

            ui.separator();
            ui.label(egui::RichText::new("Search:").color(t.on_surface_variant));
            let search_resp = ui.add(
                egui::TextEdit::singleline(&mut ui_state.library_search)
                    .desired_width(180.0)
                    .hint_text("Filter filename..."),
            );
            if ui_state.focus_library_search {
                search_resp.request_focus();
                ui_state.focus_library_search = false;
            }
            if !ui_state.library_search.is_empty()
                && widgets::filter_chip(ui, t, "Clear", false).clicked()
            {
                ui_state.library_search.clear();
            }
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            for (f, lbl) in [
                (LibraryFilter::All, "All"),
                (LibraryFilter::Pinned, "Pinned"),
                (LibraryFilter::Recordings, "Recordings"),
                (LibraryFilter::Clips, "Clips"),
                (LibraryFilter::Screenshots, "Screenshots"),
            ] {
                if widgets::filter_chip(ui, t, lbl, ui_state.library_filter == f).clicked() {
                    ui_state.library_filter = f;
                }
            }
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Sort:").color(t.on_surface_variant));
            for (s, lbl) in [
                (LibrarySort::Newest, "Newest"),
                (LibrarySort::Size, "Size"),
                (LibrarySort::Name, "Name"),
            ] {
                if widgets::filter_chip(ui, t, lbl, ui_state.library_sort == s).clicked() {
                    ui_state.library_sort = s;
                }
            }
            ui.separator();
            ui.label(egui::RichText::new("Audio track:").color(t.on_surface_variant));
            for (sel, lbl) in [
                (AudioTrackSelect::All, "All Tracks"),
                (AudioTrackSelect::DesktopOnly, "Desktop Only"),
                (AudioTrackSelect::MicOnly, "Mic Only"),
            ] {
                if widgets::filter_chip(ui, t, lbl, ui_state.audio_track_select == sel).clicked()
                    && ui_state.audio_track_select != sel
                {
                    ui_state.audio_track_select = sel;
                    if let Some(target) = ui_state.trim_target.clone() {
                        ui_state.trim_waveform.clear();
                        st.request_trim_waveform(target, sel);
                    }
                }
            }
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Export audio:").color(t.on_surface_variant));
            draw_audio_export_controls(ui, t, ui_state);
        });
    });

    if st.job_rx.is_some() || !st.job_queue.is_empty() {
        ui.add_space(10.0);
        let raw_frac = st
            .job_progress
            .as_ref()
            .map(|p| f32::from_bits(p.load(std::sync::atomic::Ordering::Relaxed)))
            .unwrap_or(0.0);
        let frac = if raw_frac.is_finite() {
            raw_frac.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let label = if st.job_label.is_empty() {
            "Processing media...".to_string()
        } else {
            st.job_label.clone()
        };
        let queue_len = st.job_queue.len();
        if queue_len == 0 {
            ui_state.queue_expanded = false;
        }
        widgets::card(ui, t, |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if st.job_rx.is_some()
                        && widgets::pill_button(ui, t, "Cancel", Some(t.error), true).clicked()
                    {
                        st.cancel_media_job();
                    }
                    if queue_len > 0 && widgets::filter_chip(ui, t, "Clear Queue", false).clicked()
                    {
                        st.clear_media_queue();
                        ui_state.queue_expanded = false;
                    }
                    if queue_len > 0 {
                        let q_lbl = format!("Queue: {queue_len} pending");
                        if widgets::filter_chip(ui, t, &q_lbl, ui_state.queue_expanded).clicked() {
                            ui_state.queue_expanded = !ui_state.queue_expanded;
                        }
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&label).strong().color(t.on_surface),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&label);
                    });
                });
            });
            if st.job_rx.is_some() {
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_width(ui.available_width())
                        .text(format!("{:.0}%", frac * 100.0)),
                );
            }
            if ui_state.queue_expanded && !st.job_queue.is_empty() {
                ui.add_space(6.0);
                let labels: Vec<String> = st.job_queue.iter().map(|j| j.label()).collect();
                let mut remove_idx = None;
                for (idx, q_label) in labels.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{}. {q_label}", idx + 1))
                                .size(12.0)
                                .color(t.on_surface_variant),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Remove").clicked() {
                                remove_idx = Some(idx);
                            }
                        });
                    });
                }
                if let Some(idx) = remove_idx {
                    st.remove_queued_job(idx);
                }
            }
        });
    }

    if ui_state.last_pruned_library_rev != st.library_rev {
        ui_state.last_pruned_library_rev = st.library_rev;
        prune_stale_library_targets(st, ui_state);
    }

    // Prune stale selections (deleted/renamed/active files) before rendering the selection bar.
    ui_state.selected_media.retain(|sel| {
        st.media_files
            .iter()
            .any(|m| &m.path == sel && st.active_output_canon.as_ref() != Some(&m.canon_path))
    });
    if ui_state.selected_media.is_empty() {
        ui_state.bulk_delete_confirm = false;
    } else {
        ui.add_space(10.0);
        draw_selection_montage_bar(st, ui_state, t, ui);
    }

    if let Some(target) = ui_state.trim_target.clone() {
        if ui_state
            .trim_preview_pending
            .as_ref()
            .is_some_and(|(p, _, _, _)| p != &target)
        {
            ui_state.trim_preview_pending = None;
        }
        if ui_state
            .trim_preview_tex
            .as_ref()
            .is_some_and(|(p, _, _, _)| p != &target)
        {
            ui_state.trim_preview_tex = None;
        }
        ui.add_space(10.0);
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("clip");
        let max_dur = sanitized_trim_max_dur(ui_state.trim_duration);
        widgets::card(ui, t, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(format!("Trim {name}"))
                        .strong()
                        .color(t.on_surface),
                );
                if let Some(dur) = ui_state.trim_duration {
                    ui.label(
                        egui::RichText::new(format!("Duration {}", widgets::format_trim_time(dur)))
                            .size(12.0)
                            .color(t.on_surface_variant),
                    );
                }
                if let Some(tracks) = ui_state.trim_audio_streams {
                    let label = if tracks == 1 {
                        "1 audio track".to_string()
                    } else {
                        format!("{tracks} audio tracks")
                    };
                    ui.label(
                        egui::RichText::new(label)
                            .size(12.0)
                            .color(t.on_surface_variant),
                    );
                }
            });

            let prev_start = ui_state.trim_start;
            let prev_end = ui_state.trim_end;
            let mut explicit_scrub: Option<(f64, &'static str)> = None;

            if let Some(dur) = ui_state.trim_duration {
                ui.add_space(6.0);
                let bar = widgets::trim_range_bar(
                    ui,
                    t,
                    &mut ui_state.trim_start,
                    &mut ui_state.trim_end,
                    dur,
                    &ui_state.trim_bookmarks,
                    ui_state.trim_selected_bookmark,
                    &ui_state.trim_waveform,
                );
                if bar.end_changed {
                    ui_state.trim_end_edited = true;
                }
                if let Some(idx) = bar.clicked_bookmark {
                    select_trim_bookmark(ui_state, idx);
                    if let Some(bm) = ui_state.trim_bookmarks.get(idx) {
                        explicit_scrub = Some((bm.time_s, "Bookmark"));
                    }
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                // Left: 160x90 debounced scrub preview + timestamp badge
                ui.vertical(|ui| {
                    let (preview_rect, _) =
                        ui.allocate_exact_size(egui::vec2(160.0, 90.0), egui::Sense::hover());
                    if ui.is_rect_visible(preview_rect) {
                        if let Some((p, sec, lbl, tex)) = &ui_state.trim_preview_tex
                            && p == &target
                        {
                            egui::Image::new(tex)
                                .corner_radius(8)
                                .paint_at(ui, preview_rect);
                            let badge = format!("{lbl} {}", widgets::format_trim_time(*sec));
                            ui.add_space(4.0);
                            widgets::status_pill(ui, t, &badge, t.tertiary);
                        } else {
                            ui.painter().rect(
                                preview_rect,
                                egui::CornerRadius::same(8),
                                t.surface_container_high,
                                egui::Stroke::new(1.0, t.outline_variant),
                                egui::StrokeKind::Inside,
                            );
                            ui.painter().text(
                                preview_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "Scrub preview",
                                egui::FontId::proportional(11.5),
                                t.on_surface_variant,
                            );
                        }
                    }
                });

                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("Audio:")
                                .size(12.0)
                                .color(t.on_surface_variant),
                        );
                        for (sel, lbl) in [
                            (AudioTrackSelect::All, "All Tracks"),
                            (AudioTrackSelect::DesktopOnly, "Desktop Only"),
                            (AudioTrackSelect::MicOnly, "Mic Only"),
                        ] {
                            if widgets::filter_chip(ui, t, lbl, ui_state.audio_track_select == sel)
                                .clicked()
                                && ui_state.audio_track_select != sel
                            {
                                ui_state.audio_track_select = sel;
                                ui_state.trim_waveform.clear();
                                st.request_trim_waveform(target.clone(), sel);
                            }
                        }
                    });

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("Aspect:")
                                .size(12.0)
                                .color(t.on_surface_variant),
                        );
                        for aspect in [
                            ExportAspect::Original,
                            ExportAspect::VerticalCrop,
                            ExportAspect::VerticalBlurPillarbox,
                        ] {
                            if widgets::filter_chip(
                                ui,
                                t,
                                aspect.label(),
                                ui_state.trim_aspect == aspect,
                            )
                            .clicked()
                            {
                                ui_state.trim_aspect = aspect;
                            }
                        }
                    });

                    ui.add_space(6.0);
                    ui.add_enabled_ui(ui_state.trim_animated.is_none(), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new("Export audio:")
                                    .size(12.0)
                                    .color(t.on_surface_variant),
                            );
                            draw_audio_export_controls(ui, t, ui_state);
                            let audio_opts = current_audio_export_opts(ui_state);
                            let will_reencode_audio = ui_state.trim_audio_streams.unwrap_or(2) > 0
                                && (audio_opts.normalize_lufs
                                    || (audio_opts.track_select == AudioTrackSelect::All
                                        && audio_opts.clamped_balance_db().abs() >= 0.05
                                        && ui_state.trim_audio_streams.unwrap_or(2) > 1));
                            if ui_state.trim_animated.is_none()
                                && ui_state.trim_compress_mb.is_none()
                                && ui_state.trim_aspect == ExportAspect::Original
                                && will_reencode_audio
                            {
                                ui.label(
                                    egui::RichText::new("(re-encodes audio; video copy)")
                                        .size(11.5)
                                        .color(t.on_surface_variant),
                                );
                            }
                        });
                    });

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("Export as:")
                                .size(12.0)
                                .color(t.on_surface_variant),
                        );
                        draw_trim_compress_controls(ui, t, ui_state);
                        if let Some(fmt) = ui_state.trim_animated {
                            let span = (ui_state.trim_end - ui_state.trim_start).max(0.0);
                            let note = if span > 20.0 {
                                format!("15 fps {} — tip: keep under 15–20s", fmt.label())
                            } else {
                                format!("15 fps {}", fmt.label())
                            };
                            let color = if span > 20.0 {
                                t.warning
                            } else {
                                t.on_surface_variant
                            };
                            ui.label(egui::RichText::new(note).size(11.5).color(color));
                        } else if ui_state.trim_compress_mb.is_none()
                            && ui_state.trim_aspect != ExportAspect::Original
                        {
                            ui.label(
                                egui::RichText::new("(re-encodes 9:16 MP4)")
                                    .size(11.5)
                                    .color(t.on_surface_variant),
                            );
                        }
                    });

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("Bookmarks:")
                                .size(12.0)
                                .color(t.on_surface_variant),
                        );
                        let mut clicked_bm: Option<(usize, f64)> = None;
                        for (i, bm) in ui_state.trim_bookmarks.iter().enumerate() {
                            let active = ui_state.trim_selected_bookmark == Some(i);
                            let chip_lbl = if bm.label.is_empty() {
                                widgets::format_trim_time(bm.time_s)
                            } else {
                                format!("{} {}", widgets::format_trim_time(bm.time_s), bm.label)
                            };
                            if widgets::filter_chip(ui, t, &chip_lbl, active).clicked() {
                                clicked_bm = Some((i, bm.time_s));
                            }
                        }
                        if let Some((i, time_s)) = clicked_bm {
                            select_trim_bookmark(ui_state, i);
                            explicit_scrub = Some((time_s, "Bookmark"));
                        }
                        let safe_cursor = if ui_state.trim_cursor_sec.is_finite() {
                            ui_state.trim_cursor_sec
                        } else {
                            0.0
                        };
                        let mark_sec = safe_cursor.clamp(0.0, max_dur);
                        if widgets::filter_chip(
                            ui,
                            t,
                            &format!("+ Mark @ {}", widgets::format_trim_time(mark_sec)),
                            false,
                        )
                        .on_hover_text("Add a bookmark at the last scrubbed timestamp")
                        .clicked()
                        {
                            add_or_select_trim_bookmark(st, ui_state, &target, mark_sec);
                        }
                        if !ui_state.trim_bookmarks.is_empty()
                            && widgets::filter_chip(ui, t, "Copy YT Chapters", false)
                                .on_hover_text("Copy bookmarks formatted as YouTube chapters")
                                .clicked()
                        {
                            copy_youtube_chapters_to_clipboard(
                                st,
                                ui.ctx(),
                                &ui_state.trim_bookmarks,
                            );
                        }
                    });

                    if let Some(sel_idx) = ui_state.trim_selected_bookmark
                        && let Some(bm_time) =
                            ui_state.trim_bookmarks.get(sel_idx).map(|b| b.time_s)
                    {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new("Label:")
                                    .size(12.0)
                                    .color(t.on_surface_variant),
                            );
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut ui_state.trim_bookmark_label)
                                    .desired_width(140.0)
                                    .hint_text("Chapter name..."),
                            );
                            let enter =
                                resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if widgets::filter_chip(ui, t, "Save", false).clicked() || enter {
                                update_selected_bookmark_label(st, ui_state, &target, sel_idx);
                            }
                            if widgets::filter_chip(ui, t, "Remove", false).clicked() {
                                remove_selected_bookmark(st, ui_state, &target, sel_idx);
                            }
                            if widgets::pill_button(
                                ui,
                                t,
                                "±15s around bookmark",
                                Some(t.warning),
                                true,
                            )
                            .clicked()
                            {
                                let (s, e) =
                                    widgets::bookmark_window(bm_time, ui_state.trim_duration, 15.0);
                                ui_state.trim_start = s;
                                ui_state.trim_end = e;
                                ui_state.trim_end_edited = true;
                            }
                        });
                    }

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Start (s):");
                        ui.add(
                            egui::DragValue::new(&mut ui_state.trim_start)
                                .speed(0.5)
                                .range(0.0..=max_dur),
                        );
                        ui.monospace(
                            egui::RichText::new(widgets::format_trim_time(ui_state.trim_start))
                                .size(12.0)
                                .color(t.on_surface_variant),
                        );
                        ui.label("End (s):");
                        if ui
                            .add(
                                egui::DragValue::new(&mut ui_state.trim_end)
                                    .speed(0.5)
                                    .range(0.1..=max_dur),
                            )
                            .changed()
                        {
                            ui_state.trim_end_edited = true;
                        }
                        ui.monospace(
                            egui::RichText::new(widgets::format_trim_time(ui_state.trim_end))
                                .size(12.0)
                                .color(t.on_surface_variant),
                        );
                    });

                    let start_moved = (ui_state.trim_start - prev_start).abs() > 1e-4;
                    let end_moved = (ui_state.trim_end - prev_end).abs() > 1e-4;
                    if let Some((sec, lbl)) = explicit_scrub {
                        ui_state.trim_cursor_sec = sec;
                        ui_state.schedule_trim_preview(target.clone(), sec, lbl);
                    } else if start_moved {
                        ui_state.trim_last_handle = 0;
                        ui_state.trim_cursor_sec = ui_state.trim_start;
                        ui_state.schedule_trim_preview(
                            target.clone(),
                            ui_state.trim_start,
                            "Start",
                        );
                    } else if end_moved {
                        ui_state.trim_last_handle = 1;
                        ui_state.trim_cursor_sec = ui_state.trim_end;
                        ui_state.schedule_trim_preview(target.clone(), ui_state.trim_end, "End");
                    }

                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Keys: I/O set in/out • ←/→ nudge 0.1s (Shift 1s) • M bookmark",
                        )
                        .size(11.0)
                        .color(t.on_surface_variant),
                    );

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        let valid_range =
                            crate::compress::validate_trim_range(ui_state.trim_start, ui_state.trim_end)
                                .is_ok();
                        let trim_btn_lbl = if st.job_rx.is_some() {
                            "Queue Trim"
                        } else {
                            "Export Trim"
                        };
                        if widgets::pill_button(ui, t, trim_btn_lbl, Some(t.tertiary), valid_range)
                            .clicked()
                        {
                            export_trim_and_clear(st, ui_state, target.clone());
                        }
                        if !valid_range {
                            ui.colored_label(t.error, "End must be > Start");
                        }
                        if widgets::pill_button(ui, t, "Cancel", None, true).clicked() {
                            ui_state.clear_trim_state();
                            st.clear_trim_probe_state();
                        }
                    });
                });
            });
        });
    }

    ui.add_space(10.0);

    let cache_key = (
        st.library_rev,
        ui_state.library_search.clone(),
        ui_state.library_filter,
        ui_state.library_sort,
    );
    if ui_state.library_cache_key.as_ref() != Some(&cache_key) {
        ui_state.library_cached_indices = filter_and_sort_indices(
            &st.media_files,
            &ui_state.library_search,
            ui_state.library_filter,
            ui_state.library_sort,
        );
        ui_state.library_cache_key = Some(cache_key);
    }

    if ui_state.library_cached_indices.is_empty() {
        widgets::card(ui, t, |ui| {
            ui.label(
                egui::RichText::new("No matching recordings, clips, or screenshots.")
                    .color(t.on_surface_variant),
            );
        });
        return;
    }

    let cached_indices = ui_state.library_cached_indices.clone();
    let mut pending_delete: Option<(std::path::PathBuf, String)> = None;
    let mut pending_rename: Option<(std::path::PathBuf, String)> = None;
    egui::ScrollArea::vertical()
        .id_salt("md3_library_scroll")
        .show(ui, |ui| {
            for idx in cached_indices {
                let Some(item) = st.media_files.get(idx).cloned() else {
                    continue;
                };
                let is_active = st.active_output_canon.as_ref() == Some(&item.canon_path);
                let is_video = is_video_media(&item.path);

                widgets::card(ui, t, |ui| {
                    ui.horizontal(|ui| {
                        let mut is_sel = ui_state.selected_media.contains(&item.path);
                        if ui
                            .add_enabled(!is_active, egui::Checkbox::without_text(&mut is_sel))
                            .on_hover_text("Select for stitch or bulk delete")
                            .changed()
                        {
                            if is_sel {
                                if !ui_state.selected_media.contains(&item.path) {
                                    ui_state.selected_media.push(item.path.clone());
                                }
                            } else {
                                ui_state.selected_media.retain(|p| p != &item.path);
                            }
                            ui_state.bulk_delete_confirm = false;
                        }
                        let (thumb_rect, _) =
                            ui.allocate_exact_size(egui::vec2(96.0, 54.0), egui::Sense::hover());
                        if ui.is_rect_visible(thumb_rect) {
                            let thumb_key = (item.canon_path.clone(), item.modified);
                            match ui_state.thumbnails.get(&thumb_key) {
                                Some(Some(tex)) => {
                                    egui::Image::new(tex)
                                        .corner_radius(6)
                                        .paint_at(ui, thumb_rect);
                                }
                                Some(None) => {
                                    ui.painter().rect(
                                        thumb_rect,
                                        egui::CornerRadius::same(6),
                                        t.surface_container_high,
                                        egui::Stroke::new(1.0, t.outline_variant),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                None => {
                                    ui.painter().rect(
                                        thumb_rect,
                                        egui::CornerRadius::same(6),
                                        t.surface_container_high,
                                        egui::Stroke::new(1.0, t.outline_variant),
                                        egui::StrokeKind::Inside,
                                    );
                                    if !is_active {
                                        st.request_thumbnail(&item);
                                    }
                                }
                            }
                            if is_video && item.duration_s.is_none() && !is_active {
                                st.request_media_meta(&item);
                            }
                        }
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            // Row 1: Type badge, filename (truncated safely), and right-aligned metadata
                            ui.horizontal(|ui| {
                                let (badge_label, badge_color) = match item.kind {
                                    "Recording" => ("✓ Recording", t.success),
                                    "Clip" => ("Clip", t.tertiary),
                                    other => (other, t.success),
                                };
                                widgets::status_pill(ui, t, badge_label, badge_color);
                                ui.add_space(6.0);

                                let dt: DateTime<Local> = item.modified.into();
                                let meta_str = if let Some(dur_s) = item.duration_s {
                                    format!(
                                        "{:.1} MB • {} • {}",
                                        item.size_mb,
                                        widgets::format_trim_time(dur_s),
                                        dt.format("%Y-%m-%d %H:%M")
                                    )
                                } else {
                                    format!(
                                        "{:.1} MB • {}",
                                        item.size_mb,
                                        dt.format("%Y-%m-%d %H:%M")
                                    )
                                };

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(meta_str)
                                                .size(12.0)
                                                .color(t.on_surface_variant),
                                        );
                                        ui.add_space(8.0);
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&item.name)
                                                            .monospace()
                                                            .strong()
                                                            .color(t.on_surface),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(&item.name);
                                            },
                                        );
                                    },
                                );
                            });

                            ui.add_space(if t.compact { 4.0 } else { 8.0 });

                            // Row 2: Action buttons on their own dedicated row so they never overlap text
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Play").clicked() {
                                    st.open_media_file(&item.path);
                                }
                                if ui.button("Copy").clicked() {
                                    st.copy_media_to_clipboard(&item.path, &item.name);
                                }
                                if ui.button("Reveal").clicked() {
                                    st.reveal_in_explorer(&item.path);
                                }
                                let pin_lbl = if item.pinned { "Pinned" } else { "Pin" };
                                if widgets::filter_chip(ui, t, pin_lbl, item.pinned)
                                    .on_hover_text(
                                        "Protect clip from storage cap pruning and bulk delete",
                                    )
                                    .clicked()
                                {
                                    st.toggle_pin_media(&item.path);
                                }
                                let rename_focus_id =
                                    ui.make_persistent_id(("lib_rename_focus", &item.path));
                                if ui_state.rename_target.as_ref() == Some(&item.path) {
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut ui_state.rename_text)
                                            .desired_width(150.0),
                                    );
                                    let focus_init = ui.data(|d| {
                                        d.get_temp::<bool>(rename_focus_id).unwrap_or(false)
                                    });
                                    if !focus_init {
                                        if !resp.has_focus() {
                                            resp.request_focus();
                                        }
                                        ui.data_mut(|d| d.insert_temp(rename_focus_id, true));
                                    }
                                    let confirm_enter = resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    let cancel_esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                    if widgets::pill_button(ui, t, "Save", Some(t.primary), true)
                                        .clicked()
                                        || confirm_enter
                                    {
                                        pending_rename =
                                            Some((item.path.clone(), ui_state.rename_text.clone()));
                                    }
                                    if widgets::filter_chip(ui, t, "Cancel", false).clicked()
                                        || cancel_esc
                                    {
                                        ui_state.rename_target = None;
                                        ui_state.rename_text.clear();
                                        ui.data_mut(|d| d.remove_temp::<bool>(rename_focus_id));
                                    }
                                } else if ui
                                    .add_enabled(!is_active, egui::Button::new("Rename"))
                                    .clicked()
                                {
                                    ui_state.rename_target = Some(item.path.clone());
                                    ui_state.rename_text = item
                                        .path
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("")
                                        .to_string();
                                    ui.data_mut(|d| d.remove_temp::<bool>(rename_focus_id));
                                }
                                if ui
                                    .add_enabled(!is_active && is_video, egui::Button::new("Trim"))
                                    .clicked()
                                {
                                    ui_state.clear_trim_state();
                                    st.clear_trim_probe_state();
                                    ui_state.trim_target = Some(item.path.clone());
                                    ui_state.trim_bookmarks =
                                        crate::session::read_bookmark_entries(&item.path);
                                    if !ui_state.trim_bookmarks.is_empty() {
                                        select_trim_bookmark(ui_state, 0);
                                    }
                                    ui_state.trim_start = 0.0;
                                    ui_state.trim_end = 10.0;
                                    ui_state.trim_cursor_sec = 0.0;
                                    ui_state.trim_end_edited = false;
                                    ui_state.trim_preview_pending = Some((
                                        item.path.clone(),
                                        0.0,
                                        "Start",
                                        std::time::Instant::now(),
                                    ));
                                    st.request_trim_probe(
                                        item.path.clone(),
                                        ui_state.audio_track_select,
                                    );
                                }
                                if item.has_bookmarks
                                    && ui
                                        .button("YT Chapters")
                                        .on_hover_text(
                                            "Copy bookmarks formatted as YouTube chapters",
                                        )
                                        .clicked()
                                {
                                    let entries = crate::session::read_bookmark_entries(&item.path);
                                    copy_youtube_chapters_to_clipboard(st, ui.ctx(), &entries);
                                }
                                let busy = is_active || !is_video;
                                let is_mp4 = item
                                    .path
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
                                if is_video
                                    && !is_mp4
                                    && ui
                                        .add_enabled(!busy, egui::Button::new("MP4"))
                                        .on_hover_text(
                                            "Lossless remux to MP4 (-c copy + faststart)",
                                        )
                                        .clicked()
                                {
                                    st.start_remux(
                                        item.path.clone(),
                                        item.name.clone(),
                                        ui_state.audio_track_select,
                                    );
                                }
                                let export_opts = current_audio_export_opts(ui_state);
                                for mb in [10.0_f64, 25.0_f64] {
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            egui::Button::new(format!("{} MB", mb as u32)),
                                        )
                                        .clicked()
                                    {
                                        st.start_compress(
                                            item.path.clone(),
                                            item.name.clone(),
                                            mb,
                                            export_opts,
                                        );
                                    }
                                }
                                ui.add_enabled(
                                    !busy,
                                    egui::DragValue::new(&mut ui_state.compress_custom_mb)
                                        .range(1.0..=10240.0)
                                        .speed(1.0)
                                        .suffix(" MB"),
                                );
                                if ui
                                    .add_enabled(!busy, egui::Button::new("Compress"))
                                    .clicked()
                                {
                                    st.start_compress(
                                        item.path.clone(),
                                        item.name.clone(),
                                        ui_state.compress_custom_mb,
                                        export_opts,
                                    );
                                }

                                if ui_state.delete_confirm.as_ref() == Some(&item.path) {
                                    if widgets::pill_button(
                                        ui,
                                        t,
                                        "Confirm Delete",
                                        Some(t.error),
                                        true,
                                    )
                                    .clicked()
                                    {
                                        pending_delete =
                                            Some((item.path.clone(), item.name.clone()));
                                        ui_state.delete_confirm = None;
                                    }
                                    if widgets::filter_chip(ui, t, "Cancel", false).clicked() {
                                        ui_state.delete_confirm = None;
                                    }
                                } else if ui
                                    .add_enabled(
                                        !is_active,
                                        egui::Button::new(
                                            egui::RichText::new("Delete").color(t.error),
                                        ),
                                    )
                                    .clicked()
                                {
                                    if st.cfg.ui.confirm_delete {
                                        ui_state.delete_confirm = Some(item.path.clone());
                                    } else {
                                        pending_delete =
                                            Some((item.path.clone(), item.name.clone()));
                                    }
                                }
                            });
                        });
                    });
                });
                ui.add_space(if t.compact { 4.0 } else { 6.0 });
            }
        });
    if let Some((path, name)) = pending_delete
        && st.delete_media_file(&path, &name)
    {
        clear_deleted_ui_targets(st, ui_state, std::slice::from_ref(&path));
    }
    if let Some((old_path, new_stem)) = pending_rename
        && let Some(new_path) = st.rename_media_file(&old_path, &new_stem)
    {
        ui_state.rename_target = None;
        ui_state.rename_text.clear();
        if new_path != old_path {
            if ui_state.delete_confirm.as_ref() == Some(&old_path) {
                ui_state.delete_confirm = None;
            }
            if ui_state.trim_target.as_ref() == Some(&old_path) {
                ui_state.clear_trim_state();
                st.clear_trim_probe_state();
            }
        }
    }
}

fn prune_stale_library_targets(st: &mut RecState, ui_state: &mut UiState) {
    let still_available =
        |files: &[MediaFile], active: Option<&std::path::PathBuf>, p: &std::path::PathBuf| {
            files
                .iter()
                .any(|m| &m.path == p && active != Some(&m.canon_path))
        };
    if let Some(trim_p) = &ui_state.trim_target
        && !still_available(&st.media_files, st.active_output_canon.as_ref(), trim_p)
    {
        ui_state.clear_trim_state();
        st.clear_trim_probe_state();
    }
    if let Some(ren_p) = &ui_state.rename_target
        && !still_available(&st.media_files, st.active_output_canon.as_ref(), ren_p)
    {
        ui_state.rename_target = None;
        ui_state.rename_text.clear();
    }
    if let Some(del_p) = &ui_state.delete_confirm
        && !still_available(&st.media_files, st.active_output_canon.as_ref(), del_p)
    {
        ui_state.delete_confirm = None;
    }
}

fn clear_deleted_ui_targets(
    st: &mut RecState,
    ui_state: &mut UiState,
    deleted: &[std::path::PathBuf],
) {
    if let Some(trim_p) = &ui_state.trim_target
        && deleted.contains(trim_p)
    {
        ui_state.clear_trim_state();
        st.clear_trim_probe_state();
    }
    if let Some(ren_p) = &ui_state.rename_target
        && deleted.contains(ren_p)
    {
        ui_state.rename_target = None;
        ui_state.rename_text.clear();
    }
    if let Some(del_p) = &ui_state.delete_confirm
        && deleted.contains(del_p)
    {
        ui_state.delete_confirm = None;
    }
}

fn is_video_media(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mkv") || e.eq_ignore_ascii_case("mp4"))
}

fn draw_selection_montage_bar(
    st: &mut RecState,
    ui_state: &mut UiState,
    t: &Tokens,
    ui: &mut egui::Ui,
) {
    let count = ui_state.selected_media.len();
    let video_paths: Vec<std::path::PathBuf> = ui_state
        .selected_media
        .iter()
        .filter(|p| is_video_media(p))
        .cloned()
        .collect();

    widgets::card(ui, t, |ui| {
        ui.horizontal_wrapped(|ui| {
            widgets::status_pill(ui, t, &format!("{count} selected"), t.primary);
            if widgets::filter_chip(ui, t, "Clear", false).clicked() {
                ui_state.selected_media.clear();
                ui_state.bulk_delete_confirm = false;
                return;
            }
            if video_paths.len() >= 2 {
                if widgets::filter_chip(ui, t, "Oldest First", false)
                    .on_hover_text("Sort selected items oldest-to-newest for stitching")
                    .clicked()
                {
                    ui_state.selected_media.sort_by_key(|p| {
                        st.media_files
                            .iter()
                            .find(|m| &m.path == p)
                            .map(|m| m.modified)
                            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
                    });
                }
                if widgets::pill_button(
                    ui,
                    t,
                    &format!("Stitch {} Clips", video_paths.len()),
                    Some(t.tertiary),
                    true,
                )
                .on_hover_text("Concatenate selected clips losslessly (-c copy)")
                .clicked()
                    && st.start_stitch(video_paths.clone())
                {
                    ui_state.selected_media.clear();
                    ui_state.bulk_delete_confirm = false;
                }
            }

            if ui_state.bulk_delete_confirm {
                if widgets::pill_button(
                    ui,
                    t,
                    &format!("Confirm Delete ({count})"),
                    Some(t.error),
                    true,
                )
                .clicked()
                {
                    let to_delete = std::mem::take(&mut ui_state.selected_media);
                    ui_state.bulk_delete_confirm = false;
                    let deleted_paths = st.bulk_delete_media_returning(&to_delete);
                    clear_deleted_ui_targets(st, ui_state, &deleted_paths);
                }
                if widgets::filter_chip(ui, t, "Cancel", false).clicked() {
                    ui_state.bulk_delete_confirm = false;
                }
            } else if widgets::pill_button(
                ui,
                t,
                &format!("Delete Selected ({count})"),
                Some(t.error),
                true,
            )
            .clicked()
            {
                if st.cfg.ui.confirm_delete {
                    ui_state.bulk_delete_confirm = true;
                } else {
                    let to_delete = std::mem::take(&mut ui_state.selected_media);
                    let deleted_paths = st.bulk_delete_media_returning(&to_delete);
                    clear_deleted_ui_targets(st, ui_state, &deleted_paths);
                }
            }
        });

        let video_indices: Vec<usize> = ui_state
            .selected_media
            .iter()
            .enumerate()
            .filter(|(_, p)| is_video_media(p))
            .map(|(i, _)| i)
            .collect();
        if video_indices.len() >= 2 {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("Stitch order:")
                        .size(12.0)
                        .color(t.on_surface_variant),
                );
                let mut swap: Option<(usize, usize)> = None;
                for (pos, &idx) in video_indices.iter().enumerate() {
                    let p = &ui_state.selected_media[idx];
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("clip");
                    let short = widgets::truncate(name, 20);
                    ui.horizontal(|ui| {
                        if pos > 0 && ui.small_button("◀").clicked() {
                            swap = Some((idx, video_indices[pos - 1]));
                        }
                        widgets::status_pill(ui, t, &short, t.tertiary);
                        if pos + 1 < video_indices.len() && ui.small_button("▶").clicked() {
                            swap = Some((idx, video_indices[pos + 1]));
                        }
                    });
                }
                if let Some((a, b)) = swap {
                    ui_state.selected_media.swap(a, b);
                }
            });
        }
    });
}

fn draw_trim_compress_controls(ui: &mut egui::Ui, t: &Tokens, ui_state: &mut UiState) -> bool {
    if widgets::filter_chip(
        ui,
        t,
        "Off",
        ui_state.trim_animated.is_none()
            && !ui_state.trim_compress_custom
            && ui_state.trim_compress_mb.is_none(),
    )
    .clicked()
    {
        ui_state.trim_animated = None;
        ui_state.trim_compress_custom = false;
        ui_state.trim_compress_mb = None;
    }
    for (mb, lbl) in [(10.0_f64, "10 MB"), (25.0_f64, "25 MB")] {
        let active = ui_state.trim_animated.is_none()
            && !ui_state.trim_compress_custom
            && ui_state
                .trim_compress_mb
                .is_some_and(|v| (v - mb).abs() < 1e-6);
        if widgets::filter_chip(ui, t, lbl, active).clicked() {
            ui_state.trim_animated = None;
            ui_state.trim_compress_custom = false;
            ui_state.trim_compress_mb = Some(mb);
        }
    }
    let is_custom = ui_state.trim_animated.is_none() && ui_state.trim_compress_custom;
    if widgets::filter_chip(ui, t, "Custom", is_custom).clicked() {
        ui_state.trim_animated = None;
        ui_state.trim_compress_custom = true;
        ui_state.trim_compress_mb = Some(ui_state.trim_compress_custom_mb);
    }
    let mut drag_visible = false;
    if is_custom {
        drag_visible = true;
        if ui
            .add(
                egui::DragValue::new(&mut ui_state.trim_compress_custom_mb)
                    .range(1.0..=10240.0)
                    .speed(1.0)
                    .suffix(" MB"),
            )
            .changed()
        {
            ui_state.trim_compress_mb = Some(ui_state.trim_compress_custom_mb);
        }
    }
    for fmt in [AnimatedFormat::Gif, AnimatedFormat::Webp] {
        if widgets::filter_chip(ui, t, fmt.label(), ui_state.trim_animated == Some(fmt)).clicked() {
            ui_state.trim_animated = Some(fmt);
            ui_state.trim_compress_custom = false;
            ui_state.trim_compress_mb = None;
        }
    }
    drag_visible
}

fn current_audio_export_opts(ui_state: &UiState) -> AudioExportOptions {
    AudioExportOptions {
        track_select: ui_state.audio_track_select,
        track_balance_db: ui_state.export_track_balance_db,
        normalize_lufs: ui_state.export_normalize_lufs,
    }
}

fn draw_audio_export_controls(ui: &mut egui::Ui, t: &Tokens, ui_state: &mut UiState) {
    if widgets::filter_chip(ui, t, "-14 LUFS", ui_state.export_normalize_lufs)
        .on_hover_text("Normalize exported audio loudness to -14 LUFS")
        .clicked()
    {
        ui_state.export_normalize_lufs = !ui_state.export_normalize_lufs;
    }

    let can_balance = ui_state.audio_track_select == AudioTrackSelect::All;
    ui.add_enabled_ui(can_balance, |ui| {
        ui.label(
            egui::RichText::new("Mix:")
                .size(12.0)
                .color(t.on_surface_variant),
        );
        ui.add(
            egui::Slider::new(&mut ui_state.export_track_balance_db, -12.0..=12.0)
                .step_by(0.5)
                .show_value(false),
        )
        .on_hover_text("Negative favors Desktop; positive favors Mic (All Tracks only)");
        let bal = ui_state.export_track_balance_db;
        let bal_text = if bal.abs() < 0.05 {
            "Even".to_string()
        } else if bal > 0.0 {
            format!("Mic +{bal:.1} dB")
        } else {
            format!("Desk +{:.1} dB", -bal)
        };
        ui.label(
            egui::RichText::new(bal_text)
                .size(12.0)
                .color(t.on_surface_variant),
        );
        if bal.abs() >= 0.05 && widgets::filter_chip(ui, t, "Reset", false).clicked() {
            ui_state.export_track_balance_db = 0.0;
        }
    });
}

fn select_trim_bookmark(ui_state: &mut UiState, idx: usize) {
    ui_state.trim_selected_bookmark = Some(idx);
    ui_state.trim_bookmark_label = ui_state
        .trim_bookmarks
        .get(idx)
        .map(|b| b.label.clone())
        .unwrap_or_default();
}

fn persist_trim_bookmarks(
    st: &mut RecState,
    ui_state: &mut UiState,
    target: &std::path::Path,
    select_time: Option<f64>,
) {
    match crate::session::write_bookmarks(target, &ui_state.trim_bookmarks) {
        Ok(_) => {
            ui_state.trim_bookmarks = crate::session::read_bookmark_entries(target);
            if let Some(t_sec) = select_time {
                if let Some(pos) = ui_state
                    .trim_bookmarks
                    .iter()
                    .position(|b| (b.time_s - t_sec).abs() < 0.01)
                {
                    select_trim_bookmark(ui_state, pos);
                }
            } else if ui_state.trim_bookmarks.is_empty() {
                ui_state.trim_selected_bookmark = None;
                ui_state.trim_bookmark_label.clear();
            }
            st.refresh_library();
        }
        Err(e) => {
            ui_state.trim_bookmarks = crate::session::read_bookmark_entries(target);
            if ui_state
                .trim_selected_bookmark
                .is_some_and(|i| i >= ui_state.trim_bookmarks.len())
            {
                ui_state.trim_selected_bookmark = None;
                ui_state.trim_bookmark_label.clear();
            }
            let msg = format!("Failed to save bookmarks: {e}");
            st.log(msg.clone());
            st.push_toast(msg, ToastKind::Error);
        }
    }
}

fn add_or_select_trim_bookmark(
    st: &mut RecState,
    ui_state: &mut UiState,
    target: &std::path::Path,
    time_s: f64,
) {
    if let Some(existing) = ui_state
        .trim_bookmarks
        .iter()
        .position(|b| (b.time_s - time_s).abs() < 0.05)
    {
        select_trim_bookmark(ui_state, existing);
        return;
    }
    ui_state.trim_bookmarks.push(crate::session::Bookmark {
        time_s,
        label: String::new(),
    });
    persist_trim_bookmarks(st, ui_state, target, Some(time_s));
}

fn update_selected_bookmark_label(
    st: &mut RecState,
    ui_state: &mut UiState,
    target: &std::path::Path,
    idx: usize,
) {
    let Some(bm) = ui_state.trim_bookmarks.get_mut(idx) else {
        return;
    };
    let time_s = bm.time_s;
    bm.label = ui_state.trim_bookmark_label.trim().to_string();
    persist_trim_bookmarks(st, ui_state, target, Some(time_s));
}

fn remove_selected_bookmark(
    st: &mut RecState,
    ui_state: &mut UiState,
    target: &std::path::Path,
    idx: usize,
) {
    if idx >= ui_state.trim_bookmarks.len() {
        return;
    }
    ui_state.trim_bookmarks.remove(idx);
    ui_state.trim_selected_bookmark = None;
    ui_state.trim_bookmark_label.clear();
    persist_trim_bookmarks(st, ui_state, target, None);
}

fn copy_youtube_chapters_to_clipboard(
    st: &mut RecState,
    ctx: &egui::Context,
    bookmarks: &[crate::session::Bookmark],
) {
    let text = crate::session::format_youtube_chapters(bookmarks);
    if text.is_empty() {
        st.push_toast("No bookmarks to copy", ToastKind::Info);
        return;
    }
    ctx.copy_text(text.clone());
    let count = text.lines().count();
    let msg = format!("Copied {count} YouTube chapters to clipboard");
    st.log(msg.clone());
    st.push_toast(msg, ToastKind::Success);
}

pub(crate) fn handle_trim_keyboard_shortcuts(
    ctx: &egui::Context,
    st: &mut RecState,
    ui_state: &mut UiState,
) {
    if ui_state.tab != Tab::Library
        || ui_state.capturing_hotkey.is_some()
        || st.exit_confirm_open
        || ui_state.focus_library_search
        || ui_state.rename_target.is_some()
        || ctx.egui_wants_keyboard_input()
    {
        return;
    }
    let Some(target) = ui_state.trim_target.clone() else {
        return;
    };

    let mut set_in = false;
    let mut set_out = false;
    let mut nudge_delta = 0.0_f64;
    let mut add_mark = false;

    ctx.input_mut(|i| {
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
            if modifiers.ctrl || modifiers.alt {
                return true;
            }
            match key {
                egui::Key::I if !*repeat => {
                    set_in = true;
                    false
                }
                egui::Key::O if !*repeat => {
                    set_out = true;
                    false
                }
                egui::Key::M if !*repeat => {
                    add_mark = true;
                    false
                }
                egui::Key::ArrowLeft => {
                    nudge_delta -= if modifiers.shift { 1.0 } else { 0.1 };
                    false
                }
                egui::Key::ArrowRight => {
                    nudge_delta += if modifiers.shift { 1.0 } else { 0.1 };
                    false
                }
                _ => true,
            }
        });
    });

    let max_dur = sanitized_trim_max_dur(ui_state.trim_duration);
    let safe_cursor = if ui_state.trim_cursor_sec.is_finite() {
        ui_state.trim_cursor_sec
    } else {
        0.0
    };
    let safe_start = if ui_state.trim_start.is_finite() {
        ui_state.trim_start
    } else {
        0.0
    };
    let safe_end = if ui_state.trim_end.is_finite() {
        ui_state.trim_end
    } else {
        max_dur
    };
    if set_in {
        let new_start = safe_cursor.clamp(0.0, (safe_end.min(max_dur) - 0.1).max(0.0));
        ui_state.trim_start = new_start;
        ui_state.trim_last_handle = 0;
        ui_state.schedule_trim_preview(target.clone(), new_start, "Start");
    }
    if set_out {
        let new_end = safe_cursor.clamp((safe_start.max(0.0) + 0.1).min(max_dur), max_dur);
        ui_state.trim_end = new_end;
        ui_state.trim_end_edited = true;
        ui_state.trim_last_handle = 1;
        ui_state.schedule_trim_preview(target.clone(), new_end, "End");
    }
    if nudge_delta.abs() > 1e-6 {
        if ui_state.trim_last_handle == 0 {
            let new_start =
                (safe_start + nudge_delta).clamp(0.0, (safe_end.min(max_dur) - 0.1).max(0.0));
            ui_state.trim_start = new_start;
            ui_state.trim_cursor_sec = new_start;
            ui_state.schedule_trim_preview(target.clone(), new_start, "Start");
        } else {
            let new_end =
                (safe_end + nudge_delta).clamp((safe_start.max(0.0) + 0.1).min(max_dur), max_dur);
            ui_state.trim_end = new_end;
            ui_state.trim_end_edited = true;
            ui_state.trim_cursor_sec = new_end;
            ui_state.schedule_trim_preview(target.clone(), new_end, "End");
        }
    }
    if add_mark {
        let mark_sec = safe_cursor.clamp(0.0, max_dur);
        add_or_select_trim_bookmark(st, ui_state, &target, mark_sec);
    }
}

fn sanitized_trim_max_dur(dur: Option<f64>) -> f64 {
    dur.filter(|d| d.is_finite()).unwrap_or(86400.0).max(0.1)
}

fn trim_and_chain_export_options(
    ui_state: &UiState,
) -> (ExportOptions, Option<(f64, ExportOptions)>) {
    let audio_opts = current_audio_export_opts(ui_state);
    let export_opts = ExportOptions {
        audio: audio_opts,
        aspect: ui_state.trim_aspect,
    };
    let trim_opts = if ui_state.trim_compress_mb.is_some() {
        // Keep the intermediate trim lossless; the chained compress pass applies aspect + audio filters once.
        ExportOptions::from(ui_state.audio_track_select)
    } else {
        export_opts
    };
    let chain_compress = ui_state.trim_compress_mb.map(|mb| {
        let mut chain_export_opts = export_opts;
        if ui_state.audio_track_select != AudioTrackSelect::All {
            chain_export_opts.audio.track_select = AudioTrackSelect::All;
            chain_export_opts.audio.track_balance_db = 0.0;
        }
        (mb, chain_export_opts)
    });
    (trim_opts, chain_compress)
}

fn export_trim_and_clear(st: &mut RecState, ui_state: &mut UiState, target: std::path::PathBuf) {
    if let Some(fmt) = ui_state.trim_animated {
        if st.start_animated(
            target,
            ui_state.trim_start,
            ui_state.trim_end,
            fmt,
            ui_state.trim_aspect,
        ) {
            ui_state.clear_trim_state();
            st.clear_trim_probe_state();
        }
        return;
    }

    let (trim_opts, chain_compress) = trim_and_chain_export_options(ui_state);
    if st.start_trim_with_chain(
        target,
        ui_state.trim_start,
        ui_state.trim_end,
        trim_opts,
        chain_compress,
    ) {
        ui_state.clear_trim_state();
        st.clear_trim_probe_state();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    #[test]
    fn library_filter_and_sort_work_correctly() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(200);
        let files = vec![
            MediaFile {
                path: PathBuf::from("b.mkv"),
                canon_path: PathBuf::from("b.mkv"),
                name: "b.mkv".into(),
                kind: "Recording",
                size_mb: 50.0,
                file_bytes: 50 * 1024 * 1024,
                modified: t0,
                has_bookmarks: false,
                pinned: false,
                duration_s: None,
            },
            MediaFile {
                path: PathBuf::from("a.mkv"),
                canon_path: PathBuf::from("a.mkv"),
                name: "a.mkv".into(),
                kind: "Clip",
                size_mb: 10.0,
                file_bytes: 10 * 1024 * 1024,
                modified: t1,
                has_bookmarks: true,
                pinned: true,
                duration_s: Some(45.0),
            },
        ];

        let pinned = filter_and_sort(&files, "", LibraryFilter::Pinned, LibrarySort::Newest);
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].name, "a.mkv");

        let clips = filter_and_sort(&files, "", LibraryFilter::Clips, LibrarySort::Newest);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].name, "a.mkv");

        let by_name = filter_and_sort(&files, "", LibraryFilter::All, LibrarySort::Name);
        assert_eq!(by_name[0].name, "a.mkv");

        let by_size = filter_and_sort(&files, "b", LibraryFilter::All, LibrarySort::Size);
        assert_eq!(by_size.len(), 1);
        assert_eq!(by_size[0].name, "b.mkv");
    }

    #[test]
    fn export_trim_queues_when_busy_and_preserves_state_on_invalid_bounds() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        let mut ui_state = UiState::default();
        let target = PathBuf::from("clip.mkv");

        // Case 1: another media job is already running -> trim is queued and trim state clears.
        let (_tx, rx) = std::sync::mpsc::channel();
        st.job_rx = Some((crate::gui::MediaJobKind::Compress, rx));
        ui_state.trim_target = Some(target.clone());
        ui_state.trim_start = 2.0;
        ui_state.trim_end = 8.0;

        export_trim_and_clear(&mut st, &mut ui_state, target.clone());
        assert_eq!(st.job_queue.len(), 1);
        assert!(ui_state.trim_target.is_none());

        // Case 2: invalid trim range (end <= start) fails without clearing state.
        st.clear_media_queue();
        st.job_rx = None;
        ui_state.trim_target = Some(target.clone());
        ui_state.trim_start = 2.0;
        ui_state.trim_end = 1.0;
        export_trim_and_clear(&mut st, &mut ui_state, target.clone());
        assert_eq!(ui_state.trim_target.as_ref(), Some(&target));
        assert!(st.job_queue.is_empty());
    }

    #[test]
    fn custom_trim_compress_stays_visible_at_preset_values() {
        let ctx = egui::Context::default();
        let t = Tokens::dark_studio();
        let mut ui_state = UiState {
            trim_compress_custom: true,
            trim_compress_custom_mb: 10.0,
            trim_compress_mb: Some(10.0),
            ..Default::default()
        };

        let run_frame = |ui_state: &mut UiState| {
            let mut drag_visible = false;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                drag_visible = draw_trim_compress_controls(ui, &t, ui_state);
            });
            out.textures_delta.clear();
            drag_visible
        };
        assert!(run_frame(&mut ui_state));
        assert!(ui_state.trim_compress_custom);

        ui_state.trim_compress_custom_mb = 25.0;
        ui_state.trim_compress_mb = Some(25.0);
        assert!(run_frame(&mut ui_state));
        assert!(ui_state.trim_compress_custom);

        ui_state.clear_trim_state();
        assert!(!ui_state.trim_compress_custom);
        assert!(ui_state.trim_compress_mb.is_none());
    }

    #[test]
    fn trim_bookmark_crud_persists_to_sidecar() {
        let dir = std::env::temp_dir().join(format!("rec_trim_bm_ui_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("match.mkv");
        std::fs::write(&target, b"mkv").unwrap();

        let mut st = RecState::make_test_state(dir.join("rec.toml"), Config::default());
        let mut ui_state = UiState::default();

        add_or_select_trim_bookmark(&mut st, &mut ui_state, &target, 15.5);
        assert_eq!(ui_state.trim_bookmarks.len(), 1);
        assert_eq!(ui_state.trim_selected_bookmark, Some(0));

        ui_state.trim_bookmark_label = "Clutch".into();
        update_selected_bookmark_label(&mut st, &mut ui_state, &target, 0);
        let loaded = crate::session::read_bookmark_entries(&target);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].label, "Clutch");

        remove_selected_bookmark(&mut st, &mut ui_state, &target, 0);
        assert!(ui_state.trim_bookmarks.is_empty());
        assert!(!crate::session::bookmark_sidecar_path(&target).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_trim_chains_audio_export_options_into_compress() {
        let mut st = RecState::make_test_state(PathBuf::from("rec.toml"), Config::default());
        let mut ui_state = UiState {
            trim_target: Some(PathBuf::from("clip.mkv")),
            trim_start: 1.0,
            trim_end: 5.0,
            trim_compress_mb: Some(10.0),
            audio_track_select: AudioTrackSelect::All,
            export_track_balance_db: 6.0,
            export_normalize_lufs: true,
            ..Default::default()
        };

        export_trim_and_clear(&mut st, &mut ui_state, PathBuf::from("clip.mkv"));
        let (mb, opts) = st.pending_trim_compress.expect("pending compress");
        assert!((mb - 10.0).abs() < 1e-6);
        assert_eq!(opts.audio.track_select, AudioTrackSelect::All);
        assert!((opts.audio.track_balance_db - 6.0).abs() < 1e-6);
        assert!(opts.audio.normalize_lufs);
        st.cancel_media_job();
    }

    #[test]
    fn bulk_delete_and_stitch_guards_behave_safely() {
        let dir = std::env::temp_dir().join(format!("rec_bulk_ui_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.mkv");
        let b = dir.join("b.mkv");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();

        let mut st = RecState::make_test_state(dir.join("rec.toml"), Config::default());
        // Stitch rejects single item.
        assert!(!st.start_stitch(vec![a.clone()]));
        assert!(st.job_rx.is_none());

        // Active output is skipped by bulk delete.
        st.active_output_canon = Some(crate::gui::normalize_media_key(&a));
        let deleted = st.bulk_delete_media(&[a.clone(), b.clone()]);
        assert_eq!(deleted, 1);
        assert!(a.exists());
        assert!(!b.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_keyboard_shortcuts_respect_bounds_modifiers_and_focus_guard() {
        let dir = std::env::temp_dir().join(format!("rec_trim_keys_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("clip.mkv");
        std::fs::write(&target, b"mkv").unwrap();

        let mut st = RecState::make_test_state(dir.join("rec.toml"), Config::default());
        let mut ui_state = UiState {
            tab: Tab::Library,
            trim_target: Some(target.clone()),
            trim_duration: Some(30.0),
            trim_start: 2.0,
            trim_end: 10.0,
            trim_cursor_sec: 4.5,
            trim_last_handle: 0,
            ..Default::default()
        };

        let ctx = egui::Context::default();
        let send_key = |ctx: &egui::Context,
                        st: &mut RecState,
                        ui_state: &mut UiState,
                        key: egui::Key,
                        shift: bool| {
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers {
                        shift,
                        ..Default::default()
                    },
                }],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                handle_trim_keyboard_shortcuts(ui.ctx(), st, ui_state);
            });
            out.textures_delta.clear();
        };

        // I sets trim_start to cursor (4.5) and selects Start handle.
        send_key(&ctx, &mut st, &mut ui_state, egui::Key::I, false);
        assert!((ui_state.trim_start - 4.5).abs() < 1e-6);
        assert_eq!(ui_state.trim_last_handle, 0);

        // Shift+Right nudges Start by +1.0s -> 5.5s.
        send_key(&ctx, &mut st, &mut ui_state, egui::Key::ArrowRight, true);
        assert!((ui_state.trim_start - 5.5).abs() < 1e-6);

        // O sets trim_end to cursor (moved to 12.0), clamping cleanly.
        ui_state.trim_cursor_sec = 12.0;
        send_key(&ctx, &mut st, &mut ui_state, egui::Key::O, false);
        assert!((ui_state.trim_end - 12.0).abs() < 1e-6);
        assert!(ui_state.trim_end_edited);
        assert_eq!(ui_state.trim_last_handle, 1);

        // ArrowLeft nudges End by -0.1s -> 11.9s.
        send_key(&ctx, &mut st, &mut ui_state, egui::Key::ArrowLeft, false);
        assert!((ui_state.trim_end - 11.9).abs() < 1e-6);

        // M adds a bookmark at trim_cursor_sec.
        send_key(&ctx, &mut st, &mut ui_state, egui::Key::M, false);
        assert_eq!(ui_state.trim_bookmarks.len(), 1);

        // Ignored while a TextEdit has keyboard focus.
        let mut text = String::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let r = ui.text_edit_singleline(&mut text);
            r.request_focus();
        });
        out.textures_delta.clear();
        ui_state.trim_cursor_sec = 7.0;
        let prev_start = ui_state.trim_start;
        send_key(&ctx, &mut st, &mut ui_state, egui::Key::I, false);
        assert_eq!(ui_state.trim_start, prev_start);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bulk_delete_returning_preserves_pinned_trim_target_and_prunes_stale_targets_on_rev() {
        let dir = std::env::temp_dir().join(format!("rec_bulk_prune_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        std::fs::create_dir_all(&rec_dir).unwrap();
        let pinned_file = rec_dir.join("keep.mkv");
        let gone_file = rec_dir.join("gone.mkv");
        std::fs::write(&pinned_file, b"keep").unwrap();
        std::fs::write(&gone_file, b"gone").unwrap();

        let cfg = Config {
            base_dir: Some(dir.clone()),
            output: crate::config::OutputConfig {
                record_dir: "recordings".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut st = RecState::make_test_state(dir.join("rec.toml"), cfg);
        st.refresh_library();
        st.toggle_pin_media(&pinned_file);

        let mut ui_state = UiState {
            trim_target: Some(pinned_file.clone()),
            rename_target: Some(gone_file.clone()),
            delete_confirm: Some(gone_file.clone()),
            ..Default::default()
        };

        let deleted = st.bulk_delete_media_returning(&[pinned_file.clone(), gone_file.clone()]);
        assert_eq!(deleted, vec![gone_file.clone()]);
        clear_deleted_ui_targets(&mut st, &mut ui_state, &deleted);
        // Pinned trim_target must stay open; deleted rename/delete_confirm targets cleared.
        assert_eq!(ui_state.trim_target.as_ref(), Some(&pinned_file));
        assert!(ui_state.rename_target.is_none());
        assert!(ui_state.delete_confirm.is_none());

        // External removal followed by library refresh prunes stale trim_target when rev advances.
        st.toggle_pin_media(&pinned_file);
        std::fs::remove_file(&pinned_file).unwrap();
        st.refresh_library();
        prune_stale_library_targets(&mut st, &mut ui_state);
        assert!(ui_state.trim_target.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn draw_handles_sub_minimum_and_nan_trim_duration_without_panicking() {
        let dir = std::env::temp_dir().join(format!("rec_trim_dur_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mkv");
        std::fs::write(&clip, b"data").unwrap();
        let mut st = RecState::make_test_state(dir.join("rec.toml"), Config::default());
        let ctx = egui::Context::default();
        let t = Tokens::dark_studio();

        for dur in [0.0, f64::NAN] {
            let mut ui_state = UiState {
                trim_target: Some(clip.clone()),
                trim_duration: Some(dur),
                trim_cursor_sec: f64::NAN,
                trim_start: 0.0,
                trim_end: 0.5,
                ..Default::default()
            };
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                draw(&mut st, &mut ui_state, &t, ui);
            });
            out.textures_delta.clear();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_keyboard_shortcuts_clamp_start_within_max_dur_when_end_exceeds_dur() {
        let dir = std::env::temp_dir().join(format!("rec_trim_clamp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mkv");
        std::fs::write(&clip, b"data").unwrap();
        let mut st = RecState::make_test_state(dir.join("rec.toml"), Config::default());
        let ctx = egui::Context::default();
        let mut ui_state = UiState {
            tab: Tab::Library,
            trim_target: Some(clip.clone()),
            trim_duration: Some(10.0),
            trim_cursor_sec: 50.0,
            trim_start: 2.0,
            trim_end: 25.0, // > max_dur (10.0)
            ..Default::default()
        };

        let mut out = ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::I,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                handle_trim_keyboard_shortcuts(ui.ctx(), &mut st, &mut ui_state);
            },
        );
        out.textures_delta.clear();
        assert!(
            (ui_state.trim_start - 9.9).abs() < 1e-6,
            "expected trim_start clamped to 9.9, got {}",
            ui_state.trim_start
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chained_mic_only_trim_compress_does_not_reselect_mic_in_compress_pass() {
        let ui_state = UiState {
            audio_track_select: AudioTrackSelect::MicOnly,
            export_track_balance_db: 4.0,
            export_normalize_lufs: true,
            trim_aspect: ExportAspect::VerticalCrop,
            trim_compress_mb: Some(10.0),
            ..Default::default()
        };

        let (trim_opts, chain) = trim_and_chain_export_options(&ui_state);
        assert_eq!(trim_opts.audio.track_select, AudioTrackSelect::MicOnly);
        let (mb, chain_opts) = chain.expect("chained compress options should be present");
        assert_eq!(mb, 10.0);
        assert_eq!(chain_opts.audio.track_select, AudioTrackSelect::All);
        assert_eq!(chain_opts.audio.track_balance_db, 0.0);
        assert!(chain_opts.audio.normalize_lufs);
        assert_eq!(chain_opts.aspect, ExportAspect::VerticalCrop);
    }
}
