use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::App;
use egui::{RichText, Ui};

use crate::core::afc::AfcFileInfo;
use crate::core::error::{Result, RustBridgeError};
use crate::core::lockdown::{ActiveSession, InstalledApp};
use crate::core::transfer::{
    download_batch, ConflictPolicy, TransferControl, TransferOptions, TransferProgress,
};
use crate::core::usbmux::UsbDevice;
use crate::gui::theme::Theme;
use crate::gui::views::device_card::render_device_card;
use crate::gui::views::file_explorer::{
    matches_filter, render_file_explorer, FileExplorerState, FileFilter, SelectionKey,
};
use crate::gui::views::header::render_header;
use crate::gui::views::transfer_bar::{render_transfer_bar, TransferStatus};

const AUTO_SCAN_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum NavigationTab {
    CameraRoll,
    AllDownloads,
    AppDocuments,
    RawBrowser,
}

enum BackgroundEvent {
    DevicesPolled(Result<Vec<UsbDevice>>),
    Connected {
        session: Box<ActiveSession>,
        devices: Vec<UsbDevice>,
        apps: Vec<InstalledApp>,
        dcim_albums: Vec<String>,
    },
    ConnectFailed {
        devices: Vec<UsbDevice>,
        error: String,
        hint: String,
    },
    ScanProgress {
        scan_id: u64,
        label: String,
    },
    ScanFinished {
        scan_id: u64,
        path: String,
        result: Result<Vec<AfcFileInfo>>,
    },
    FolderPicked(PathBuf),
    Transfer(TransferStatus),
    TransferSessionReconnected(Box<ActiveSession>),
}

#[derive(Clone)]
struct PendingTransferBatch {
    files: Vec<AfcFileInfo>,
    default_app_id: Option<String>,
}

pub struct RustBridgeApp {
    ctx: egui::Context,
    session: Option<ActiveSession>,
    attached_devices: Vec<UsbDevice>,
    selected_udid: Option<String>,
    manually_ejected: bool,

    is_connecting: bool,
    session_stale: bool,
    connection_error: Option<(String, String)>,

    active_tab: NavigationTab,
    installed_apps: Vec<InstalledApp>,
    dcim_albums: Vec<String>,
    selected_album: String,

    current_path: String,
    file_entries: Vec<AfcFileInfo>,
    filtered_indices: Vec<usize>,
    selected_files: HashSet<SelectionKey>,
    selected_bytes: u64,
    search_query: String,
    filter: FileFilter,

    // Non-blocking scan coordination
    next_scan_id: u64,
    active_scan_id: u64,
    active_scan_cancel: Option<Arc<AtomicBool>>,
    is_scanning: bool,
    scan_progress_label: Option<String>,

    target_pc_dir: String,
    selected_app_id: String,
    verify_checksum: bool,

    // Non-blocking transfer coordination
    transfer_status: TransferStatus,
    transfer_control: TransferControl,
    last_transfer_batch: Option<PendingTransferBatch>,

    // Background polling when disconnected
    last_device_poll: Instant,
    device_poll_in_flight: bool,

    event_tx: Sender<BackgroundEvent>,
    event_rx: Receiver<BackgroundEvent>,
}

