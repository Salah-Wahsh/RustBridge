use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use eframe::App;
use egui::{RichText, Ui};

use crate::core::afc::{AfcFileInfo, AFC_FOPEN_RDONLY};
use crate::core::lockdown::{ActiveSession, InstalledApp};
use crate::gui::theme::Theme;
use crate::gui::views::device_card::render_device_card;
use crate::gui::views::file_explorer::{render_file_explorer, FileFilter};
use crate::gui::views::header::render_header;
use crate::gui::views::transfer_bar::{render_transfer_bar, TransferProgress, TransferStatus};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum NavigationTab {
    CameraRoll,
    AllDownloads,
    AppDocuments,
    RawBrowser,
}

pub struct RustBridgeApp {
    session: Option<ActiveSession>,
    connection_error: Option<String>,
    active_tab: NavigationTab,

    installed_apps: Vec<InstalledApp>,
    dcim_albums: Vec<String>,
    selected_album: String,

    current_path: String,
    file_entries: Vec<AfcFileInfo>,
    selected_files: HashSet<String>,
    search_query: String,
    filter: FileFilter,

    target_pc_dir: String,
    selected_app_id: String,

    transfer_status: TransferStatus,
    cancel_flag: Arc<AtomicBool>,
    progress_tx: Sender<TransferStatus>,
    progress_rx: Receiver<TransferStatus>,
}

