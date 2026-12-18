use crate::ui::theme::Tokens;
use eframe::egui::{
    self, Color32, CornerRadius, Margin, Pos2, Rect, Response, Sense, Stroke, Vec2,
};
use std::collections::VecDeque;

pub fn card<R>(
    ui: &mut egui::Ui,
    t: &Tokens,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let pad = if t.compact { 10 } else { 16 };
    let radius = if t.compact { 12 } else { 16 };
    egui::Frame::new()
        .fill(t.surface_container)
        .stroke(Stroke::new(1.0, t.outline_variant))
        .corner_radius(CornerRadius::same(radius))
        .inner_margin(Margin::same(pad))
        .show(ui, add_contents)
}

pub fn contrasting_text(bg: Color32) -> Color32 {
    let lum = 0.2126 * (bg.r() as f32 / 255.0)
        + 0.7152 * (bg.g() as f32 / 255.0)
        + 0.0722 * (bg.b() as f32 / 255.0);
    if lum > 0.50 {
        Color32::from_rgb(17, 19, 24)
    } else {
        Color32::WHITE
    }
}

pub fn pill_button(
    ui: &mut egui::Ui,
    t: &Tokens,
    label: &str,
    accent: Option<Color32>,
    enabled: bool,
) -> Response {
    let enabled = enabled && ui.is_enabled();
    let mut fill = if !enabled {
        t.surface_container_high
    } else {
        accent.unwrap_or(t.surface_container_high)
    };
    let text_color = if !enabled {
        t.muted
    } else if accent.is_some() {
        contrasting_text(fill)
    } else {
        t.on_surface
    };
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(13.5),
        text_color,
    );
    let h = if t.compact { 34.0 } else { 40.0 };
    let desired = Vec2::new((galley.size().x + 26.0).max(76.0), h);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(desired, sense);

    if ui.is_rect_visible(rect) {
        let state_overlay = if t.is_light {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        if enabled && response.is_pointer_button_down_on() {
            fill = blend_overlay(fill, state_overlay, 0.12);
        } else if enabled && response.hovered() {
            fill = blend_overlay(fill, state_overlay, 0.08);
        }
        let stroke = if response.has_focus() && enabled {
            Stroke::new(2.0, t.tertiary)
        } else if accent.is_none() || !enabled {
            Stroke::new(1.0, t.outline_variant)
        } else {
            Stroke::NONE
        };
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(20), fill);
        if stroke != Stroke::NONE {
            painter.rect_stroke(
                rect,
                CornerRadius::same(20),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        let text_pos = Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, text_color);
    }

    response
}

pub fn filter_chip(ui: &mut egui::Ui, t: &Tokens, label: &str, selected: bool) -> Response {
    let enabled = ui.is_enabled();
    let text_color = if !enabled {
        t.muted
    } else if selected {
        t.on_surface
    } else {
        t.on_surface_variant
    };
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(12.5),
        text_color,
    );
    let desired = Vec2::new((galley.size().x + 22.0).max(52.0), 32.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(desired, sense);
    if ui.is_rect_visible(rect) {
        let mut fill = if !enabled {
            t.surface_container
        } else if selected {
            t.primary_container
        } else {
            t.surface_container_high
        };
        let state_overlay = if t.is_light {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        if enabled && response.is_pointer_button_down_on() {
            fill = blend_overlay(fill, state_overlay, 0.12);
        } else if enabled && response.hovered() {
            fill = blend_overlay(fill, state_overlay, 0.08);
        }
        let stroke = if !enabled {
            Stroke::new(1.0, t.outline_variant)
        } else if selected {
            Stroke::new(1.0, t.primary)
        } else {
            Stroke::new(1.0, t.outline_variant)
        };
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(8), fill);
        painter.rect_stroke(
            rect,
            CornerRadius::same(8),
            stroke,
            egui::StrokeKind::Inside,
        );
        let text_pos = Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, text_color);
    }
    response
}