impl RustBridgeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Apply theme once at startup instead of every frame.
        Theme::apply(&cc.egui_ctx);

        let (tx, rx) = channel();
        let default_target = std::env::var("HOME")
            .map(|h| format!("{h}/Downloads"))
            .unwrap_or_else(|_| ".".to_string());

        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            session: None,
            attached_devices: Vec::new(),
            selected_udid: None,
            manually_ejected: false,

            is_connecting: false,
            session_stale: false,
            connection_error: None,

            active_tab: NavigationTab::AllDownloads,
            installed_apps: Vec::new(),
            dcim_albums: Vec::new(),
            selected_album: String::new(),

            current_path: "All App Downloads".to_string(),
            file_entries: Vec::new(),
            filtered_indices: Vec::new(),
            selected_files: HashSet::new(),
            selected_bytes: 0,
            search_query: String::new(),
            filter: FileFilter::All,

            next_scan_id: 1,
            active_scan_id: 0,
            active_scan_cancel: None,
            is_scanning: false,
            scan_progress_label: None,

            target_pc_dir: default_target,
            selected_app_id: String::new(),
            verify_checksum: false,

            transfer_status: TransferStatus::Idle,
            transfer_control: TransferControl::new(),
            last_transfer_batch: None,

            last_device_poll: Instant::now(),
            device_poll_in_flight: false,

            event_tx: tx,
            event_rx: rx,
        };

        // Kick off non-blocking initial connection on background thread.
        app.connect_device_async(None);
        app
    }

    fn rebuild_filtered_cache(&mut self) {
        let lower_query = self.search_query.to_lowercase();
        self.filtered_indices.clear();
        for (idx, entry) in self.file_entries.iter().enumerate() {
            if matches_filter(entry, &lower_query, self.filter) {
                self.filtered_indices.push(idx);
            }
        }
        self.recompute_selected_bytes();
    }

    fn recompute_selected_bytes(&mut self) {
        self.selected_bytes = self
            .file_entries
            .iter()
            .filter(|e| self.selected_files.contains(&e.selection_key()))
            .map(|e| e.size)
            .sum();
    }

    fn cancel_active_scan(&mut self) {
        if let Some(flag) = self.active_scan_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.is_scanning = false;
        self.scan_progress_label = None;
    }

    pub fn connect_device_async(&mut self, target_udid: Option<String>) {
        if self.is_connecting {
            return;
        }
        self.cancel_active_scan();
        self.is_connecting = true;
        self.manually_ejected = false;
        self.connection_error = None;
        self.session_stale = false;

        let tx = self.event_tx.clone();
        let ctx = self.ctx.clone();

        std::thread::spawn(move || {
            let devices = ActiveSession::list_devices().unwrap_or_default();
            match ActiveSession::open_device(target_udid.as_deref()) {
                Ok(sess) => {
                    let apps = sess.list_sharing_apps().unwrap_or_default();
                    let dcim_albums = match sess.open_afc() {
                        Ok(mut afc) => match afc.list_directory_entries("/DCIM") {
                            Ok(entries) => {
                                let mut albums: Vec<String> = entries
                                    .into_iter()
                                    .filter(|e| e.is_dir && !e.name.starts_with('.'))
                                    .map(|e| e.name)
                                    .collect();
                                albums.sort_by(|a, b| b.cmp(a));
                                albums
                            }
                            Err(_) => Vec::new(),
                        },
                        Err(_) => Vec::new(),
                    };

                    let _ = tx.send(BackgroundEvent::Connected {
                        session: Box::new(sess),
                        devices,
                        apps,
                        dcim_albums,
                    });
                }
                Err(e) => {
                    let _ = tx.send(BackgroundEvent::ConnectFailed {
                        devices,
                        error: e.to_string(),
                        hint: e.user_hint().to_string(),
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    pub fn disconnect_device(&mut self) {
        self.cancel_active_scan();
        self.transfer_control.cancel();
        self.session = None;
        self.selected_udid = None;
        self.manually_ejected = true;
        self.session_stale = false;
        self.file_entries.clear();
        self.filtered_indices.clear();
        self.installed_apps.clear();
        self.dcim_albums.clear();
        self.selected_files.clear();
        self.selected_bytes = 0;
        self.connection_error = None;
    }

    fn poll_devices_background(&mut self) {
        if self.device_poll_in_flight || self.is_connecting {
            return;
        }
        self.device_poll_in_flight = true;
        self.last_device_poll = Instant::now();
        let tx = self.event_tx.clone();
        let ctx = self.ctx.clone();

        std::thread::spawn(move || {
            let res = ActiveSession::list_devices();
            let _ = tx.send(BackgroundEvent::DevicesPolled(res));
            ctx.request_repaint();
        });
    }

    pub fn load_directory_async(&mut self) {
        let Some(sess) = self.session.clone() else {
            return;
        };
        self.cancel_active_scan();
        self.selected_files.clear();
        self.selected_bytes = 0;

        let scan_id = self.next_scan_id;
        self.next_scan_id = self.next_scan_id.wrapping_add(1);
        self.active_scan_id = scan_id;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_scan_cancel = Some(Arc::clone(&cancel_flag));
        self.is_scanning = true;
        self.scan_progress_label = Some("Scanning...".to_string());

        let tab = self.active_tab;
        let path = self.current_path.clone();
        let apps = self.installed_apps.clone();
        let app_id = self.selected_app_id.clone();
        let tx = self.event_tx.clone();
        let ctx = self.ctx.clone();

        std::thread::spawn(move || {
            let result = match tab {
                NavigationTab::AllDownloads => {
                    scan_all_apps_background(&sess, &apps, scan_id, &cancel_flag, &tx, &ctx)
                }
                NavigationTab::CameraRoll | NavigationTab::RawBrowser => match sess.open_afc() {
                    Ok(mut client) => {
                        let tx_p = tx.clone();
                        let ctx_p = ctx.clone();
                        let path_label = path.clone();
                        client.list_directory_entries_cancellable(
                            &path,
                            Some(&cancel_flag),
                            Some(&move |done, total| {
                                let _ = tx_p.send(BackgroundEvent::ScanProgress {
                                    scan_id,
                                    label: format!(
                                        "Scanning {path_label}: {done}/{total} entries..."
                                    ),
                                });
                                ctx_p.request_repaint();
                            }),
                        )
                    }
                    Err(e) => Err(e),
                },
                NavigationTab::AppDocuments => {
                    if app_id.is_empty() {
                        Ok(Vec::new())
                    } else {
                        match sess.open_app_house_arrest(&app_id) {
                            Ok(mut client) => {
                                let tx_p = tx.clone();
                                let ctx_p = ctx.clone();
                                let app_label = app_id.clone();
                                client.list_directory_entries_cancellable(
                                    &path,
                                    Some(&cancel_flag),
                                    Some(&move |done, total| {
                                        let _ = tx_p.send(BackgroundEvent::ScanProgress {
                                            scan_id,
                                            label: format!(
                                                "Scanning {app_label}: {done}/{total} entries..."
                                            ),
                                        });
                                        ctx_p.request_repaint();
                                    }),
                                )
                            }
                            Err(e) => Err(e),
                        }
                    }
                }
            };

            let _ = tx.send(BackgroundEvent::ScanFinished {
                scan_id,
                path,
                result,
            });
            ctx.request_repaint();
        });
    }

    fn pick_folder_async(&self) {
        let tx = self.event_tx.clone();
        let ctx = self.ctx.clone();
        let start_dir = PathBuf::from(&self.target_pc_dir);

        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new();
            if start_dir.is_dir() {
                dialog = dialog.set_directory(&start_dir);
            }
            if let Some(folder) = dialog.pick_folder() {
                let _ = tx.send(BackgroundEvent::FolderPicked(folder));
                ctx.request_repaint();
            }
        });
    }

    fn is_transfer_active(&self) -> bool {
        matches!(self.transfer_status, TransferStatus::Transferring(_))
    }

    pub fn start_download(&mut self, files_to_download: Vec<AfcFileInfo>, reconnect_first: bool) {
        if files_to_download.is_empty() || self.is_transfer_active() {
            return;
        }
        let Some(sess) = self.session.clone() else {
            return;
        };

        let default_app_id =
            if self.active_tab == NavigationTab::AppDocuments && !self.selected_app_id.is_empty() {
                Some(self.selected_app_id.clone())
            } else {
                None
            };

        self.last_transfer_batch = Some(PendingTransferBatch {
            files: files_to_download.clone(),
            default_app_id: default_app_id.clone(),
        });

        let control = TransferControl::new();
        self.transfer_control = control.clone();

        let target_dir = PathBuf::from(&self.target_pc_dir);
        let options = TransferOptions {
            conflict_policy: ConflictPolicy::AutoRename,
            verify_checksum: self.verify_checksum,
            ..TransferOptions::default()
        };

        let Some(first) = files_to_download.first() else {
            return;
        };
        self.transfer_status = TransferStatus::Transferring(TransferProgress {
            current_filename: first.name.clone(),
            current_file_index: 1,
            total_files: files_to_download.len(),
            bytes_current_file: 0,
            total_bytes_current_file: first.size,
            bytes_overall: 0,
            total_bytes_overall: files_to_download.iter().map(|f| f.size).sum(),
            speed_mb_s: 0.0,
            eta_seconds: 0,
            paused: false,
        });

        let tx = self.event_tx.clone();
        let ctx = self.ctx.clone();

        std::thread::spawn(move || {
            let active_session = if reconnect_first {
                match sess.reconnect() {
                    Ok(fresh) => {
                        let _ = tx.send(BackgroundEvent::TransferSessionReconnected(Box::new(
                            fresh.clone(),
                        )));
                        fresh
                    }
                    Err(e) => {
                        let _ = tx.send(BackgroundEvent::Transfer(TransferStatus::Error {
                            message: e.to_string(),
                            hint: e.user_hint().to_string(),
                            can_retry: e.is_retryable(),
                            is_disconnect: e.is_disconnect(),
                        }));
                        ctx.request_repaint();
                        return;
                    }
                }
            } else {
                sess
            };

            let tx_p = tx.clone();
            let ctx_p = ctx.clone();
            let res = download_batch(
                &active_session,
                &files_to_download,
                default_app_id.as_deref(),
                &target_dir,
                &options,
                &control,
                move |progress| {
                    let _ = tx_p.send(BackgroundEvent::Transfer(TransferStatus::Transferring(
                        progress,
                    )));
                    ctx_p.request_repaint();
                },
            );

            match res {
                Ok(summary) => {
                    let verified_note = if options.verify_checksum {
                        " (SHA-256 verified)"
                    } else {
                        ""
                    };
                    let msg = format!(
                        "Downloaded {} file(s) to {}{verified_note}",
                        summary.files.len(),
                        target_dir.display()
                    );
                    let _ = tx.send(BackgroundEvent::Transfer(TransferStatus::Success(msg)));
                }
                Err(RustBridgeError::Cancelled) => {
                    let _ = tx.send(BackgroundEvent::Transfer(TransferStatus::Error {
                        message: "Transfer cancelled by user.".to_string(),
                        hint: "Incomplete temporary files were cleanly removed.".to_string(),
                        can_retry: true,
                        is_disconnect: false,
                    }));
                }
                Err(e) => {
                    let _ = tx.send(BackgroundEvent::Transfer(TransferStatus::Error {
                        message: e.to_string(),
                        hint: e.user_hint().to_string(),
                        can_retry: e.is_retryable(),
                        is_disconnect: e.is_disconnect(),
                    }));
                }
            }
            ctx.request_repaint();
        });
    }

    fn process_events(&mut self) {
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                BackgroundEvent::DevicesPolled(res) => {
                    self.device_poll_in_flight = false;
                    if let Ok(devices) = res {
                        let appeared = !devices.is_empty();
                        self.attached_devices = devices;
                        if appeared && self.session.is_none() && !self.manually_ejected {
                            self.connect_device_async(self.selected_udid.clone());
                        }
                    }
                }
                BackgroundEvent::Connected {
                    session,
                    devices,
                    apps,
                    dcim_albums,
                } => {
                    self.is_connecting = false;
                    self.session_stale = false;
                    self.connection_error = None;
                    self.attached_devices = devices;
                    self.selected_udid = Some(session.udid.clone());
                    self.installed_apps = apps;

                    if let Some(brave) = self
                        .installed_apps
                        .iter()
                        .find(|a| a.bundle_id.contains("brave"))
                    {
                        self.selected_app_id = brave.bundle_id.clone();
                    } else if let Some(chrome) = self
                        .installed_apps
                        .iter()
                        .find(|a| a.bundle_id.contains("chrome"))
                    {
                        self.selected_app_id = chrome.bundle_id.clone();
                    } else if let Some(first) = self.installed_apps.first() {
                        self.selected_app_id = first.bundle_id.clone();
                    }

                    self.dcim_albums = dcim_albums;
                    if let Some(latest) = self.dcim_albums.first() {
                        self.selected_album = latest.clone();
                    }

                    self.session = Some(*session);
                    self.load_directory_async();
                }
                BackgroundEvent::ConnectFailed {
                    devices,
                    error,
                    hint,
                } => {
                    self.is_connecting = false;
                    self.attached_devices = devices;
                    self.session = None;
                    self.file_entries.clear();
                    self.filtered_indices.clear();
                    self.installed_apps.clear();
                    self.dcim_albums.clear();
                    self.connection_error = Some((error, hint));
                }
                BackgroundEvent::ScanProgress { scan_id, label } => {
                    if scan_id == self.active_scan_id {
                        self.scan_progress_label = Some(label);
                    }
                }
                BackgroundEvent::ScanFinished {
                    scan_id,
                    path,
                    result,
                } => {
                    if scan_id != self.active_scan_id {
                        continue;
                    }
                    self.is_scanning = false;
                    self.scan_progress_label = None;
                    self.active_scan_cancel = None;

                    match result {
                        Ok(entries) => {
                            self.current_path = path;
                            self.file_entries = entries;
                            self.connection_error = None;
                            self.session_stale = false;
                            self.rebuild_filtered_cache();
                        }
                        Err(RustBridgeError::Cancelled) => {}
                        Err(e) => {
                            if e.is_disconnect() {
                                self.session_stale = true;
                            }
                            self.connection_error =
                                Some((e.to_string(), e.user_hint().to_string()));
                        }
                    }
                }
                BackgroundEvent::FolderPicked(folder) => {
                    self.target_pc_dir = folder.display().to_string();
                }
                BackgroundEvent::Transfer(status) => {
                    if let TransferStatus::Error {
                        is_disconnect: true,
                        ..
                    } = status
                    {
                        self.session_stale = true;
                    }
                    self.transfer_status = status;
                }
                BackgroundEvent::TransferSessionReconnected(fresh) => {
                    self.session = Some(*fresh);
                    self.session_stale = false;
                    self.connection_error = None;
                }
            }
        }
    }
}

fn scan_all_apps_background(
    sess: &ActiveSession,
    apps: &[InstalledApp],
    scan_id: u64,
    cancel: &AtomicBool,
    tx: &Sender<BackgroundEvent>,
    ctx: &egui::Context,
) -> Result<Vec<AfcFileInfo>> {
    let mut all_files = Vec::new();
    let total_apps = apps.len();

    for (idx, app) in apps.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(RustBridgeError::Cancelled);
        }

        let _ = tx.send(BackgroundEvent::ScanProgress {
            scan_id,
            label: format!("Scanning app {}/{total_apps}: {}...", idx + 1, app.name),
        });
        ctx.request_repaint();

        let mut client = match sess.open_app_house_arrest(&app.bundle_id) {
            Ok(c) => c,
            Err(e) if e.is_disconnect() => return Err(e),
            Err(_) => continue,
        };

        let entries =
            match client.list_directory_entries_cancellable("/Documents", Some(cancel), None) {
                Ok(e) => e,
                Err(RustBridgeError::Cancelled) => return Err(RustBridgeError::Cancelled),
                Err(e) if e.is_disconnect() => return Err(e),
                Err(_) => continue,
            };

        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                return Err(RustBridgeError::Cancelled);
            }
            if entry.is_dir {
                if let Ok(sub_entries) =
                    client.list_directory_entries_cancellable(&entry.path, Some(cancel), None)
                {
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

    all_files.sort_by_key(|a| std::cmp::Reverse(a.size));
    Ok(all_files)
}

impl App for RustBridgeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_events();

        // Periodically check for newly plugged devices when disconnected (non-blocking).
        if self.session.is_none()
            && !self.is_connecting
            && !self.manually_ejected
            && self.last_device_poll.elapsed() >= AUTO_SCAN_INTERVAL
        {
            self.poll_devices_background();
        }
        if self.session.is_none() && !self.manually_ejected {
            ctx.request_repaint_after(AUTO_SCAN_INTERVAL);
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
                let action = render_header(
                    ui,
                    self.session.is_some(),
                    self.is_connecting,
                    dev_name,
                    self.selected_udid.as_deref(),
                    &self.attached_devices,
                );

                if action.refresh {
                    let target = self.selected_udid.clone();
                    self.connect_device_async(target);
                }
                if action.disconnect {
                    self.disconnect_device();
                }
                if let Some(new_udid) = action.select_udid {
                    self.selected_udid = Some(new_udid.clone());
                    self.connect_device_async(Some(new_udid));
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
                let action = render_transfer_bar(
                    ui,
                    &self.target_pc_dir,
                    self.selected_files.len(),
                    &mut self.verify_checksum,
                    &self.transfer_status,
                );

                if action.browse_dir {
                    self.pick_folder_async();
                }
                if action.start_download {
                    let files: Vec<AfcFileInfo> = self
                        .file_entries
                        .iter()
                        .filter(|e| self.selected_files.contains(&e.selection_key()) && !e.is_dir)
                        .cloned()
                        .collect();
                    let need_reconnect = self.session_stale;
                    self.start_download(files, need_reconnect);
                }
                if action.toggle_pause {
                    let next = !self.transfer_control.is_paused();
                    self.transfer_control.set_paused(next);
                    if let TransferStatus::Transferring(ref mut p) = self.transfer_status {
                        p.paused = next;
                    }
                }
                if action.cancel {
                    self.transfer_control.cancel();
                }
                if action.retry {
                    if let Some(batch) = self.last_transfer_batch.clone() {
                        self.transfer_status = TransferStatus::Idle;
                        if let Some(app_id) = batch.default_app_id {
                            self.selected_app_id = app_id;
                        }
                        self.start_download(batch.files, true);
                    }
                }
                if action.dismiss {
                    self.transfer_status = TransferStatus::Idle;
                }
            });

        // Central Content Area
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(Theme::BG_PRIMARY)
                    .inner_margin(12.0),
            )
            .show(ctx, |ui| {
                if let Some(sess) = self.session.clone() {
                    render_device_card(ui, &sess.info);
                    ui.add_space(8.0);

                    let prev_tab = self.active_tab;
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(
                                self.active_tab == NavigationTab::AllDownloads,
                                "📥 All App Downloads",
                            )
                            .clicked()
                        {
                            self.active_tab = NavigationTab::AllDownloads;
                            self.current_path = "All App Downloads".to_string();
                        }
                        if ui
                            .selectable_label(
                                self.active_tab == NavigationTab::CameraRoll,
                                "📸 Camera Roll (DCIM)",
                            )
                            .clicked()
                        {
                            self.active_tab = NavigationTab::CameraRoll;
                            let album = if !self.selected_album.is_empty() {
                                self.selected_album.clone()
                            } else {
                                self.dcim_albums
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| "100APPLE".to_string())
                            };
                            self.current_path = format!("/DCIM/{album}");
                        }
                        if ui
                            .selectable_label(
                                self.active_tab == NavigationTab::AppDocuments,
                                "📦 By App (Files & Docs)",
                            )
                            .clicked()
                        {
                            self.active_tab = NavigationTab::AppDocuments;
                            self.current_path = "/Documents".to_string();
                        }
                        if ui
                            .selectable_label(
                                self.active_tab == NavigationTab::RawBrowser,
                                "🗂️ Advanced File System",
                            )
                            .clicked()
                        {
                            self.active_tab = NavigationTab::RawBrowser;
                            self.current_path = "/".to_string();
                        }
                    });

                    ui.add_space(6.0);

                    match self.active_tab {
                        NavigationTab::AllDownloads => {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(
                                        "Unified view of downloads across file-sharing iOS apps.",
                                    )
                                    .color(Theme::TEXT_MUTED)
                                    .size(12.0),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add_enabled(
                                                !self.is_scanning,
                                                egui::Button::new("🔄 Rescan All Apps"),
                                            )
                                            .clicked()
                                        {
                                            self.load_directory_async();
                                        }
                                    },
                                );
                            });
                        }

                        NavigationTab::CameraRoll => {
                            if !self.dcim_albums.is_empty() {
                                let mut switch_album: Option<String> = None;
                                let mut switch_all_albums = false;

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("Album:").color(Theme::TEXT_MUTED).size(12.0),
                                    );
                                    for album in &self.dcim_albums {
                                        let is_selected =
                                            self.current_path == format!("/DCIM/{album}");
                                        let label = if Some(album) == self.dcim_albums.first() {
                                            format!("⚡ Latest ({album})")
                                        } else {
                                            album.clone()
                                        };
                                        if ui.selectable_label(is_selected, label).clicked() {
                                            switch_album = Some(album.clone());
                                        }
                                    }
                                    if ui
                                        .selectable_label(
                                            self.current_path == "/DCIM",
                                            "📁 All Albums",
                                        )
                                        .clicked()
                                    {
                                        switch_all_albums = true;
                                    }
                                });

                                if let Some(album) = switch_album {
                                    self.selected_album = album.clone();
                                    self.current_path = format!("/DCIM/{album}");
                                    self.load_directory_async();
                                }
                                if switch_all_albums {
                                    self.current_path = "/DCIM".to_string();
                                    self.load_directory_async();
                                }
                            }
                        }

                        NavigationTab::AppDocuments => {
                            if !self.installed_apps.is_empty() {
                                let mut switch_app: Option<String> = None;

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("Select App:")
                                            .color(Theme::TEXT_MUTED)
                                            .size(12.0),
                                    );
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
                                    self.load_directory_async();
                                }
                            }
                        }

                        NavigationTab::RawBrowser => {
                            ui.label(
                                RichText::new(
                                    "Browsing raw Apple File Conduit media partition root.",
                                )
                                .color(Theme::TEXT_MUTED)
                                .size(12.0),
                            );
                        }
                    }

                    if prev_tab != self.active_tab {
                        self.load_directory_async();
                    }

                    ui.add_space(8.0);

                    if let Some((err, hint)) = self.connection_error.clone() {
                        let stale = self.session_stale;
                        egui::Frame::none()
                            .fill(Theme::BG_CARD)
                            .stroke(egui::Stroke::new(1.0_f32, Theme::ACCENT_AMBER))
                            .rounding(Theme::CARD_RADIUS)
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(format!("⚠️ {err}"))
                                                .color(Theme::ACCENT_AMBER)
                                                .size(12.0),
                                        );
                                        ui.label(
                                            RichText::new(hint).color(Theme::TEXT_MUTED).size(11.0),
                                        );
                                    });
                                    if stale {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("🔌 Reconnect").clicked() {
                                                    let target = self.selected_udid.clone();
                                                    self.connect_device_async(target);
                                                }
                                            },
                                        );
                                    }
                                });
                            });
                        ui.add_space(6.0);
                    }

                    let transfer_active = self.is_transfer_active();
                    let explorer_actions = render_file_explorer(
                        ui,
                        FileExplorerState {
                            current_path: &self.current_path,
                            entries: &self.file_entries,
                            filtered_indices: &self.filtered_indices,
                            selected_files: &mut self.selected_files,
                            selected_bytes: self.selected_bytes,
                            search_query: &mut self.search_query,
                            filter: &mut self.filter,
                            is_scanning: self.is_scanning,
                            scan_progress_label: self.scan_progress_label.as_deref(),
                            transfer_active,
                        },
                    );

                    if explorer_actions.filter_changed {
                        self.rebuild_filtered_cache();
                    }
                    if explorer_actions.selection_changed {
                        self.recompute_selected_bytes();
                    }
                    if explorer_actions.cancel_scan {
                        self.cancel_active_scan();
                    }
                    if let Some(p) = explorer_actions.navigate_to {
                        self.current_path = p;
                        self.load_directory_async();
                    }
                    if let Some(entry) = explorer_actions.download_single {
                        let need_reconnect = self.session_stale;
                        self.start_download(vec![entry], need_reconnect);
                    }
                } else {
                    let err_pair = self.connection_error.clone();
                    let is_connecting = self.is_connecting;
                    let mut do_retry = false;
                    let mut pick_udid: Option<String> = None;
                    let devices = self.attached_devices.clone();

                    render_empty_state(
                        ui,
                        is_connecting,
                        err_pair.as_ref().map(|(e, h)| (e.as_str(), h.as_str())),
                        &devices,
                        || do_retry = true,
                        |udid| pick_udid = Some(udid),
                    );

                    if let Some(udid) = pick_udid {
                        self.selected_udid = Some(udid.clone());
                        self.connect_device_async(Some(udid));
                    } else if do_retry {
                        let target = self.selected_udid.clone();
                        self.connect_device_async(target);
                    }
                }
            });
    }
}

