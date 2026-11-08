use egui::{RichText, Ui};
use crate::gui::theme::Theme;

pub fn render_header(
    ui: &mut Ui,
    is_connected: bool,
    device_name: Option<&str>,
    on_refresh: impl FnOnce(),
    on_disconnect: impl FnOnce(),
) {
    ui.horizontal(|ui| {
        // App Title & Logo
        ui.horizontal(|ui| {
            ui.label(RichText::new("⚡").color(Theme::ACCENT_PRIMARY).size(22.0));
            ui.label(RichText::new("RustBridge").strong().size(18.0).color(Theme::TEXT_PRIMARY));
            ui.label(RichText::new("v0.1.0").size(11.0).color(Theme::TEXT_SUBTLE));
        });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if is_connected {
                if ui.button(RichText::new("⏏ Eject").size(13.0).color(Theme::ACCENT_ROSE)).clicked() {
                    on_disconnect();
                }

                if ui.button(RichText::new("🔄 Refresh").size(13.0).color(Theme::TEXT_MUTED)).clicked() {
                    on_refresh();
                }

                // Connected badge
                ui.scope(|ui| {
                    let text = format!("● {}", device_name.unwrap_or("iPhone Connected"));
                    ui.label(
                        RichText::new(text)
                            .color(Theme::ACCENT_GREEN)
                            .strong()
                            .size(13.0),
                    );
                });
            } else {
                if ui.button(RichText::new("🔌 Scan for iPhone").size(13.0).color(Theme::ACCENT_PRIMARY)).clicked() {
                    on_refresh();
                }

                ui.scope(|ui| {
                    ui.label(
                        RichText::new("○ No Device Connected")
                            .color(Theme::TEXT_SUBTLE)
                            .size(13.0),
                    );
                });
            }
        });
    });
}