pub fn md_switch(ui: &mut egui::Ui, t: &Tokens, on: &mut bool, enabled: bool) -> Response {
    let enabled = enabled && ui.is_enabled();
    let desired = Vec2::new(46.0, 26.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(desired, sense);
    if response.clicked() && enabled {
        *on = !*on;
        response.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let anim = ui.ctx().animate_bool_responsive(response.id, *on);
        let track_fill = if !enabled {
            t.surface_container_high
        } else if *on {
            t.primary
        } else {
            t.surface_container_high
        };
        let border = if response.has_focus() && enabled {
            Stroke::new(2.0, t.tertiary)
        } else if *on && enabled {
            Stroke::NONE
        } else {
            Stroke::new(1.0, t.outline_variant)
        };
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(13), track_fill);
        if border != Stroke::NONE {
            painter.rect_stroke(
                rect,
                CornerRadius::same(13),
                border,
                egui::StrokeKind::Inside,
            );
        }
        let thumb_x = egui::lerp(rect.left() + 13.0..=rect.right() - 13.0, anim);
        let thumb_r = if *on { 9.0 } else { 7.5 };
        let thumb_color = if !enabled {
            t.muted
        } else if *on {
            t.on_primary
        } else {
            t.on_surface_variant
        };
        painter.circle_filled(Pos2::new(thumb_x, rect.center().y), thumb_r, thumb_color);
    }
    response
}

pub fn status_pill(ui: &mut egui::Ui, t: &Tokens, label: &str, color: Color32) {
    egui::Frame::new()
        .fill(blend_overlay(t.surface_container_high, color, 0.22))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter().circle_filled(dot_rect.center(), 4.0, color);
                ui.label(
                    egui::RichText::new(label)
                        .color(t.on_surface)
                        .strong()
                        .size(12.0),
                );
            });
        });
}

pub fn db_to_frac(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

pub fn meter_zone_color(db: f32, t: &Tokens) -> Color32 {
    if db >= -6.0 {
        t.error
    } else if db >= -18.0 {
        t.warning
    } else {
        t.success
    }
}

pub fn audio_meter(
    ui: &mut egui::Ui,
    t: &Tokens,
    label: &str,
    level_db: f32,
    peak_db: f32,
    clipping: bool,
    muted: bool,
) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(label)
                .color(t.on_surface_variant)
                .size(12.5),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let readout = if muted {
                format!("MUTED ({level_db:>5.1} dB)")
            } else if clipping {
                format!("CLIP  ({level_db:>5.1} dB)")
            } else {
                format!("{level_db:>5.1} dB")
            };
            let color = if muted {
                t.muted
            } else if clipping {
                t.error
            } else {
                t.on_surface
            };
            ui.monospace(egui::RichText::new(readout).color(color).size(12.0));
        });
    });

    let desired = Vec2::new(ui.available_width().max(120.0), 10.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(5), t.surface);
        let frac = db_to_frac(level_db);
        if frac > 0.0 {
            let fill_w = rect.width() * frac;
            let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
            let bar_color = if muted {
                t.muted
            } else {
                meter_zone_color(level_db, t)
            };
            p.rect_filled(fill_rect, CornerRadius::same(5), bar_color);
        }
        let peak_frac = db_to_frac(peak_db);
        if peak_frac > 0.01 {
            let px = (rect.left() + rect.width() * peak_frac).clamp(
                rect.left() + 1.0,
                (rect.right() - 1.0).max(rect.left() + 1.0),
            );
            p.line_segment(
                [
                    Pos2::new(px, rect.top() + 1.0),
                    Pos2::new(px, rect.bottom() - 1.0),
                ],
                Stroke::new(2.0, if muted { t.muted } else { t.on_surface }),
            );
        }
    }
}

pub fn sparkline(ui: &mut egui::Ui, t: &Tokens, values: &VecDeque<f32>, color: Color32) {
    let desired = Vec2::new(ui.available_width().max(80.0), 28.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), t.surface);
    let finite: Vec<f32> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.len() < 2 {
        return;
    }
    let min_v = finite.iter().copied().fold(f32::INFINITY, f32::min);
    let max_v = finite.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let flat = (max_v - min_v) < 1e-3;
    let span = (max_v - min_v).max(1e-3);
    let n = (finite.len() - 1) as f32;
    let pts: Vec<Pos2> = finite
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.left() + (i as f32 / n) * rect.width();
            let norm = if flat {
                0.5
            } else {
                ((v - min_v) / span).clamp(0.0, 1.0)
            };
            let y = rect.bottom() - 2.0 - norm * (rect.height() - 4.0);
            Pos2::new(x, y)
        })
        .collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.5, color)));
}