impl RustBridgeApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = channel();
        let default_target = std::env::var("HOME")
            .map(|h| format!("{}/Downloads", h))
            .unwrap_or_else(|_| ".".to_string());

        let mut app = Self {
            session: None,
            connection_error: None,
            active_tab: NavigationTab::AllDownloads,

            installed_apps: Vec::new(),
            dcim_albums: Vec::new(),
            selected_album: String::new(),

            current_path: "All App Downloads".to_string(),
            file_entries: Vec::new(),
            selected_files: HashSet::new(),
            search_query: String::new(),
            filter: FileFilter::All,

            target_pc_dir: default_target,
            selected_app_id: "com.brave.ios.browser".to_string(),

            transfer_status: TransferStatus::Idle,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            progress_tx: tx,
            progress_rx: rx,
        };

        // Connect immediately on launch
        app.connect_device();
        app
    }

    pub fn connect_device(&mut self) {
        self.connection_error = None;
        match ActiveSession::open_first_device() {
            Ok(sess) => {
                // Discover installed file-sharing apps
                let apps = sess.list_sharing_apps().unwrap_or_default();
                self.installed_apps = apps;

                // Pick default app (prefer Brave, Chrome, Vivaldi, or VLC)
                if let Some(brave) = self.installed_apps.iter().find(|a| a.bundle_id.contains("brave")) {
                    self.selected_app_id = brave.bundle_id.clone();
                } else if let Some(chrome) = self.installed_apps.iter().find(|a| a.bundle_id.contains("chrome")) {
                    self.selected_app_id = chrome.bundle_id.clone();
                } else if let Some(first) = self.installed_apps.first() {
                    self.selected_app_id = first.bundle_id.clone();
                }

                // Discover DCIM albums
                if let Ok(mut afc) = sess.open_afc() {
                    if let Ok(entries) = afc.list_directory_entries("/DCIM") {
                        let mut albums: Vec<String> = entries
                            .into_iter()
                            .filter(|e| e.is_dir && !e.name.starts_with('.'))
                            .map(|e| e.name)
                            .collect();
                        albums.sort_by(|a, b| b.cmp(a)); // Descending order: 105APPLE, 104APPLE...
                        self.dcim_albums = albums;
                    }
                }

                if let Some(latest) = self.dcim_albums.first() {
                    self.selected_album = latest.clone();
                }

                self.session = Some(sess);
                self.load_directory();
            }
            Err(e) => {
                self.session = None;
                self.file_entries.clear();
                self.installed_apps.clear();
                self.dcim_albums.clear();
                self.connection_error = Some(e.to_string());
            }
        }
    }

    pub fn disconnect_device(&mut self) {
        self.session = None;
        self.file_entries.clear();
        self.installed_apps.clear();
        self.dcim_albums.clear();
        self.selected_files.clear();
        self.connection_error = None;
    }

    pub fn scan_all_downloads(&mut self) {
        let Some(sess) = &self.session else { return };
        self.selected_files.clear();
        self.current_path = "All App Downloads".to_string();

        let mut all_files = Vec::new();

        for app in &self.installed_apps {
            if let Ok(mut client) = sess.open_app_house_arrest(&app.bundle_id) {
                if let Ok(entries) = client.list_directory_entries("/Documents") {
                    for entry in entries {
                        if entry.is_dir {
                            // Also scan subfolder like Downloads
                            if let Ok(sub_entries) = client.list_directory_entries(&entry.path) {
                                for mut sub in sub_entries {
                                    if !sub.is_dir {
                                        sub.app_id = Some(app.bundle_id.clone());
                                        sub.app_name = Some(app.name.clone());
                                        all_files.push(sub);
                                    }
                                }
                            }
                        } else {
                            let mut f = entry;
                            f.app_id = Some(app.bundle_id.clone());
                            f.app_name = Some(app.name.clone());
                            all_files.push(f);
                        }
                    }
                }
            }
        }

        all_files.sort_by(|a, b| b.size.cmp(&a.size));
        self.file_entries = all_files;
        self.connection_error = None;
    }

    pub fn load_directory(&mut self) {
        let Some(sess) = &self.session else { return };
        self.selected_files.clear();

        match self.active_tab {
            NavigationTab::AllDownloads => {
                self.scan_all_downloads();
            }
            NavigationTab::CameraRoll => {
                match sess.open_afc() {
                    Ok(mut client) => match client.list_directory_entries(&self.current_path) {
                        Ok(entries) => {
                            self.file_entries = entries;
                            self.connection_error = None;
                        }
                        Err(e) => {
                            self.connection_error = Some(format!("Failed to list {}: {}", self.current_path, e));
                        }
                    },
                    Err(e) => {
                        self.connection_error = Some(format!("Failed to open AFC: {}", e));
                    }
                }
            }
            NavigationTab::AppDocuments => {
                match sess.open_app_house_arrest(&self.selected_app_id) {
                    Ok(mut client) => match client.list_directory_entries(&self.current_path) {
                        Ok(entries) => {
                            self.file_entries = entries;
                            self.connection_error = None;
                        }
                        Err(e) => {
                            self.connection_error = Some(format!("Failed to list {}: {}", self.current_path, e));
                        }
                    },
                    Err(e) => {
                        self.connection_error = Some(format!("Failed to open app {}: {}", self.selected_app_id, e));
                    }
                }
            }
            NavigationTab::RawBrowser => {
                match sess.open_afc() {
                    Ok(mut client) => match client.list_directory_entries(&self.current_path) {
                        Ok(entries) => {
                            self.file_entries = entries;
                            self.connection_error = None;
                        }
                        Err(e) => {
                            self.connection_error = Some(format!("Failed to list {}: {}", self.current_path, e));
                        }
                    },
                    Err(e) => {
                        self.connection_error = Some(format!("Failed to open AFC: {}", e));
                    }
                }
            }
        }
    }

    pub fn start_download(&mut self, files_to_download: Vec<AfcFileInfo>) {
        if files_to_download.is_empty() {
            return;
        }

        let Some(sess) = &self.session else { return };
        self.cancel_flag.store(false, Ordering::SeqCst);
        let cancel_flag = Arc::clone(&self.cancel_flag);
        let tx = self.progress_tx.clone();

        let is_app = self.active_tab == NavigationTab::AppDocuments;
        let default_app_id = self.selected_app_id.clone();
        let target_dir = PathBuf::from(&self.target_pc_dir);
        let sess_clone = sess.clone();

        self.transfer_status = TransferStatus::Transferring(TransferProgress {
            current_filename: files_to_download[0].name.clone(),
            current_file_index: 1,
            total_files: files_to_download.len(),
            bytes_current_file: 0,
            total_bytes_current_file: files_to_download[0].size,
            bytes_overall: 0,
            total_bytes_overall: files_to_download.iter().map(|f| f.size).sum(),
            speed_mb_s: 0.0,
            eta_seconds: 0,
        });

        std::thread::spawn(move || {
            let total_files = files_to_download.len();
            let total_bytes_overall: u64 = files_to_download.iter().map(|f| f.size).sum();
            let mut bytes_overall_done = 0u64;
            let start_time = Instant::now();

            let _ = std::fs::create_dir_all(&target_dir);

            let mut current_client = None;
            let mut current_app_key: Option<Option<String>> = None; // None = AFC, Some(id) = house arrest

            for (idx, entry) in files_to_download.iter().enumerate() {
                if cancel_flag.load(Ordering::SeqCst) {
                    let _ = tx.send(TransferStatus::Error("Transfer cancelled by user.".to_string()));
                    return;
                }

                // Determine target service
                let needed_key = entry.app_id.clone().or_else(|| if is_app { Some(default_app_id.clone()) } else { None });

                if current_client.is_none() || current_app_key != Some(needed_key.clone()) {
                    let client_res = match &needed_key {
                        Some(aid) => sess_clone.open_app_house_arrest(aid),
                        None => sess_clone.open_afc(),
                    };
                    match client_res {
                        Ok(c) => {
                            current_client = Some(c);
                            current_app_key = Some(needed_key);
                        }
                        Err(e) => {
                            let _ = tx.send(TransferStatus::Error(format!("Failed to connect to service for {}: {}", entry.name, e)));
                            return;
                        }
                    }
                }

                let client = current_client.as_mut().unwrap();
                let local_path = target_dir.join(&entry.name);

                let handle = match client.open_file(&entry.path, AFC_FOPEN_RDONLY) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = tx.send(TransferStatus::Error(format!("Failed to open {}: {}", entry.name, e)));
                        return;
                    }
                };

                let mut out_file = match File::create(&local_path) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = client.close_file(handle);
                        let _ = tx.send(TransferStatus::Error(format!("Failed to create local file: {}", e)));
                        return;
                    }
                };

                let mut bytes_file_done = 0u64;
                let chunk_size = 1024 * 1024; // 1 MB chunks
                let mut last_ui_update = Instant::now();

                while bytes_file_done < entry.size {
                    if cancel_flag.load(Ordering::SeqCst) {
                        let _ = client.close_file(handle);
                        let _ = tx.send(TransferStatus::Error("Transfer cancelled by user.".to_string()));
                        return;
                    }

                    let to_read = std::cmp::min(chunk_size, entry.size - bytes_file_done);
                    match client.read_chunk(handle, to_read) {
                        Ok(chunk) => {
                            if chunk.is_empty() {
                                break;
                            }
                            if let Err(e) = out_file.write_all(&chunk) {
                                let _ = client.close_file(handle);
                                let _ = tx.send(TransferStatus::Error(format!("Disk write error: {}", e)));
                                return;
                            }
                            bytes_file_done += chunk.len() as u64;
                            bytes_overall_done += chunk.len() as u64;

                            if last_ui_update.elapsed().as_millis() >= 80 {
                                let elapsed = start_time.elapsed().as_secs_f64();
                                let speed = if elapsed > 0.1 {
                                    (bytes_overall_done as f64) / (1024.0 * 1024.0 * elapsed)
                                } else {
                                    0.0
                                };
                                let rem_bytes = total_bytes_overall.saturating_sub(bytes_overall_done);
                                let eta = if speed > 0.1 {
                                    (rem_bytes as f64 / (speed * 1024.0 * 1024.0)) as u64
                                } else {
                                    0
                                };

                                let _ = tx.send(TransferStatus::Transferring(TransferProgress {
                                    current_filename: entry.name.clone(),
                                    current_file_index: idx + 1,
                                    total_files,
                                    bytes_current_file: bytes_file_done,
                                    total_bytes_current_file: entry.size,
                                    bytes_overall: bytes_overall_done,
                                    total_bytes_overall,
                                    speed_mb_s: speed,
                                    eta_seconds: eta,
                                }));
                                last_ui_update = Instant::now();
                            }
                        }
                        Err(e) => {
                            let _ = client.close_file(handle);
                            let _ = tx.send(TransferStatus::Error(format!("Read error on {}: {}", entry.name, e)));
                            return;
                        }
                    }
                }
                let _ = client.close_file(handle);
            }

            let msg = format!("✓ Successfully downloaded {} files to {}", total_files, target_dir.display());
            let _ = tx.send(TransferStatus::Success(msg));
        });
    }
}

