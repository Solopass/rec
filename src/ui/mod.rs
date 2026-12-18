pub mod library;
pub mod navigation;
pub mod recorder;
pub mod settings;
pub mod state;
pub mod theme;
pub mod widgets;

use crate::gui::{ActiveKind, RecState};
use crate::ui::state::{Tab, ToastKind, UiState};
use crate::ui::theme::Tokens;
use eframe::egui::{self, CornerRadius, Margin, Stroke};
use std::time::{Duration, Instant};

pub fn draw(st: &mut RecState, ui_state: &mut UiState, ctx: &egui::Context, ui: &mut egui::Ui) {
    if ui_state.tab != Tab::Settings {
        ui_state.capturing_hotkey = None;
    }
    let t = Tokens::from_ui(&st.cfg.ui);

    navigation::draw_top_bar(st, ui_state, &t, ctx, ui);
    navigation::draw_nav_rail(st, ui_state, &t, ui);

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(t.surface)
                .inner_margin(Margin::same(16)),
        )
        .show(ui, |ui| {
            let max_w = 960.0_f32.min(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.set_max_width(max_w);
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                    match ui_state.tab {
                        Tab::Recorder => recorder::draw(st, ui_state, &t, ui),
                        Tab::Library => library::draw(st, ui_state, &t, ui),
                        Tab::Settings => settings::draw(st, ui_state, &t, ctx, ui),
                    }
                });
            });
        });

    draw_toasts(ui_state, &t, ctx);
}

fn draw_toasts(ui_state: &mut UiState, t: &Tokens, ctx: &egui::Context) {
    let now = Instant::now();
    ui_state.toasts.retain(|toast| toast.expires_at > now);
    if ui_state.toasts.is_empty() {
        return;
    }

    egui::Area::new(egui::Id::from(egui::ViewportId::ROOT).with("md3_toasts"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-18.0, -18.0))
        .show(ctx, |ui| {
            ui.vertical(|ui| {
                for toast in &ui_state.toasts {
                    let accent = match toast.kind {
                        ToastKind::Info => t.tertiary,
                        ToastKind::Success => t.success,
                        ToastKind::Warning => t.warning,
                        ToastKind::Error => t.error,
                    };
                    egui::Frame::new()
                        .fill(t.surface_container_high)
                        .stroke(Stroke::new(1.0, accent))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(&toast.message)
                                    .color(t.on_surface)
                                    .size(12.5),
                            );
                        });
                    ui.add_space(6.0);
                }
            });
        });
}

pub fn schedule_adaptive_repaint(
    ctx: &egui::Context,
    kind: ActiveKind,
    has_toasts: bool,
    meters_decaying: bool,
    minimized_to_tray: bool,
) {
    if minimized_to_tray {
        return;
    }
    if kind != ActiveKind::Idle || has_toasts || meters_decaying {
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}