fn render_empty_state(
    ui: &mut Ui,
    is_connecting: bool,
    error_info: Option<(&str, &str)>,
    devices: &[UsbDevice],
    on_retry: impl FnOnce(),
    mut on_pick_device: impl FnMut(String),
) {
    ui.vertical_centered(|ui| {
        ui.add_space(50.0);
        ui.label(RichText::new("📱").size(56.0));
        ui.add_space(10.0);
        ui.label(
            RichText::new("Connect Your iPhone")
                .strong()
                .size(20.0)
                .color(Theme::TEXT_PRIMARY),
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "Plug in your iPhone via USB, unlock the screen, and tap 'Trust This Computer'.",
            )
            .color(Theme::TEXT_MUTED)
            .size(13.0),
        );

        if is_connecting {
            ui.add_space(16.0);
            ui.spinner();
            ui.label(
                RichText::new("Establishing secure USB session...")
                    .color(Theme::ACCENT_PRIMARY)
                    .size(12.0),
            );
        } else if let Some((err, hint)) = error_info {
            ui.add_space(16.0);
            egui::Frame::none()
                .fill(Theme::BG_CARD)
                .stroke(egui::Stroke::new(1.0_f32, Theme::ACCENT_AMBER))
                .rounding(Theme::CARD_RADIUS)
                .inner_margin(10.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("Notice: {err}"))
                            .color(Theme::ACCENT_AMBER)
                            .size(12.0),
                    );
                    ui.label(RichText::new(hint).color(Theme::TEXT_MUTED).size(11.0));
                });
        }

        if devices.len() > 1 {
            ui.add_space(14.0);
            ui.label(
                RichText::new("Multiple USB devices detected — choose one:")
                    .color(Theme::TEXT_PRIMARY)
                    .size(12.0),
            );
            ui.add_space(6.0);
            for dev in devices {
                let label = format!("📱 Connect to {} (id={})", dev.serial_number, dev.device_id);
                if ui.button(label).clicked() {
                    on_pick_device(dev.serial_number.clone());
                }
            }
        }

        ui.add_space(20.0);
        let scan_btn = egui::Button::new(
            RichText::new("🔌 Scan for Device")
                .size(14.0)
                .strong()
                .color(Theme::TEXT_PRIMARY),
        )
        .fill(Theme::ACCENT_PRIMARY);

        if ui.add_enabled(!is_connecting, scan_btn).clicked() {
            on_retry();
        }
    });
}
