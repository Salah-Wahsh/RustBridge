use egui::{ComboBox, RichText, Ui};

use crate::core::usbmux::UsbDevice;
use crate::gui::theme::Theme;

pub struct HeaderAction {
    pub refresh: bool,
    pub disconnect: bool,
    pub select_udid: Option<String>,
}

pub fn render_header(
    ui: &mut Ui,
    is_connected: bool,
    is_connecting: bool,
    device_name: Option<&str>,
    selected_udid: Option<&str>,
    attached_devices: &[UsbDevice],
) -> HeaderAction {
    let mut action = HeaderAction {
        refresh: false,
        disconnect: false,
        select_udid: None,
    };

    ui.horizontal(|ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("⚡").color(Theme::ACCENT_PRIMARY).size(22.0));
            ui.label(
                RichText::new("RustBridge")
                    .strong()
                    .size(18.0)
                    .color(Theme::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                    .size(11.0)
                    .color(Theme::TEXT_SUBTLE),
            );
        });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if is_connected {
                if ui
                    .button(
                        RichText::new("⏏ Eject")
                            .size(13.0)
                            .color(Theme::ACCENT_ROSE),
                    )
                    .clicked()
                {
                    action.disconnect = true;
                }

                if ui
                    .add_enabled(
                        !is_connecting,
                        egui::Button::new(
                            RichText::new("🔄 Refresh")
                                .size(13.0)
                                .color(Theme::TEXT_MUTED),
                        ),
                    )
                    .clicked()
                {
                    action.refresh = true;
                }

                if attached_devices.len() > 1 {
                    let current_label = device_name
                        .map(|n| format!("● {n}"))
                        .unwrap_or_else(|| "Select device".to_string());
                    ComboBox::from_id_salt("device_selector")
                        .selected_text(
                            RichText::new(current_label)
                                .color(Theme::ACCENT_GREEN)
                                .strong(),
                        )
                        .show_ui(ui, |ui| {
                            for dev in attached_devices {
                                let is_sel = selected_udid == Some(dev.serial_number.as_str());
                                let short_udid = if dev.serial_number.chars().count() > 12 {
                                    let prefix: String =
                                        dev.serial_number.chars().take(12).collect();
                                    format!("{prefix}…")
                                } else {
                                    dev.serial_number.clone()
                                };
                                let label = format!("Device #{} ({short_udid})", dev.device_id);
                                if ui.selectable_label(is_sel, label).clicked() && !is_sel {
                                    action.select_udid = Some(dev.serial_number.clone());
                                }
                            }
                        });
                } else {
                    let text = format!("● {}", device_name.unwrap_or("iPhone Connected"));
                    ui.label(
                        RichText::new(text)
                            .color(Theme::ACCENT_GREEN)
                            .strong()
                            .size(13.0),
                    );
                }
            } else {
                if ui
                    .add_enabled(
                        !is_connecting,
                        egui::Button::new(
                            RichText::new(if is_connecting {
                                "⏳ Connecting..."
                            } else {
                                "🔌 Scan for iPhone"
                            })
                            .size(13.0)
                            .color(Theme::ACCENT_PRIMARY),
                        ),
                    )
                    .clicked()
                {
                    action.refresh = true;
                }

                let status_text = if is_connecting {
                    "○ Connecting..."
                } else if attached_devices.len() > 1 {
                    "○ Multiple Devices Detected"
                } else {
                    "○ No Device Connected"
                };
                ui.label(
                    RichText::new(status_text)
                        .color(Theme::TEXT_SUBTLE)
                        .size(13.0),
                );
            }
        });
    });

    action
}
