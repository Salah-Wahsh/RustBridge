use crate::core::lockdown::DeviceInfo;
use crate::gui::theme::Theme;
use egui::{ProgressBar, RichText, Ui};

fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes >= (GIB as u64) {
        format!("{:.1} GB", (bytes as f64) / GIB)
    } else {
        format!("{:.1} MB", (bytes as f64) / MIB)
    }
}

pub fn render_device_card(ui: &mut Ui, info: &DeviceInfo) {
    egui::Frame::none()
        .fill(Theme::BG_CARD)
        .stroke(egui::Stroke::new(1.0_f32, Theme::BORDER_COLOR))
        .rounding(Theme::CARD_RADIUS)
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                // Device Icon & Name
                ui.label(RichText::new("📱").size(24.0));
                ui.vertical(|ui| {
                    ui.label(RichText::new(&info.device_name).strong().size(14.0));
                    ui.label(
                        RichText::new(format!(
                            "{} • iOS {}",
                            info.product_type, info.product_version
                        ))
                        .size(11.0)
                        .color(Theme::TEXT_MUTED),
                    );
                });

                ui.add_space(20.0);

                // Battery Gauge
                if let Some(pct) = info.battery_capacity {
                    let is_charging = info.battery_is_charging.unwrap_or(false);
                    let (icon, color) = if pct <= 20 {
                        ("🪫", Theme::ACCENT_AMBER)
                    } else {
                        ("🔋", Theme::ACCENT_GREEN)
                    };
                    let text = if is_charging {
                        format!("{} {}% ⚡", icon, pct)
                    } else {
                        format!("{} {}%", icon, pct)
                    };
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Battery")
                                .size(10.0)
                                .color(Theme::TEXT_SUBTLE),
                        );
                        ui.label(RichText::new(text).strong().size(13.0).color(color));
                    });
                }

                ui.add_space(20.0);

                // Storage Gauge
                if let (Some(total), Some(free)) = (info.total_disk_bytes, info.free_disk_bytes) {
                    let used = total.saturating_sub(free);
                    let frac = if total > 0 {
                        (used as f32) / (total as f32)
                    } else {
                        0.0
                    };
                    let label = format!("{} free of {}", format_bytes(free), format_bytes(total));

                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Storage")
                                    .size(10.0)
                                    .color(Theme::TEXT_SUBTLE),
                            );
                            ui.label(RichText::new(label).size(10.0).color(Theme::TEXT_MUTED));
                        });
                        ui.add(
                            ProgressBar::new(frac)
                                .desired_width(160.0)
                                .fill(if frac > 0.9 {
                                    Theme::ACCENT_ROSE
                                } else {
                                    Theme::ACCENT_PRIMARY
                                }),
                        );
                    });
                }
            });
        });
}
