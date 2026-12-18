use crate::gui::{ActiveKind, RecState};
use crate::ui::state::{Tab, UiState};
use crate::ui::theme::Tokens;
use crate::ui::widgets;
use eframe::egui::{self, Color32, CornerRadius, Margin, Stroke};

pub fn status_badge_info(kind: ActiveKind, t: &Tokens) -> (&'static str, Color32) {
    match kind {
        ActiveKind::Idle => ("IDLE", t.muted),
        ActiveKind::Recording => ("RECORDING", t.primary),
        ActiveKind::Replay => ("REPLAY BUFFER", t.tertiary),
        ActiveKind::Streaming => ("STREAMING", Color32::from_rgb(186, 104, 200)),
    }
}

pub fn draw_top_bar(
    st: &mut RecState,
    ui_state: &mut UiState,
    t: &Tokens,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    egui::Panel::top("md3_top_bar")
        .frame(
            egui::Frame::new()
                .fill(t.surface_container)
                .stroke(Stroke::new(1.0, t.outline_variant))
                .inner_margin(Margin::symmetric(16, 10)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("rec")
                        .size(20.0)
                        .strong()
                        .color(t.on_surface),
                );
                ui.label(
                    egui::RichText::new("RX 9070 XT Studio")
                        .size(12.5)
                        .color(t.on_surface_variant),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if st.tray.is_some()
                        && widgets::filter_chip(ui, t, "Tray", false)
                            .on_hover_text("Minimize to system tray")
                            .clicked()
                    {
                        st.window_hidden = true;
                        st.exit_confirm_open = false;
                        ui_state.capturing_hotkey = None;
                        st.set_hotkeys_suspended(false);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }

                    let (label, color) = status_badge_info(st.kind, t);
                    widgets::status_pill(ui, t, label, color);
                });
            });
        });
}

pub fn switch_tab(st: &mut RecState, ui_state: &mut UiState, tab: Tab) {
    let prev = ui_state.tab;
    ui_state.tab = tab;
    if tab == Tab::Library {
        st.refresh_library();
    }
    if prev == Tab::Library && tab != Tab::Library {
        ui_state.delete_confirm = None;
        ui_state.bulk_delete_confirm = false;
        ui_state.rename_target = None;
        ui_state.rename_text.clear();
    }
}

pub fn draw_nav_rail(st: &mut RecState, ui_state: &mut UiState, t: &Tokens, ui: &mut egui::Ui) {
    let narrow = ui.ctx().content_rect().width() < 700.0;
    let expanded = ui_state.nav_expanded && !narrow;
    let rail_w = if expanded { 192.0 } else { 82.0 };

    egui::Panel::left("md3_nav_rail")
        .exact_size(rail_w)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(t.surface_container)
                .stroke(Stroke::new(1.0, t.outline_variant))
                .inner_margin(Margin::symmetric(10, 14)),
        )
        .show(ui, |ui| {
            ui.vertical(|ui| {
                if !narrow {
                    let toggle_lbl = if expanded { "<< Collapse" } else { ">>" };
                    if rail_item(ui, t, None, toggle_lbl, false, expanded).clicked() {
                        ui_state.nav_expanded = !ui_state.nav_expanded;
                        st.set_ui_layout_prefs(ui_state.nav_expanded, ui_state.log_open);
                    }
                    ui.add_space(8.0);
                }

                let nav_items = [
                    (Tab::Recorder, "Recorder"),
                    (Tab::Library, "Library"),
                    (Tab::Settings, "Settings"),
                ];

                for (tab, name) in nav_items {
                    let selected = ui_state.tab == tab;
                    if rail_item(ui, t, Some(tab), name, selected, expanded).clicked() {
                        switch_tab(st, ui_state, tab);
                    }
                    ui.add_space(6.0);
                }
            });
        });
}

fn rail_item(
    ui: &mut egui::Ui,
    t: &Tokens,
    icon: Option<Tab>,
    label: &str,
    selected: bool,
    expanded: bool,
) -> egui::Response {
    let w = ui.available_width().max(56.0);
    let h = if expanded || icon.is_none() {
        38.0
    } else {
        50.0
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            t.primary_container
        } else if response.hovered() {
            t.surface_container_high
        } else {
            Color32::TRANSPARENT
        };
        let stroke = if selected {
            Stroke::new(1.0, t.primary)
        } else {
            Stroke::NONE
        };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(12), fill);
        if stroke != Stroke::NONE {
            p.rect_stroke(
                rect,
                CornerRadius::same(12),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        let color = if selected {
            t.on_surface
        } else {
            t.on_surface_variant
        };
        let icon_color = if selected { t.primary } else { color };

        if let Some(tab) = icon {
            let icon_center = if expanded {
                egui::pos2(rect.left() + 20.0, rect.center().y)
            } else {
                egui::pos2(rect.center().x, rect.top() + 16.0)
            };
            draw_nav_icon(p, tab, icon_center, icon_color);
            let galley = p.layout_no_wrap(
                label.to_string(),
                egui::FontId::proportional(if expanded { 13.5 } else { 11.0 }),
                color,
            );
            let text_pos = if expanded {
                egui::pos2(rect.left() + 36.0, rect.center().y - galley.size().y * 0.5)
            } else {
                egui::pos2(
                    rect.center().x - galley.size().x * 0.5,
                    rect.bottom() - 18.0,
                )
            };
            p.galley(text_pos, galley, color);
        } else {
            let galley = p.layout_no_wrap(
                label.to_string(),
                egui::FontId::proportional(if expanded { 13.0 } else { 11.5 }),
                color,
            );
            let pos = egui::pos2(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            );
            p.galley(pos, galley, color);
        }
    }
    response
}

fn draw_nav_icon(p: &egui::Painter, tab: Tab, c: egui::Pos2, color: Color32) {
    match tab {
        Tab::Recorder => {
            p.circle_stroke(c, 6.5, Stroke::new(1.5, color));
            p.circle_filled(c, 3.2, color);
        }
        Tab::Library => {
            for dy in [-4.0_f32, 0.0, 4.0] {
                p.line_segment(
                    [
                        egui::pos2(c.x - 6.0, c.y + dy),
                        egui::pos2(c.x + 6.0, c.y + dy),
                    ],
                    Stroke::new(1.7, color),
                );
            }
        }
        Tab::Settings => {
            p.circle_stroke(c, 4.5, Stroke::new(1.6, color));
            for i in 0..4 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_2;
                let (s, cs) = ang.sin_cos();
                p.line_segment(
                    [
                        egui::pos2(c.x + cs * 5.0, c.y + s * 5.0),
                        egui::pos2(c.x + cs * 7.2, c.y + s * 7.2),
                    ],
                    Stroke::new(1.8, color),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_badge_maps_all_active_kinds() {
        let t = Tokens::dark_studio();
        assert_eq!(status_badge_info(ActiveKind::Idle, &t).0, "IDLE");
        assert_eq!(status_badge_info(ActiveKind::Recording, &t).0, "RECORDING");
        assert_eq!(status_badge_info(ActiveKind::Replay, &t).0, "REPLAY BUFFER");
        assert_eq!(status_badge_info(ActiveKind::Streaming, &t).0, "STREAMING");
    }
}
