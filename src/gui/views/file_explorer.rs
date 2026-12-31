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

pub type SelectionKey = (Option<String>, String);

pub struct FileExplorerState<'a> {
    pub current_path: &'a str,
    pub entries: &'a [AfcFileInfo],
    pub filtered_indices: &'a [usize],
    pub selected_files: &'a mut HashSet<SelectionKey>,
    pub selected_bytes: u64,
    pub search_query: &'a mut String,
    pub filter: &'a mut FileFilter,
    pub is_scanning: bool,
    pub scan_progress_label: Option<&'a str>,
    pub transfer_active: bool,
}

pub struct FileExplorerActions {
    pub navigate_to: Option<String>,
    pub download_single: Option<AfcFileInfo>,
    pub cancel_scan: bool,
    pub filter_changed: bool,
    pub selection_changed: bool,
}

pub fn format_size(bytes: u64) -> String {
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
        format!("{bytes} B")
    } else {
        "-".to_string()
    }
}

pub fn matches_filter(entry: &AfcFileInfo, lower_query: &str, filter: FileFilter) -> bool {
    if !lower_query.is_empty() && !entry.name.to_lowercase().contains(lower_query) {
        return false;
    }
    if entry.is_dir {
        return true;
    }
    let lower = entry.name.to_lowercase();
    match filter {
        FileFilter::All => true,
        FileFilter::Photos => {
            lower.ends_with(".heic")
                || lower.ends_with(".jpg")
                || lower.ends_with(".jpeg")
                || lower.ends_with(".png")
                || lower.ends_with(".dng")
                || lower.ends_with(".webp")
        }
        FileFilter::Videos => {
            lower.ends_with(".mov")
                || lower.ends_with(".mp4")
                || lower.ends_with(".m4v")
                || lower.ends_with(".mkv")
        }
        FileFilter::Archives => {
            lower.ends_with(".7z")
                || lower.ends_with(".zip")
                || lower.ends_with(".tar")
                || lower.ends_with(".gz")
                || lower.ends_with(".rar")
        }
    }
}

fn get_file_icon(entry: &AfcFileInfo) -> &'static str {
    if entry.is_dir {
        return "📁";
    }
    let lower = entry.name.to_lowercase();
    if lower.ends_with(".heic")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".dng")
    {
        "📸"
    } else if lower.ends_with(".mov")
        || lower.ends_with(".mp4")
        || lower.ends_with(".m4v")
        || lower.ends_with(".mkv")
    {
        "🎬"
    } else if lower.ends_with(".7z")
        || lower.ends_with(".zip")
        || lower.ends_with(".tar")
        || lower.ends_with(".gz")
    {
        "📦"
    } else if lower.ends_with(".mp3") || lower.ends_with(".m4a") || lower.ends_with(".wav") {
        "🎵"
    } else {
        "📄"
    }
}

