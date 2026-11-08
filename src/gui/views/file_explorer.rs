use std::collections::HashSet;
use egui::{RichText, ScrollArea, Ui};
use crate::core::afc::AfcFileInfo;
use crate::gui::theme::Theme;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum FileFilter {
    All,
    Photos,
    Videos,
    Archives,
}

fn format_size(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;

    if bytes >= (GIB as u64) {
        format!("{:.2} GB", (bytes as f64) / GIB)
    } else if bytes >= (MIB as u64) {
        format!("{:.1} MB", (bytes as f64) / MIB)
    } else if bytes >= (KIB as u64) {
        format!("{:.0} KB", (bytes as f64) / KIB)
    } else if bytes > 0 {
        format!("{} B", bytes)
    } else {
        "-".to_string()
    }
}

fn get_file_icon(entry: &AfcFileInfo) -> &'static str {
    if entry.is_dir {
        return "📁";
    }
    let lower = entry.name.to_lowercase();
    if lower.ends_with(".heic") || lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png") {
        "📸"
    } else if lower.ends_with(".mov") || lower.ends_with(".mp4") || lower.ends_with(".m4v") {
        "🎬"
    } else if lower.ends_with(".7z") || lower.ends_with(".zip") || lower.ends_with(".tar") || lower.ends_with(".gz") {
        "📦"
    } else if lower.ends_with(".pdf") || lower.ends_with(".docx") || lower.ends_with(".txt") {
        "📄"
    } else if lower.ends_with(".mp3") || lower.ends_with(".m4a") || lower.ends_with(".wav") {
        "🎵"
    } else {
        "📄"
    }
}