pub fn format_trim_time(secs: f64) -> String {
    let s = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
    let total_tenths = (s * 10.0).round() as u64;
    let tenths = total_tenths % 10;
    let total_secs = total_tenths / 10;
    let hrs = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let rem_s = total_secs % 60;
    if hrs > 0 {
        format!("{hrs}:{mins:02}:{rem_s:02}.{tenths}")
    } else {
        format!("{mins:02}:{rem_s:02}.{tenths}")
    }
}

pub struct TrimBarOutput {
    pub end_changed: bool,
    pub clicked_bookmark: Option<usize>,
}

/// Compute a clamped `[start, end]` window centered around `bookmark_s` (`±half_window_s`).
pub fn bookmark_window(bookmark_s: f64, duration_s: Option<f64>, half_window_s: f64) -> (f64, f64) {
    let bm = if bookmark_s.is_finite() {
        bookmark_s.max(0.0)
    } else {
        0.0
    };
    let half = if half_window_s.is_finite() {
        half_window_s.max(0.1)
    } else {
        0.1
    };
    let raw_start = (bm - half).max(0.0);
    let raw_end = bm + half;
    if let Some(dur) = duration_s.filter(|d| d.is_finite() && *d > 0.1) {
        let end_raw = raw_end.min(dur);
        let min_span = 0.1_f64.min(dur * 0.5);
        let start_raw = raw_start.min((end_raw - min_span).max(0.0));
        let mut s = (start_raw * 10.0).round() / 10.0;
        let mut e = ((end_raw * 10.0).round() / 10.0).min(dur);
        if e <= s {
            if s + 0.1 <= dur {
                e = (((s + 0.1) * 10.0).round() / 10.0).min(dur);
            } else {
                s = ((e - 0.1).max(0.0) * 10.0).round() / 10.0;
            }
            if e <= s {
                s = (e - min_span).max(0.0);
            }
        }
        (s, e)
    } else {
        (
            (raw_start * 10.0).round() / 10.0,
            (raw_end * 10.0).round() / 10.0,
        )
    }
}