pub fn render_file_explorer(ui: &mut Ui, state: FileExplorerState<'_>) -> FileExplorerActions {
    let mut actions = FileExplorerActions {
        navigate_to: None,
        download_single: None,
        cancel_scan: false,
        filter_changed: false,
        selection_changed: false,
    };

    // 1. Navigation & Search Bar
    ui.horizontal(|ui| {
        let can_go_up = state.current_path.starts_with('/')
            && state.current_path != "/"
            && state.current_path != "/Documents"
            && !state.current_path.is_empty();
        if ui
            .add_enabled(can_go_up, egui::Button::new("⬆ Back"))
            .clicked()
        {
            if let Some(pos) = state.current_path.rfind('/') {
                let parent = if pos == 0 {
                    "/"
                } else {
                    &state.current_path[..pos]
                };
                actions.navigate_to = Some(parent.to_string());
            }
        }

        ui.label(RichText::new("📍").color(Theme::ACCENT_PRIMARY));
        ui.label(
            RichText::new(state.current_path)
                .strong()
                .color(Theme::TEXT_PRIMARY),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(state.search_query)
                    .hint_text("🔍 Search files...")
                    .desired_width(180.0),
            );
            if resp.changed() {
                actions.filter_changed = true;
            }

            for (kind, label) in [
                (FileFilter::Archives, "📦 Archives"),
                (FileFilter::Videos, "🎬 Videos"),
                (FileFilter::Photos, "📸 Photos"),
                (FileFilter::All, "All"),
            ] {
                if ui.selectable_label(*state.filter == kind, label).clicked()
                    && *state.filter != kind
                {
                    *state.filter = kind;
                    actions.filter_changed = true;
                }
            }
        });
    });

    ui.add_space(6.0);

    // Non-blocking scan progress banner
    if state.is_scanning {
        egui::Frame::none()
            .fill(Theme::BG_CARD)
            .stroke(egui::Stroke::new(1.0_f32, Theme::ACCENT_PRIMARY))
            .rounding(Theme::CARD_RADIUS)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let label = state
                        .scan_progress_label
                        .unwrap_or("Scanning device files...");
                    ui.label(RichText::new(label).color(Theme::ACCENT_PRIMARY).size(12.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button(RichText::new("Cancel Scan").color(Theme::ACCENT_ROSE))
                            .clicked()
                        {
                            actions.cancel_scan = true;
                        }
                    });
                });
            });
        ui.add_space(6.0);
    }

    // Tip banner for iOS system /Downloads
    if state.current_path == "/Downloads" {
        egui::Frame::none()
            .fill(Theme::BG_CARD)
            .stroke(egui::Stroke::new(1.0_f32, Theme::ACCENT_PRIMARY))
            .rounding(Theme::CARD_RADIUS)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("💡 Note:").strong().color(Theme::ACCENT_PRIMARY));
                    ui.label(
                        RichText::new("On iOS, /Downloads is an internal system cache. Browser and VLC downloads live inside each app's container — switch to 'All App Downloads' or 'By App' above.")
                            .color(Theme::TEXT_PRIMARY)
                            .size(12.0),
                    );
                });
            });
        ui.add_space(6.0);
    }

    // 2. Selection Action Row
    let selected_count = state.selected_files.len();
    ui.horizontal(|ui| {
        if ui.button("Select All Visible").clicked() {
            for &idx in state.filtered_indices {
                if let Some(e) = state.entries.get(idx) {
                    if !e.is_dir {
                        state.selected_files.insert(e.selection_key());
                    }
                }
            }
            actions.selection_changed = true;
        }
        if ui.button("Clear Selection").clicked() && !state.selected_files.is_empty() {
            state.selected_files.clear();
            actions.selection_changed = true;
        }

        ui.add_space(10.0);
        if selected_count > 0 {
            ui.label(
                RichText::new(format!(
                    "✓ {selected_count} file(s) selected ({})",
                    format_size(state.selected_bytes)
                ))
                .color(Theme::ACCENT_GREEN)
                .strong(),
            );
        } else {
            ui.label(
                RichText::new(format!("{} item(s)", state.filtered_indices.len()))
                    .color(Theme::TEXT_SUBTLE),
            );
        }
    });

    ui.add_space(6.0);

    // 3. Virtualized File Table (O(visible rows) for 10,000+ file libraries)
    egui::Frame::none()
        .fill(Theme::BG_CARD)
        .rounding(Theme::CARD_RADIUS)
        .stroke(egui::Stroke::new(1.0_f32, Theme::BORDER_COLOR))
        .inner_margin(8.0)
        .show(ui, |ui| {
            if state.filtered_indices.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    let empty_msg = if state.is_scanning {
                        "⏳ Loading directory entries..."
                    } else {
                        "📂 No files found in this directory"
                    };
                    ui.label(RichText::new(empty_msg).color(Theme::TEXT_MUTED));
                    ui.add_space(40.0);
                });
                return;
            }

            // Static Table Header
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("   NAME")
                        .strong()
                        .size(11.0)
                        .color(Theme::TEXT_SUBTLE),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new("ACTIONS   ")
                            .strong()
                            .size(11.0)
                            .color(Theme::TEXT_SUBTLE),
                    );
                    ui.label(
                        RichText::new("SIZE          ")
                            .strong()
                            .size(11.0)
                            .color(Theme::TEXT_SUBTLE),
                    );
                });
            });
            ui.separator();

            let row_height = 24.0;
            ScrollArea::vertical().auto_shrink([false; 2]).show_rows(
                ui,
                row_height,
                state.filtered_indices.len(),
                |ui, row_range| {
                    for row_idx in row_range {
                        let Some(&entry_idx) = state.filtered_indices.get(row_idx) else {
                            continue;
                        };
                        let Some(entry) = state.entries.get(entry_idx) else {
                            continue;
                        };

                        let sel_key = entry.selection_key();
                        let is_selected = state.selected_files.contains(&sel_key);
                        let mut check = is_selected;

                        ui.horizontal(|ui| {
                            if !entry.is_dir {
                                if ui.checkbox(&mut check, "").changed() {
                                    if check {
                                        state.selected_files.insert(sel_key.clone());
                                    } else {
                                        state.selected_files.remove(&sel_key);
                                    }
                                    actions.selection_changed = true;
                                }
                            } else {
                                ui.label("  ");
                            }

                            ui.label(RichText::new(get_file_icon(entry)).size(14.0));

                            if let Some(app) = &entry.app_name {
                                egui::Frame::none()
                                    .fill(Theme::BG_TERTIARY)
                                    .rounding(egui::Rounding::same(4.0))
                                    .inner_margin(egui::Margin::symmetric(5.0, 1.0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(app)
                                                .color(Theme::ACCENT_AMBER)
                                                .size(10.0)
                                                .strong(),
                                        );
                                    });
                            }

                            if entry.is_dir {
                                if ui
                                    .link(
                                        RichText::new(&entry.name)
                                            .strong()
                                            .color(Theme::ACCENT_HOVER),
                                    )
                                    .clicked()
                                {
                                    actions.navigate_to = Some(entry.path.clone());
                                }
                            } else {
                                let text_color = if is_selected {
                                    Theme::ACCENT_PRIMARY
                                } else {
                                    Theme::TEXT_PRIMARY
                                };
                                if ui
                                    .selectable_label(
                                        is_selected,
                                        RichText::new(&entry.name).color(text_color),
                                    )
                                    .clicked()
                                {
                                    if is_selected {
                                        state.selected_files.remove(&sel_key);
                                    } else {
                                        state.selected_files.insert(sel_key.clone());
                                    }
                                    actions.selection_changed = true;
                                }
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !entry.is_dir
                                        && ui
                                            .add_enabled(
                                                !state.transfer_active,
                                                egui::Button::new("⬇ Save").small(),
                                            )
                                            .clicked()
                                    {
                                        actions.download_single = Some(entry.clone());
                                    }
                                    ui.label(
                                        RichText::new(format_size(entry.size))
                                            .color(Theme::TEXT_MUTED)
                                            .size(12.0),
                                    );
                                },
                            );
                        });
                    }
                },
            );
        });

    actions
}
