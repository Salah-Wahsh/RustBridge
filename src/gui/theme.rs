use egui::{Color32, Stroke, Rounding, Visuals};

pub struct Theme;

impl Theme {
    pub const BG_PRIMARY: Color32 = Color32::from_rgb(17, 24, 39);      // Slate 900
    pub const BG_SECONDARY: Color32 = Color32::from_rgb(31, 41, 55);    // Slate 800
    pub const BG_TERTIARY: Color32 = Color32::from_rgb(55, 65, 81);     // Slate 700
    pub const BG_CARD: Color32 = Color32::from_rgb(24, 32, 47);         // Custom deep card

    pub const ACCENT_PRIMARY: Color32 = Color32::from_rgb(14, 165, 233); // Sky 500
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(56, 189, 248);   // Sky 400
    pub const ACCENT_GREEN: Color32 = Color32::from_rgb(52, 211, 153);   // Emerald 400
    pub const ACCENT_AMBER: Color32 = Color32::from_rgb(251, 191, 36);   // Amber 400
    pub const ACCENT_ROSE: Color32 = Color32::from_rgb(248, 113, 113);   // Rose 400

    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(243, 244, 246);  // Gray 100
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(156, 163, 175);    // Gray 400
    pub const TEXT_SUBTLE: Color32 = Color32::from_rgb(107, 114, 128);   // Gray 500

    pub const BORDER_COLOR: Color32 = Color32::from_rgb(51, 65, 85);    // Slate 700
    pub const BORDER_RADIUS: Rounding = Rounding::same(8.0);
    pub const CARD_RADIUS: Rounding = Rounding::same(10.0);

    pub fn apply(ctx: &egui::Context) {
        let mut visuals = Visuals::dark();
        visuals.panel_fill = Self::BG_PRIMARY;
        visuals.window_fill = Self::BG_SECONDARY;
        visuals.extreme_bg_color = Self::BG_PRIMARY;
        visuals.override_text_color = Some(Self::TEXT_PRIMARY);

        visuals.widgets.noninteractive.bg_fill = Self::BG_SECONDARY;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Self::BORDER_COLOR);
        visuals.widgets.noninteractive.rounding = Self::BORDER_RADIUS;

        visuals.widgets.inactive.bg_fill = Self::BG_CARD;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Self::BORDER_COLOR);
        visuals.widgets.inactive.rounding = Self::BORDER_RADIUS;

        visuals.widgets.hovered.bg_fill = Self::BG_TERTIARY;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Self::ACCENT_HOVER);
        visuals.widgets.hovered.rounding = Self::BORDER_RADIUS;

        visuals.widgets.active.bg_fill = Self::ACCENT_PRIMARY;
        visuals.widgets.active.rounding = Self::BORDER_RADIUS;

        ctx.set_visuals(visuals);
    }
}