pub fn render_file_explorer(
    ui: &mut Ui,
    current_path: &str,
    entries: &[AfcFileInfo],
    selected_files: &mut HashSet<String>,
    search_query: &mut String,
    filter: &mut FileFilter,
    mut on_navigate: impl FnMut(&str),
    mut on_download_single: impl FnMut(&AfcFileInfo),
) {
    // 1. Navigation & Search Bar
    ui.horizontal(|ui| {
        // Up Level button
        let can_go_up = current_path.starts_with('/') && current_path != "/" && current_path != "/Documents" && !current_path.is_empty();
        if ui.add_enabled(can_go_up, egui::Button::new("⬆ Back")).clicked() {
            if let Some(pos) = current_path.rfind('/') {
                let parent = if pos == 0 { "/" } else { &current_path[..pos] };
                on_navigate(parent);
            }
        }

        // Current Path Breadcrumb
        ui.label(RichText::new("📍").color(Theme::ACCENT_PRIMARY));
        ui.label(RichText::new(current_path).strong().color(Theme::TEXT_PRIMARY));

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Search Input
            ui.add(
                egui::TextEdit::singleline(search_query)
                    .hint_text("🔍 Search files...")
                    .desired_width(180.0),
            );

            // Filter Buttons
            if ui.selectable_label(*filter == FileFilter::Archives, "📦 Archives").clicked() {
                *filter = FileFilter::Archives;
            }
            if ui.selectable_label(*filter == FileFilter::Videos, "🎬 Videos").clicked() {
                *filter = FileFilter::Videos;
            }
            if ui.selectable_label(*filter == FileFilter::Photos, "📸 Photos").clicked() {
                *filter = FileFilter::Photos;
            }
            if ui.selectable_label(*filter == FileFilter::All, "All").clicked() {
                *filter = FileFilter::All;
            }
        });
    });

    ui.add_space(6.0);

    // Tip banner for iOS system /Downloads
    if current_path == "/Downloads" {
        egui::Frame::none()
            .fill(Theme::BG_CARD)
            .stroke(egui::Stroke::new(1.0_f32, Theme::ACCENT_PRIMARY))
            .rounding(Theme::CARD_RADIUS)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("💡 Note:").strong().color(Theme::ACCENT_PRIMARY));
                    ui.label(
                        RichText::new("On iOS, this folder is an internal system download cache. Files downloaded from browsers (Brave, Chrome, Vivaldi) or VLC are stored inside each app's container. Switch to '📥 All App Downloads' or '📦 By App' above to access them!")
                            .color(Theme::TEXT_PRIMARY)
                            .size(12.0),
                    );
                });
            });
        ui.add_space(6.0);
    }

    // 2. Selection Action Row
    let filtered_entries: Vec<&AfcFileInfo> = entries
        .iter()
        .filter(|e| {
            // Apply search query
            if !search_query.is_empty() && !e.name.to_lowercase().contains(&search_query.to_lowercase()) {
                return false;
            }
            // Apply filter
            if e.is_dir {
                return true;
            }
            let lower = e.name.to_lowercase();
            match filter {
                FileFilter::All => true,
                FileFilter::Photos => {
                    lower.ends_with(".heic") || lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png")
                }
                FileFilter::Videos => lower.ends_with(".mov") || lower.ends_with(".mp4") || lower.ends_with(".m4v"),
                FileFilter::Archives => lower.ends_with(".7z") || lower.ends_with(".zip") || lower.ends_with(".tar") || lower.ends_with(".gz"),
            }
        })
        .collect();

    let _total_selectable = filtered_entries.iter().filter(|e| !e.is_dir).count();
    let selected_count = selected_files.len();
    let selected_bytes: u64 = entries
        .iter()
        .filter(|e| selected_files.contains(&e.path))
        .map(|e| e.size)
        .sum();

    ui.horizontal(|ui| {
        if ui.button("Select All Files").clicked() {
            for e in &filtered_entries {
                if !e.is_dir {
                    selected_files.insert(e.path.clone());
                }
            }
        }
        if ui.button("Clear Selection").clicked() {
            selected_files.clear();
        }

        ui.add_space(10.0);
        if selected_count > 0 {
            ui.label(
                RichText::new(format!("✓ {} files selected ({})", selected_count, format_size(selected_bytes)))
                    .color(Theme::ACCENT_GREEN)
                    .strong(),
            );
        } else {
            ui.label(
                RichText::new(format!("{} items in folder", filtered_entries.len()))
                    .color(Theme::TEXT_SUBTLE),
            );
        }
    });

    ui.add_space(6.0);

    // 3. File Table (Scrollable)
    ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
        egui::Frame::none()
            .fill(Theme::BG_CARD)
            .rounding(Theme::CARD_RADIUS)
            .stroke(egui::Stroke::new(1.0_f32, Theme::BORDER_COLOR))
            .inner_margin(8.0)
            .show(ui, |ui| {
                if filtered_entries.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.label(RichText::new("📂 No files found in this directory").color(Theme::TEXT_MUTED));
                        ui.add_space(40.0);
                    });
                    return;
                }

                // Table Header
                ui.horizontal(|ui| {
                    ui.label(RichText::new("   NAME").strong().size(11.0).color(Theme::TEXT_SUBTLE));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new("ACTIONS   ").strong().size(11.0).color(Theme::TEXT_SUBTLE));
                        ui.label(RichText::new("SIZE          ").strong().size(11.0).color(Theme::TEXT_SUBTLE));
                    });
                });
                ui.separator();

                for entry in filtered_entries {
                    let is_selected = selected_files.contains(&entry.path);
                    let mut check = is_selected;

                    ui.horizontal(|ui| {
                        if !entry.is_dir {
                            if ui.checkbox(&mut check, "").changed() {
                                if check {
                                    selected_files.insert(entry.path.clone());
                                } else {
                                    selected_files.remove(&entry.path);
                                }
                            }
                        } else {
                            ui.label("  "); // align with checkbox
                        }

                        let icon = get_file_icon(entry);
                        ui.label(RichText::new(icon).size(15.0));

                        if let Some(app) = &entry.app_name {
                            egui::Frame::none()
                                .fill(Theme::BG_TERTIARY)
                                .rounding(egui::Rounding::same(4.0))
                                .inner_margin(egui::Margin::symmetric(5.0, 1.0))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(app).color(Theme::ACCENT_AMBER).size(10.0).strong());
                                });
                        }

                        // Name clickable: navigate if dir, toggle select if file
                        if entry.is_dir {
                            if ui.link(RichText::new(&entry.name).strong().color(Theme::ACCENT_HOVER)).clicked() {
                                on_navigate(&entry.path);
                            }
                        } else {
                            let text_color = if is_selected { Theme::ACCENT_PRIMARY } else { Theme::TEXT_PRIMARY };
                            if ui.selectable_label(is_selected, RichText::new(&entry.name).color(text_color)).clicked() {
                                if is_selected {
                                    selected_files.remove(&entry.path);
                                } else {
                                    selected_files.insert(entry.path.clone());
                                }
                            }
                        }

                        // Right-aligned Size & Action
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !entry.is_dir {
                                if ui.small_button("⬇ Save").clicked() {
                                    on_download_single(entry);
                                }
                            }
                            ui.label(
                                RichText::new(format_size(entry.size))
                                    .color(Theme::TEXT_MUTED)
                                    .size(12.0),
                            );
                        });
                    });
                }
            });
    });
}
