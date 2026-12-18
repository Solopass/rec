use crate::config::{UiAccent, UiConfig};
use eframe::egui::{self, Color32, CornerRadius, Stroke};

#[derive(Debug, Clone, Copy)]
pub struct Tokens {
    pub surface: Color32,
    pub surface_container: Color32,
    pub surface_container_high: Color32,
    pub on_surface: Color32,
    pub on_surface_variant: Color32,
    pub primary: Color32,
    pub on_primary: Color32,
    pub primary_container: Color32,
    pub tertiary: Color32,
    pub outline_variant: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub error: Color32,
    pub muted: Color32,
    pub compact: bool,
    pub is_light: bool,
}

impl Tokens {
    pub const fn dark_studio() -> Self {
        Self {
            surface: Color32::from_rgb(17, 19, 24),
            surface_container: Color32::from_rgb(26, 29, 36),
            surface_container_high: Color32::from_rgb(35, 39, 48),
            on_surface: Color32::from_rgb(232, 234, 240),
            on_surface_variant: Color32::from_rgb(154, 162, 178),
            primary: Color32::from_rgb(239, 83, 80),
            on_primary: Color32::from_rgb(255, 255, 255),
            primary_container: Color32::from_rgb(77, 29, 32),
            tertiary: Color32::from_rgb(77, 208, 225),
            outline_variant: Color32::from_rgb(52, 58, 70),
            success: Color32::from_rgb(102, 187, 106),
            warning: Color32::from_rgb(255, 183, 77),
            error: Color32::from_rgb(244, 67, 54),
            muted: Color32::from_rgb(110, 118, 132),
            compact: false,
            is_light: false,
        }
    }

    pub fn from_ui(cfg: &UiConfig) -> Self {
        let mut t = if cfg.light_mode {
            Self {
                surface: Color32::from_rgb(244, 245, 248),
                surface_container: Color32::from_rgb(255, 255, 255),
                surface_container_high: Color32::from_rgb(235, 238, 244),
                on_surface: Color32::from_rgb(24, 28, 36),
                on_surface_variant: Color32::from_rgb(92, 100, 116),
                primary: Color32::from_rgb(211, 47, 47),
                on_primary: Color32::from_rgb(255, 255, 255),
                primary_container: Color32::from_rgb(253, 222, 222),
                tertiary: Color32::from_rgb(0, 131, 143),
                outline_variant: Color32::from_rgb(208, 213, 222),
                success: Color32::from_rgb(46, 125, 50),
                warning: Color32::from_rgb(237, 108, 2),
                error: Color32::from_rgb(198, 40, 40),
                muted: Color32::from_rgb(130, 138, 152),
                compact: cfg.compact,
                is_light: true,
            }
        } else {
            let mut d = Self::dark_studio();
            d.compact = cfg.compact;
            d
        };

        let (primary, primary_container) = match (cfg.accent, cfg.light_mode) {
            (UiAccent::Crimson, false) => (
                Color32::from_rgb(239, 83, 80),
                Color32::from_rgb(77, 29, 32),
            ),
            (UiAccent::Crimson, true) => (
                Color32::from_rgb(211, 47, 47),
                Color32::from_rgb(253, 222, 222),
            ),
            (UiAccent::Teal, false) => (
                Color32::from_rgb(38, 198, 218),
                Color32::from_rgb(22, 68, 76),
            ),
            (UiAccent::Teal, true) => (
                Color32::from_rgb(0, 131, 143),
                Color32::from_rgb(214, 244, 248),
            ),
            (UiAccent::Violet, false) => (
                Color32::from_rgb(171, 71, 188),
                Color32::from_rgb(63, 29, 71),
            ),
            (UiAccent::Violet, true) => (
                Color32::from_rgb(123, 31, 162),
                Color32::from_rgb(241, 222, 249),
            ),
            (UiAccent::Amber, false) => (
                Color32::from_rgb(255, 167, 38),
                Color32::from_rgb(77, 52, 18),
            ),
            (UiAccent::Amber, true) => (
                Color32::from_rgb(230, 81, 0),
                Color32::from_rgb(255, 233, 212),
            ),
            (UiAccent::Emerald, false) => (
                Color32::from_rgb(102, 187, 106),
                Color32::from_rgb(28, 66, 32),
            ),
            (UiAccent::Emerald, true) => (
                Color32::from_rgb(46, 125, 50),
                Color32::from_rgb(220, 244, 222),
            ),
        };
        t.primary = primary;
        t.on_primary = crate::ui::widgets::contrasting_text(primary);
        t.primary_container = primary_container;
        t
    }
}

