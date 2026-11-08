use egui::{ProgressBar, RichText, Ui};
use crate::gui::theme::Theme;

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub current_filename: String,
    pub current_file_index: usize,
    pub total_files: usize,
    pub bytes_current_file: u64,
    pub total_bytes_current_file: u64,
    pub bytes_overall: u64,
    pub total_bytes_overall: u64,
    pub speed_mb_s: f64,
    pub eta_seconds: u64,
}

#[derive(Debug, Clone)]
pub enum TransferStatus {
    Idle,
    Transferring(TransferProgress),
    Success(String),
    Error(String),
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
        format!("{} B", bytes)
    }
}

fn format_eta(secs: u64) -> String {
    let m = secs / 60;
    let s = secs % 60;
    format!("{:02}:{:02}", m, s)
}

pub fn render_transfer_bar(
    ui: &mut Ui,
    target_dir: &str,
    selected_count: usize,
    status: &TransferStatus,
    on_choose_target_dir: impl FnOnce(),
    on_start_download: impl FnOnce(),
    on_cancel: impl FnOnce(),
) {
    egui::Frame::none()
        .fill(Theme::BG_CARD)
        .rounding(Theme::CARD_RADIUS)
        .stroke(egui::Stroke::new(1.0_f32, Theme::BORDER_COLOR))
        .inner_margin(12.0)
        .show(ui, |ui| {
            match status {
                TransferStatus::Idle => {
                    ui.horizontal(|ui| {
                        // Destination Directory Picker
                        ui.label(RichText::new("Save to:").size(12.0).color(Theme::TEXT_MUTED));
                        ui.label(
                            RichText::new(target_dir)
                                .size(12.0)
                                .color(Theme::TEXT_PRIMARY)
                                .strong(),
                        );
                        if ui.button("📁 Browse...").clicked() {
                            on_choose_target_dir();
                        }

                        // Right-aligned Download Button
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let label = if selected_count > 0 {
                                format!("⬇ Download {} Selected Files", selected_count)
                            } else {
                                "⬇ Select Files to Download".to_string()
                            };

                            let btn = egui::Button::new(
                                RichText::new(label)
                                    .strong()
                                    .color(if selected_count > 0 { Theme::TEXT_PRIMARY } else { Theme::TEXT_SUBTLE }),
                            )
                            .fill(if selected_count > 0 { Theme::ACCENT_PRIMARY } else { Theme::BG_TERTIARY });

                            if ui.add_enabled(selected_count > 0, btn).clicked() {
                                on_start_download();
                            }
                        });
                    });
                }

                TransferStatus::Transferring(p) => {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let title = format!(
                                "⚡ Transferring [{}/{}] {}",
                                p.current_file_index, p.total_files, p.current_filename
                            );
                            ui.label(RichText::new(title).strong().color(Theme::ACCENT_PRIMARY));

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button(RichText::new("Cancel").color(Theme::ACCENT_ROSE)).clicked() {
                                    on_cancel();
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

                        // File progress bar
                        let file_frac = if p.total_bytes_current_file > 0 {
                            (p.bytes_current_file as f32) / (p.total_bytes_current_file as f32)
                        } else {
                            0.0
                        };

                        let bar_text = format!(
                            "{} / {} ({:.0}%)",
                            format_bytes(p.bytes_overall),
                            format_bytes(p.total_bytes_overall),
                            file_frac * 100.0
                        );

                        ui.add(
                            ProgressBar::new(file_frac)
                                .text(bar_text)
                                .fill(Theme::ACCENT_GREEN),
                        );
                    });
                }

                TransferStatus::Success(msg) => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("✓").size(18.0).color(Theme::ACCENT_GREEN));
                        ui.label(RichText::new(msg).color(Theme::ACCENT_GREEN).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("📂 Open Downloads Folder").clicked() {
                                let _ = std::process::Command::new("xdg-open").arg(target_dir).spawn();
                            }
                        });
                    });
                }

                TransferStatus::Error(err) => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("❌").size(18.0).color(Theme::ACCENT_ROSE));
                        ui.label(RichText::new(err).color(Theme::ACCENT_ROSE).strong());
                    });
                }
            }
        });
}