/// Interactive dual-handle range bar for `[start, end]` within `[0.0, duration]`,
/// with clickable bookmark markers rendered above the track.
#[allow(clippy::too_many_arguments)]
pub fn trim_range_bar(
    ui: &mut egui::Ui,
    t: &Tokens,
    start: &mut f64,
    end: &mut f64,
    duration: f64,
    bookmarks: &[crate::session::Bookmark],
    selected_bookmark: Option<usize>,
    waveform: &[f32],
) -> TrimBarOutput {
    let dur = if duration.is_finite() && duration > 0.1 {
        duration
    } else {
        return TrimBarOutput {
            end_changed: false,
            clicked_bookmark: None,
        };
    };
    let min_span = 0.1_f64.min(dur * 0.5);
    let max_start = (dur - min_span).max(0.0);
    let safe_start = if start.is_finite() { *start } else { 0.0 };
    let safe_end = if end.is_finite() { *end } else { dur };
    let vis_start = safe_start.clamp(0.0, max_start);
    let vis_end = safe_end.clamp((vis_start + min_span).min(dur), dur);

    let desired = Vec2::new(ui.available_width().max(180.0), 42.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());
    let pad_x = 8.0_f32;
    let track_center_y = rect.top() + 24.0;
    let track = Rect::from_min_max(
        Pos2::new(rect.left() + pad_x, track_center_y - 8.0),
        Pos2::new(
            (rect.right() - pad_x).max(rect.left() + pad_x + 1.0),
            track_center_y + 8.0,
        ),
    );

    let to_x = |sec: f64| -> f32 {
        let frac = (sec / dur).clamp(0.0, 1.0) as f32;
        track.left() + frac * track.width()
    };
    let x_start = to_x(vis_start);
    let x_end = to_x(vis_end);

    let mut end_changed = false;
    let mut clicked_bookmark = None;
    let active_id = response.id.with("trim_handle");
    let bm_press_id = response.id.with("trim_bm_press");

    let hit_bookmark = |pos: Pos2| -> Option<usize> {
        if pos.y > track.top() + 4.0 {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        for (i, bm) in bookmarks.iter().enumerate() {
            if (0.0..=dur + 2.0).contains(&bm.time_s) {
                let d = (pos.x - to_x(bm.time_s.clamp(0.0, dur))).abs();
                if d <= 9.0 && best.is_none_or(|(_, bd)| d < bd) {
                    best = Some((i, d));
                }
            }
        }
        best.map(|(idx, _)| idx)
    };

    if response.drag_started() {
        let bm_hit = response.interact_pointer_pos().and_then(hit_bookmark);
        ui.data_mut(|d| {
            d.insert_temp(bm_press_id, bm_hit.is_some());
            if bm_hit.is_none()
                && let Some(pos) = response.interact_pointer_pos()
            {
                let pick = if (pos.x - x_start).abs() <= (pos.x - x_end).abs() {
                    0u8
                } else {
                    1u8
                };
                d.insert_temp(active_id, pick);
            }
        });
        if let Some(idx) = bm_hit {
            clicked_bookmark = Some(idx);
        }
    }

    if response.clicked()
        && let Some(pos) = response.interact_pointer_pos()
        && let Some(idx) = hit_bookmark(pos)
    {
        clicked_bookmark = Some(idx);
    } else if (response.dragged() || response.clicked())
        && !ui.data(|d| d.get_temp::<bool>(bm_press_id).unwrap_or(false))
        && let Some(pos) = response.interact_pointer_pos()
    {
        if response.clicked() {
            let pick = if (pos.x - x_start).abs() <= (pos.x - x_end).abs() {
                0u8
            } else {
                1u8
            };
            ui.data_mut(|d| d.insert_temp(active_id, pick));
        }
        let handle = ui.data(|d| d.get_temp::<u8>(active_id)).unwrap_or(1);
        let frac = ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64;
        let sec = (frac * dur * 10.0).round() / 10.0;
        if handle == 0 {
            let next = sec.clamp(0.0, (vis_end - min_span).max(0.0));
            if !start.is_finite() || (next - *start).abs() > 1e-6 {
                *start = next;
            }
            if !end.is_finite() || *end < (next + min_span).min(dur) || *end > dur {
                *end = vis_end;
                end_changed = true;
            }
        } else {
            let next = sec.clamp((vis_start + min_span).min(dur), dur);
            if !end.is_finite() || (next - *end).abs() > 1e-6 {
                *end = next;
                end_changed = true;
            }
            if !start.is_finite() || *start < 0.0 || *start > (next - min_span).max(0.0) {
                *start = vis_start;
            }
        }
    }

    if !response.dragged() {
        ui.data_mut(|d| d.insert_temp(bm_press_id, false));
    }

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(track, CornerRadius::same(4), t.surface);
        let cur_start = if start.is_finite() { *start } else { 0.0 };
        let cur_end = if end.is_finite() { *end } else { dur };
        let paint_start = cur_start.clamp(0.0, max_start);
        let paint_end = cur_end.clamp((paint_start + min_span).min(dur), dur);
        let sx = to_x(paint_start);
        let ex = to_x(paint_end);
        let sel_rect =
            Rect::from_min_max(Pos2::new(sx, track.top()), Pos2::new(ex, track.bottom()));
        let sel_fill = if waveform.is_empty() {
            t.primary
        } else {
            blend_overlay(t.primary, t.surface, 0.45)
        };
        p.rect_filled(sel_rect, CornerRadius::same(4), sel_fill);

        if !waveform.is_empty() {
            let bins = waveform.len();
            let bin_w = (track.width() / bins as f32).max(1.0);
            let bar_w = (bin_w * 0.65).clamp(1.0, 3.0);
            let max_half_h = (track.height() * 0.44).max(1.0);
            let active_bar_color = blend_overlay(t.primary, Color32::WHITE, 0.65);
            let muted_bar_color = blend_overlay(t.on_surface_variant, t.surface, 0.55);
            for (i, &peak) in waveform.iter().enumerate() {
                let bx = track.left() + ((i as f32 + 0.5) / bins as f32) * track.width();
                let half_h = (peak.clamp(0.0, 1.0) * max_half_h).max(1.0);
                let color = if bx >= sx && bx <= ex {
                    active_bar_color
                } else {
                    muted_bar_color
                };
                p.line_segment(
                    [
                        Pos2::new(bx, track.center().y - half_h),
                        Pos2::new(bx, track.center().y + half_h),
                    ],
                    Stroke::new(bar_w, color),
                );
            }
        }

        for (i, bm) in bookmarks.iter().enumerate() {
            if !(0.0..=dur + 2.0).contains(&bm.time_s) {
                continue;
            }
            let bx = to_x(bm.time_s.clamp(0.0, dur));
            let is_sel = selected_bookmark == Some(i);
            let marker_color = if is_sel {
                t.warning
            } else {
                blend_overlay(t.warning, t.surface_container_high, 0.35)
            };
            p.line_segment(
                [
                    Pos2::new(bx, rect.top() + 10.0),
                    Pos2::new(bx, track.bottom() + 2.0),
                ],
                Stroke::new(if is_sel { 2.0 } else { 1.5 }, marker_color),
            );
            let cy = rect.top() + 7.0;
            let d = if is_sel { 5.0 } else { 3.5 };
            p.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(bx, cy - d),
                    Pos2::new(bx + d, cy),
                    Pos2::new(bx, cy + d),
                    Pos2::new(bx - d, cy),
                ],
                marker_color,
                Stroke::new(1.0, t.surface),
            ));
        }

        let r = 7.0_f32;
        p.circle(
            Pos2::new(sx, track.center().y),
            r,
            t.on_primary,
            Stroke::new(2.0, t.primary),
        );
        p.circle(
            Pos2::new(ex, track.center().y),
            r,
            t.on_primary,
            Stroke::new(2.0, t.tertiary),
        );
    }

    if let Some(hover_pos) = response.hover_pos()
        && let Some(idx) = hit_bookmark(hover_pos)
        && let Some(bm) = bookmarks.get(idx)
    {
        let ts = format_trim_time(bm.time_s);
        let tip = if bm.label.is_empty() {
            format!("Bookmark {ts}")
        } else {
            format!("{ts} — {}", bm.label)
        };
        response.on_hover_text(tip);
    }

    TrimBarOutput {
        end_changed,
        clicked_bookmark,
    }
}