pub(crate) fn sanitized_ui_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(0.80, 1.75)
    } else {
        1.0
    }
}

pub fn apply_material_theme(ctx: &egui::Context, ui_cfg: &UiConfig) {
    let t = Tokens::from_ui(ui_cfg);
    let egui_theme = if ui_cfg.light_mode {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    };
    ctx.set_theme(egui_theme);
    let mut style = (*ctx.style_of(egui_theme)).clone();
    style.spacing.item_spacing = if ui_cfg.compact {
        egui::vec2(8.0, 5.0)
    } else {
        egui::vec2(10.0, 8.0)
    };
    style.spacing.button_padding = if ui_cfg.compact {
        egui::vec2(10.0, 6.0)
    } else {
        egui::vec2(14.0, 8.0)
    };
    style.spacing.interact_size.y = if ui_cfg.compact { 28.0 } else { 32.0 };

    let mut v = if ui_cfg.light_mode {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.window_fill = t.surface;
    v.panel_fill = t.surface;
    v.extreme_bg_color = if ui_cfg.light_mode {
        Color32::from_rgb(232, 235, 240)
    } else {
        Color32::from_rgb(12, 14, 18)
    };
    v.faint_bg_color = t.surface_container;
    v.widgets.noninteractive.bg_fill = t.surface_container;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.outline_variant);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, t.on_surface_variant);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(10);

    v.widgets.inactive.bg_fill = t.surface_container_high;
    v.widgets.inactive.weak_bg_fill = t.surface_container_high;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, t.outline_variant);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, t.on_surface);
    v.widgets.inactive.corner_radius = CornerRadius::same(10);

    v.widgets.hovered.bg_fill = if ui_cfg.light_mode {
        Color32::from_rgb(220, 224, 232)
    } else {
        Color32::from_rgb(46, 51, 62)
    };
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, t.tertiary);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, t.on_surface);
    v.widgets.hovered.corner_radius = CornerRadius::same(10);

    v.widgets.active.bg_fill = t.primary_container;
    v.widgets.active.bg_stroke = Stroke::new(1.0, t.primary);
    v.widgets.active.fg_stroke = Stroke::new(1.0, t.on_surface);
    v.widgets.active.corner_radius = CornerRadius::same(10);

    v.widgets.open.bg_fill = t.surface_container_high;
    v.widgets.open.weak_bg_fill = t.surface_container_high;
    v.widgets.open.bg_stroke = Stroke::new(1.0, t.tertiary);
    v.widgets.open.fg_stroke = Stroke::new(1.0, t.on_surface);
    v.widgets.open.corner_radius = CornerRadius::same(10);

    v.selection.bg_fill = t.primary_container;
    v.selection.stroke = Stroke::new(1.0, t.primary);

    style.visuals = v;
    ctx.set_style_of(egui_theme, style);
    ctx.set_zoom_factor(sanitized_ui_scale(ui_cfg.scale));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_material_theme_sanitizes_non_finite_scale() {
        assert_eq!(sanitized_ui_scale(f32::NAN), 1.0);
        assert_eq!(sanitized_ui_scale(f32::INFINITY), 1.0);
        assert_eq!(sanitized_ui_scale(f32::NEG_INFINITY), 1.0);
        assert_eq!(sanitized_ui_scale(0.5), 0.80);
        assert_eq!(sanitized_ui_scale(3.0), 1.75);
        assert_eq!(sanitized_ui_scale(1.25), 1.25);

        let ctx = egui::Context::default();
        let cfg = UiConfig {
            scale: f32::NAN,
            ..Default::default()
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            apply_material_theme(ui.ctx(), &cfg);
        });
        out.textures_delta.clear();
        assert_eq!(ctx.zoom_factor(), 1.0);

        let cfg_valid = UiConfig {
            scale: 1.25,
            ..Default::default()
        };
        let mut out2 = ctx.run_ui(egui::RawInput::default(), |ui| {
            apply_material_theme(ui.ctx(), &cfg_valid);
        });
        out2.textures_delta.clear();
        let mut out3 = ctx.run_ui(egui::RawInput::default(), |_ui| {});
        out3.textures_delta.clear();
        assert_eq!(ctx.zoom_factor(), 1.25);
    }
}