impl App for RustBridgeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        Theme::apply(ctx);

        // Process incoming transfer status messages from background thread
        while let Ok(status) = self.progress_rx.try_recv() {
            self.transfer_status = status;
        }

        // Repaint continuously during active transfer for fluid 60fps animations
        if let TransferStatus::Transferring(_) = &self.transfer_status {
            ctx.request_repaint();
        }

        // Top Header Panel
        egui::TopBottomPanel::top("header_panel")
            .frame(
                egui::Frame::none()
                    .fill(Theme::BG_PRIMARY)
                    .inner_margin(12.0)
                    .stroke(egui::Stroke::new(1.0_f32, Theme::BORDER_COLOR)),
            )
            .show(ctx, |ui| {
                let dev_name = self.session.as_ref().map(|s| s.info.device_name.as_str());
                let is_conn = self.session.is_some();

                let mut do_refresh = false;
                let mut do_disconnect = false;

                render_header(
                    ui,
                    is_conn,
                    dev_name,
                    || do_refresh = true,
                    || do_disconnect = true,
                );

                if do_refresh {
                    self.connect_device();
                }
                if do_disconnect {
                    self.disconnect_device();
                }
            });

        // Bottom Transfer Bar Panel
        egui::TopBottomPanel::bottom("bottom_panel")
            .frame(
                egui::Frame::none()
                    .fill(Theme::BG_PRIMARY)
                    .inner_margin(12.0)
                    .stroke(egui::Stroke::new(1.0_f32, Theme::BORDER_COLOR)),
            )
            .show(ctx, |ui| {
                let mut do_browse = false;
                let mut do_download = false;
                let mut do_cancel = false;

                render_transfer_bar(
                    ui,
                    &self.target_pc_dir,
                    self.selected_files.len(),
                    &self.transfer_status,
                    || do_browse = true,
                    || do_download = true,
                    || do_cancel = true,
                );

                if do_browse {
                    if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                        self.target_pc_dir = folder.display().to_string();
                    }
                }
                if do_download {
                    let files: Vec<AfcFileInfo> = self
                        .file_entries
                        .iter()
                        .filter(|e| self.selected_files.contains(&e.path) && !e.is_dir)
                        .cloned()
                        .collect();
                    self.start_download(files);
                }
                if do_cancel {
                    self.cancel_flag.store(true, Ordering::SeqCst);
                }
            });

        // Central Content Area
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Theme::BG_PRIMARY).inner_margin(12.0))
            .show(ctx, |ui| {
                if let Some(sess) = &self.session {
                    // 1. Device Info Card (Battery, Storage, iOS)
                    render_device_card(ui, &sess.info);
                    ui.add_space(8.0);

                    // 2. Navigation Tabs Row
                    let prev_tab = self.active_tab;
                    ui.horizontal(|ui| {
                        if ui.selectable_label(self.active_tab == NavigationTab::AllDownloads, "📥 All App Downloads").clicked() {
                            self.active_tab = NavigationTab::AllDownloads;
                        }
                        if ui.selectable_label(self.active_tab == NavigationTab::CameraRoll, "📸 Camera Roll (DCIM)").clicked() {
                            self.active_tab = NavigationTab::CameraRoll;
                            let album = if !self.selected_album.is_empty() {
                                self.selected_album.clone()
                            } else {
                                self.dcim_albums.first().cloned().unwrap_or_else(|| "105APPLE".to_string())
                            };
                            self.current_path = format!("/DCIM/{}", album);
                        }
                        if ui.selectable_label(self.active_tab == NavigationTab::AppDocuments, "📦 By App (Files & Docs)").clicked() {
                            self.active_tab = NavigationTab::AppDocuments;
                            self.current_path = "/Documents".to_string();
                        }
                        if ui.selectable_label(self.active_tab == NavigationTab::RawBrowser, "🗂️ Advanced File System").clicked() {
                            self.active_tab = NavigationTab::RawBrowser;
                            self.current_path = "/".to_string();
                        }
                    });

                    ui.add_space(6.0);

                    // Sub-navigation bar depending on active tab
                    match self.active_tab {
                        NavigationTab::AllDownloads => {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Unified view of downloads across Brave, Chrome, Vivaldi, VLC, etc.")
                                        .color(Theme::TEXT_MUTED)
                                        .size(12.0),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.button("🔄 Rescan All Apps").clicked() {
                                        self.scan_all_downloads();
                                    }
                                });
                            });
                        }

                        NavigationTab::CameraRoll => {
                            if !self.dcim_albums.is_empty() {
                                let mut switch_album: Option<String> = None;
                                let mut switch_all_albums = false;

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Album:").color(Theme::TEXT_MUTED).size(12.0));
                                    for album in &self.dcim_albums {
                                        let is_selected = self.current_path == format!("/DCIM/{}", album);
                                        let label = if Some(album) == self.dcim_albums.first() {
                                            format!("⚡ Latest ({})", album)
                                        } else {
                                            album.clone()
                                        };
                                        if ui.selectable_label(is_selected, label).clicked() {
                                            switch_album = Some(album.clone());
                                        }
                                    }
                                    if ui.selectable_label(self.current_path == "/DCIM", "📁 All Albums").clicked() {
                                        switch_all_albums = true;
                                    }
                                });

                                if let Some(album) = switch_album {
                                    self.selected_album = album.clone();
                                    self.current_path = format!("/DCIM/{}", album);
                                    self.load_directory();
                                }
                                if switch_all_albums {
                                    self.current_path = "/DCIM".to_string();
                                    self.load_directory();
                                }
                            }
                        }

                        NavigationTab::AppDocuments => {
                            if !self.installed_apps.is_empty() {
                                let mut switch_app: Option<String> = None;

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Select App:").color(Theme::TEXT_MUTED).size(12.0));
                                    for app in &self.installed_apps {
                                        let is_sel = self.selected_app_id == app.bundle_id;
                                        let label = format!("📦 {}", app.name);
                                        if ui.selectable_label(is_sel, label).clicked() {
                                            switch_app = Some(app.bundle_id.clone());
                                        }
                                    }
                                });

                                if let Some(app_id) = switch_app {
                                    self.selected_app_id = app_id;
                                    self.current_path = "/Documents".to_string();
                                    self.load_directory();
                                }
                            }
                        }

                        NavigationTab::RawBrowser => {
                            ui.label(
                                RichText::new("Browsing raw Apple File Conduit media partition root.")
                                    .color(Theme::TEXT_MUTED)
                                    .size(12.0),
                            );
                        }
                    }

                    if prev_tab != self.active_tab {
                        self.load_directory();
                    }

                    ui.add_space(8.0);

                    if let Some(err) = &self.connection_error {
                        egui::Frame::none()
                            .fill(Theme::BG_CARD)
                            .stroke(egui::Stroke::new(1.0_f32, Theme::ACCENT_AMBER))
                            .rounding(Theme::CARD_RADIUS)
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.label(RichText::new(format!("⚠️ {}", err)).color(Theme::ACCENT_AMBER).size(12.0));
                            });
                        ui.add_space(6.0);
                    }

                    // 3. File Explorer Component
                    let mut navigate_to: Option<String> = None;
                    let mut single_download: Option<AfcFileInfo> = None;

                    render_file_explorer(
                        ui,
                        &self.current_path,
                        &self.file_entries,
                        &mut self.selected_files,
                        &mut self.search_query,
                        &mut self.filter,
                        |new_path| navigate_to = Some(new_path.to_string()),
                        |entry| single_download = Some(entry.clone()),
                    );

                    if let Some(p) = navigate_to {
                        self.current_path = p;
                        self.load_directory();
                    }
                    if let Some(entry) = single_download {
                        self.start_download(vec![entry]);
                    }
                } else {
                    // Empty state: Guide user to plug in iPhone
                    let err_msg = self.connection_error.clone();
                    let mut do_retry = false;
                    render_empty_state(ui, err_msg.as_deref(), || {
                        do_retry = true;
                    });
                    if do_retry {
                        self.connect_device();
                    }
                }
            });
    }
}