fn blend_overlay(base: Color32, overlay: Color32, alpha: f32) -> Color32 {
    let inv = 1.0 - alpha;
    Color32::from_rgb(
        (base.r() as f32 * inv + overlay.r() as f32 * alpha).round() as u8,
        (base.g() as f32 * inv + overlay.g() as f32 * alpha).round() as u8,
        (base.b() as f32 * inv + overlay.b() as f32 * alpha).round() as u8,
    )
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_mapping_and_zones_match_spec() {
        let t = Tokens::dark_studio();
        assert!((db_to_frac(-60.0) - 0.0).abs() < 1e-6);
        assert!((db_to_frac(-30.0) - 0.5).abs() < 1e-6);
        assert!((db_to_frac(0.0) - 1.0).abs() < 1e-6);
        assert_eq!(db_to_frac(f32::NAN), 0.0);
        assert_eq!(meter_zone_color(-25.0, &t), t.success);
        assert_eq!(meter_zone_color(-12.0, &t), t.warning);
        assert_eq!(meter_zone_color(-3.0, &t), t.error);
    }

    #[test]
    fn contrasting_text_picks_dark_for_bright_accents_and_white_for_dark() {
        let t = Tokens::dark_studio();
        assert_eq!(contrasting_text(t.tertiary), Color32::from_rgb(17, 19, 24));
        assert_eq!(contrasting_text(t.warning), Color32::from_rgb(17, 19, 24));
        assert_eq!(contrasting_text(t.success), Color32::from_rgb(17, 19, 24));
        assert_eq!(contrasting_text(t.primary), Color32::WHITE);
    }

    #[test]
    fn format_trim_time_formats_minutes_and_hours() {
        assert_eq!(format_trim_time(0.0), "00:00.0");
        assert_eq!(format_trim_time(65.4), "01:05.4");
        assert_eq!(format_trim_time(3661.2), "1:01:01.2");
    }

    #[test]
    fn bookmark_window_clamps_to_bounds() {
        assert_eq!(bookmark_window(5.0, Some(60.0), 15.0), (0.0, 20.0));
        assert_eq!(bookmark_window(30.0, Some(60.0), 15.0), (15.0, 45.0));
        assert_eq!(bookmark_window(55.0, Some(60.0), 15.0), (40.0, 60.0));
        assert_eq!(bookmark_window(20.0, None, 15.0), (5.0, 35.0));
        // Short clip (0.14s) still yields strictly non-zero window s < e after 0.1s rounding.
        let (s, e) = bookmark_window(0.05, Some(0.14), 0.01);
        assert!(e > s && e <= 0.14, "got ({s}, {e})");

        // Rounding end up past dur must still clamp e <= dur with s < e.
        let (s1, e1) = bookmark_window(10.06, Some(10.06), 15.0);
        assert!(e1 <= 10.06 && s1 < e1, "got ({s1}, {e1})");

        let (s2, e2) = bookmark_window(0.16, Some(0.16), 0.1);
        assert!(e2 <= 0.16 && s2 < e2, "got ({s2}, {e2})");
    }

    #[test]
    fn trim_range_bar_handles_nan_bounds_without_panicking() {
        let ctx = egui::Context::default();
        let t = Tokens::dark_studio();
        let mut start = f64::NAN;
        let mut end = f64::INFINITY;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            trim_range_bar(ui, &t, &mut start, &mut end, 30.0, &[], None, &[]);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn trim_range_bar_syncs_end_when_dragging_start_after_invalid_numeric_input() {
        let ctx = egui::Context::default();
        let t = Tokens::dark_studio();
        let mut start = 20.0;
        let mut end = 10.0; // invalid: Start >= End
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 120.0));

        let run_bar = |start: &mut f64, end: &mut f64, mut input: egui::RawInput| {
            input.screen_rect = Some(screen);
            let mut bar_out = TrimBarOutput {
                end_changed: false,
                clicked_bookmark: None,
            };
            let mut out = ctx.run_ui(input, |ui| {
                bar_out = trim_range_bar(ui, &t, start, end, 30.0, &[], None, &[]);
            });
            out.textures_delta.clear();
            (out, bar_out)
        };

        let (out0, _) = run_bar(&mut start, &mut end, egui::RawInput::default());
        let start_center = out0
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Circle(c) = &s.shape
                    && c.stroke.color == t.primary
                {
                    Some(c.center)
                } else {
                    None
                }
            })
            .expect("Start handle circle should render");

        // Press just left of Start handle (closer to Start than End), then drag left to ~15s.
        let press_pos = egui::pos2(start_center.x - 2.0, start_center.y);
        let drag_pos = egui::pos2(start_center.x - 60.0, start_center.y);

        let _ = run_bar(
            &mut start,
            &mut end,
            egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(press_pos),
                    egui::Event::PointerButton {
                        pos: press_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
        );
        let (_, drag_out) = run_bar(
            &mut start,
            &mut end,
            egui::RawInput {
                events: vec![egui::Event::PointerMoved(drag_pos)],
                ..Default::default()
            },
        );
        let _ = run_bar(
            &mut start,
            &mut end,
            egui::RawInput {
                events: vec![egui::Event::PointerButton {
                    pos: drag_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
        );

        assert!(start < 20.0, "expected start to move left, got {start}");
        assert!(end > start, "expected end > start, got ({start}, {end})");
        assert!(
            (end - 20.1).abs() < 1e-6,
            "expected end synced to 20.1, got {end}"
        );
        assert!(drag_out.end_changed);
    }

    #[test]
    fn trim_range_bar_clamps_end_above_dur_when_dragging_start() {
        let ctx = egui::Context::default();
        let t = Tokens::dark_studio();
        let dur = 30.0;
        let mut start = 5.0;
        let mut end = 45.0; // out-of-range: > dur
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 120.0));

        let run_bar = |start: &mut f64, end: &mut f64, mut input: egui::RawInput| {
            input.screen_rect = Some(screen);
            let mut bar_out = TrimBarOutput {
                end_changed: false,
                clicked_bookmark: None,
            };
            let mut out = ctx.run_ui(input, |ui| {
                bar_out = trim_range_bar(ui, &t, start, end, dur, &[], None, &[]);
            });
            out.textures_delta.clear();
            (out, bar_out)
        };

        let (out0, _) = run_bar(&mut start, &mut end, egui::RawInput::default());
        let start_center = out0
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Circle(c) = &s.shape
                    && c.stroke.color == t.primary
                {
                    Some(c.center)
                } else {
                    None
                }
            })
            .expect("Start handle circle should render");

        let press_pos = egui::pos2(start_center.x + 2.0, start_center.y);
        let drag_pos = egui::pos2(start_center.x + 40.0, start_center.y);

        let _ = run_bar(
            &mut start,
            &mut end,
            egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(press_pos),
                    egui::Event::PointerButton {
                        pos: press_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
        );
        let (_, drag_out) = run_bar(
            &mut start,
            &mut end,
            egui::RawInput {
                events: vec![egui::Event::PointerMoved(drag_pos)],
                ..Default::default()
            },
        );

        assert!(end <= dur, "expected end <= {dur}, got {end}");
        assert!(drag_out.end_changed);
    }
}
