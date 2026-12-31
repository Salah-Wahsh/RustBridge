use egui::{ProgressBar, RichText, Ui};

use crate::core::transfer::TransferProgress;
use crate::gui::theme::Theme;

#[derive(Debug, Clone)]
pub enum TransferStatus {
    Idle,
    Transferring(TransferProgress),
    Success(String),
    Error {
        message: String,
        hint: String,
        can_retry: bool,
        is_disconnect: bool,
    },
}

pub struct TransferBarAction {
    pub browse_dir: bool,
    pub start_download: bool,
    pub toggle_pause: bool,
    pub cancel: bool,
    pub retry: bool,
    pub dismiss: bool,
}

fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;

    if bytes >= (GIB as u64) {
        format!("{:.2} GB", (bytes as f64) / GIB)
    } else if bytes >= (MIB as u64) {
        format!("{:.1} MB", (bytes as f64) / MIB)
    } else if bytes >= (KIB as u64) {
        format!("{:.0} KB", (bytes as f64) / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_eta(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn render_transfer_bar(
    ui: &mut Ui,
    target_dir: &str,
    selected_count: usize,
    verify_checksum: &mut bool,
    status: &TransferStatus,
) -> TransferBarAction {
    let mut action = TransferBarAction {
        browse_dir: false,
        start_download: false,
        toggle_pause: false,
        cancel: false,
        retry: false,
        dismiss: false,
    };

    egui::Frame::none()
        .fill(Theme::BG_CARD)
        .rounding(Theme::CARD_RADIUS)
        .stroke(egui::Stroke::new(1.0_f32, Theme::BORDER_COLOR))
        .inner_margin(12.0)
        .show(ui, |ui| match status {
            TransferStatus::Idle => {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Save to:")
                            .size(12.0)
                            .color(Theme::TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(target_dir)
                            .size(12.0)
                            .color(Theme::TEXT_PRIMARY)
                            .strong(),
                    );
                    if ui.button("📁 Browse...").clicked() {
                        action.browse_dir = true;
                    }

                    ui.separator();
                    ui.checkbox(verify_checksum, "Verify SHA-256")
                        .on_hover_text(
                            "Verify written bytes on disk with SHA-256 before atomic rename",
                        );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if selected_count > 0 {
                            format!("⬇ Download {selected_count} Selected")
                        } else {
                            "⬇ Select Files to Download".to_string()
                        };

                        let btn = egui::Button::new(RichText::new(label).strong().color(
                            if selected_count > 0 {
                                Theme::TEXT_PRIMARY
                            } else {
                                Theme::TEXT_SUBTLE
                            },
                        ))
                        .fill(if selected_count > 0 {
                            Theme::ACCENT_PRIMARY
                        } else {
                            Theme::BG_TERTIARY
                        });

                        if ui.add_enabled(selected_count > 0, btn).clicked() {
                            action.start_download = true;
                        }
                    });
                });
            }

            TransferStatus::Transferring(p) => {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let state_prefix = if p.paused {
                            "⏸ Paused"
                        } else {
                            "⚡ Transferring"
                        };
                        let title = format!(
                            "{state_prefix} [{}/{}] {}",
                            p.current_file_index, p.total_files, p.current_filename
                        );
                        ui.label(RichText::new(title).strong().color(if p.paused {
                            Theme::ACCENT_AMBER
                        } else {
                            Theme::ACCENT_PRIMARY
                        }));

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(RichText::new("Cancel").color(Theme::ACCENT_ROSE))
                                .clicked()
                            {
                                action.cancel = true;
                            }
                            let pause_label = if p.paused { "▶ Resume" } else { "⏸ Pause" };
                            if ui
                                .button(RichText::new(pause_label).color(Theme::ACCENT_AMBER))
                                .clicked()
                            {
                                action.toggle_pause = true;
                            }
                            ui.label(
                                RichText::new(format!(
                                    "{:.1} MB/s • {} remaining",
                                    p.speed_mb_s,
                                    format_eta(p.eta_seconds)
                                ))
                                .color(Theme::TEXT_MUTED)
                                .size(12.0),
                            );
                        });
                    });

                    ui.add_space(4.0);

                    let overall_frac = if p.total_bytes_overall > 0 {
                        ((p.bytes_overall as f64) / (p.total_bytes_overall as f64)).clamp(0.0, 1.0)
                            as f32
                    } else if p.total_files > 0 {
                        (p.current_file_index as f32) / (p.total_files as f32)
                    } else {
                        0.0
                    };

                    let bar_text = format!(
                        "{} / {} ({:.0}%)",
                        format_bytes(p.bytes_overall),
                        format_bytes(p.total_bytes_overall),
                        overall_frac * 100.0
                    );

                    ui.add(
                        ProgressBar::new(overall_frac)
                            .text(bar_text)
                            .fill(if p.paused {
                                Theme::ACCENT_AMBER
                            } else {
                                Theme::ACCENT_GREEN
                            }),
                    );
                });
            }

            TransferStatus::Success(msg) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("✓").size(18.0).color(Theme::ACCENT_GREEN));
                    ui.label(RichText::new(msg).color(Theme::ACCENT_GREEN).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Done").clicked() {
                            action.dismiss = true;
                        }
                        if ui.button("📂 Open Folder").clicked() {
                            let _ = std::process::Command::new("xdg-open")
                                .arg(target_dir)
                                .spawn();
                        }
                    });
                });
            }

            TransferStatus::Error {
                message,
                hint,
                can_retry,
                ..
            } => {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("❌").size(16.0).color(Theme::ACCENT_ROSE));
                        ui.label(RichText::new(message).color(Theme::ACCENT_ROSE).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                action.dismiss = true;
                            }
                            if *can_retry
                                && ui
                                    .button(RichText::new("🔄 Retry").color(Theme::ACCENT_PRIMARY))
                                    .clicked()
                            {
                                action.retry = true;
                            }
                        });
                    });
                    if !hint.is_empty() {
                        ui.label(RichText::new(hint).color(Theme::TEXT_MUTED).size(11.0));
                    }
                });
            }
        });

    action
}