fn render_empty_state(ui: &mut Ui, error_msg: Option<&str>, on_retry: impl FnOnce()) {
    ui.vertical_centered(|ui| {
        ui.add_space(60.0);
        ui.label(RichText::new("📱").size(56.0));
        ui.add_space(10.0);
        ui.label(RichText::new("Connect Your iPhone").strong().size(20.0).color(Theme::TEXT_PRIMARY));
        ui.add_space(6.0);
        ui.label(
            RichText::new("Plug in your iPhone via USB, unlock the screen, and tap 'Trust this Computer'.")
                .color(Theme::TEXT_MUTED)
                .size(13.0),
        );

        if let Some(err) = error_msg {
            ui.add_space(16.0);
            egui::Frame::none()
                .fill(Theme::BG_CARD)
                .stroke(egui::Stroke::new(1.0_f32, Theme::ACCENT_AMBER))
                .rounding(Theme::CARD_RADIUS)
                .inner_margin(10.0)
                .show(ui, |ui| {
                    ui.label(RichText::new(format!("Notice: {}", err)).color(Theme::ACCENT_AMBER).size(12.0));
                });
        }

        ui.add_space(20.0);
        let scan_btn = egui::Button::new(
            RichText::new("🔌 Scan for Device").size(14.0).strong().color(Theme::TEXT_PRIMARY),
        )
        .fill(Theme::ACCENT_PRIMARY);

        if ui.add(scan_btn).clicked() {
            on_retry();
        }
    });
}
