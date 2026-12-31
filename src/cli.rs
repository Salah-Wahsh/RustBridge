use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use crate::core::error::{Result, RustBridgeError};
use crate::core::lockdown::ActiveSession;
use crate::core::transfer::{
    download_file_to_path, resolve_destination_path, sanitize_filename, ConflictPolicy,
    TransferControl, TransferOptions,
};
use crate::core::transport::{UnixSocketTransport, UsbmuxTransport};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, PartialEq, Eq)]
pub enum CliCommand {
    Help,
    Version,
    Devices,
    Info {
        udid: Option<String>,
    },
    List {
        path: String,
        udid: Option<String>,
    },
    Apps {
        udid: Option<String>,
    },
    ListApp {
        app_id: String,
        path: String,
        udid: Option<String>,
    },
    Pull {
        remote_path: String,
        local_path: Option<PathBuf>,
        udid: Option<String>,
        verify: bool,
        conflict_policy: ConflictPolicy,
    },
    PullApp {
        app_id: String,
        remote_path: String,
        local_path: Option<PathBuf>,
        udid: Option<String>,
        verify: bool,
        conflict_policy: ConflictPolicy,
    },
}

pub fn parse_cli_args(args: &[String]) -> std::result::Result<CliCommand, String> {
    let Some(cmd) = args.get(1).map(String::as_str) else {
        return Ok(CliCommand::Help);
    };

    match cmd {
        "--help" | "-h" | "help" => return Ok(CliCommand::Help),
        "--version" | "-V" | "version" => return Ok(CliCommand::Version),
        _ => {}
    }

    let mut udid: Option<String> = None;
    let mut verify = false;
    let mut conflict_policy = ConflictPolicy::AutoRename;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 2;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--udid" | "-u" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "Missing value for --udid <UDID>".to_string())?;
                if val.is_empty() || val.starts_with('-') {
                    return Err("Invalid empty value for --udid".to_string());
                }
                udid = Some(val.clone());
                i += 2;
            }
            "--verify" => {
                verify = true;
                i += 1;
            }
            "--overwrite" => {
                conflict_policy = ConflictPolicy::Overwrite;
                i += 1;
            }
            "--skip-existing" => {
                conflict_policy = ConflictPolicy::Skip;
                i += 1;
            }
            "--help" | "-h" => return Ok(CliCommand::Help),
            other if other.starts_with('-') => {
                return Err(format!(
                    "Unknown flag '{other}'. Run 'rustbridge --help' for usage."
                ));
            }
            pos => {
                positionals.push(pos.to_string());
                i += 1;
            }
        }
    }

    match cmd {
        "devices" => {
            if !positionals.is_empty() {
                return Err("Usage: rustbridge devices".to_string());
            }
            Ok(CliCommand::Devices)
        }
        "info" => {
            if !positionals.is_empty() {
                return Err("Usage: rustbridge info [--udid <UDID>]".to_string());
            }
            Ok(CliCommand::Info { udid })
        }
        "list" => {
            if positionals.len() > 1 {
                return Err("Usage: rustbridge list [remote_dir] [--udid <UDID>]".to_string());
            }
            let path = positionals
                .into_iter()
                .next()
                .unwrap_or_else(|| "/DCIM".to_string());
            Ok(CliCommand::List { path, udid })
        }
        "apps" => {
            if !positionals.is_empty() {
                return Err("Usage: rustbridge apps [--udid <UDID>]".to_string());
            }
            Ok(CliCommand::Apps { udid })
        }
        "list-app" => {
            let mut iter = positionals.into_iter();
            let Some(app_id) = iter.next() else {
                return Err(
                    "Usage: rustbridge list-app <bundle_id> [remote_dir] [--udid <UDID>]"
                        .to_string(),
                );
            };
            let path = iter.next().unwrap_or_else(|| "/Documents".to_string());
            if iter.next().is_some() {
                return Err(
                    "Usage: rustbridge list-app <bundle_id> [remote_dir] [--udid <UDID>]"
                        .to_string(),
                );
            }
            Ok(CliCommand::ListApp { app_id, path, udid })
        }
        "pull" => {
            let mut iter = positionals.into_iter();
            let Some(remote_path) = iter.next() else {
                return Err(
                    "Usage: rustbridge pull <remote_path> [local_path] [--udid <UDID>] [--verify] [--overwrite | --skip-existing]"
                        .to_string(),
                );
            };
            let local_path = iter.next().map(PathBuf::from);
            if iter.next().is_some() {
                return Err(
                    "Usage: rustbridge pull <remote_path> [local_path] [--udid <UDID>] [--verify] [--overwrite | --skip-existing]"
                        .to_string(),
                );
            }
            Ok(CliCommand::Pull {
                remote_path,
                local_path,
                udid,
                verify,
                conflict_policy,
            })
        }
        "pull-app" => {
            let mut iter = positionals.into_iter();
            let (Some(app_id), Some(remote_path)) = (iter.next(), iter.next()) else {
                return Err(
                    "Usage: rustbridge pull-app <bundle_id> <remote_path> [local_path] [--udid <UDID>] [--verify] [--overwrite | --skip-existing]"
                        .to_string(),
                );
            };
            let local_path = iter.next().map(PathBuf::from);
            if iter.next().is_some() {
                return Err(
                    "Usage: rustbridge pull-app <bundle_id> <remote_path> [local_path] [--udid <UDID>] [--verify] [--overwrite | --skip-existing]"
                        .to_string(),
                );
            }
            Ok(CliCommand::PullApp {
                app_id,
                remote_path,
                local_path,
                udid,
                verify,
                conflict_policy,
            })
        }
        other => Err(format!(
            "Unknown command '{other}'. Run 'rustbridge --help' for available commands."
        )),
    }
}

pub fn run_cli(args: &[String]) -> ExitCode {
    let transport: Arc<dyn UsbmuxTransport> = Arc::new(UnixSocketTransport::default());
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let show_progress = stderr.is_terminal();
    run_cli_internal(args, transport, &mut stdout, &mut stderr, show_progress)
}

pub fn run_cli_with_transport<Out: Write, Err: Write>(
    args: &[String],
    transport: Arc<dyn UsbmuxTransport>,
    out: &mut Out,
    err: &mut Err,
) -> ExitCode {
    run_cli_internal(args, transport, out, err, false)
}

fn run_cli_internal<Out: Write, Err: Write>(
    args: &[String],
    transport: Arc<dyn UsbmuxTransport>,
    out: &mut Out,
    err: &mut Err,
    show_progress: bool,
) -> ExitCode {
    let command = match parse_cli_args(args) {
        Ok(cmd) => cmd,
        Err(msg) => {
            let _ = writeln!(err, "Error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    match execute_command(command, transport, out, err, show_progress) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(err, "Error: {e}");
            let _ = writeln!(err, "Hint: {}", e.user_hint());
            ExitCode::FAILURE
        }
    }
}

fn execute_command<Out: Write, Err: Write>(
    cmd: CliCommand,
    transport: Arc<dyn UsbmuxTransport>,
    out: &mut Out,
    err: &mut Err,
    show_progress: bool,
) -> Result<()> {
    match cmd {
        CliCommand::Help => {
            write_help(out);
            Ok(())
        }
        CliCommand::Version => {
            let _ = writeln!(out, "rustbridge {APP_VERSION}");
            Ok(())
        }
        CliCommand::Devices => {
            let devices = ActiveSession::list_devices_with(transport.as_ref())?;
            if devices.is_empty() {
                let _ = writeln!(out, "No USB-connected iOS devices found.");
            } else {
                let _ = writeln!(out, "Found {} USB device(s):", devices.len());
                for dev in devices {
                    let _ = writeln!(
                        out,
                        "  [id={}] {} ({})",
                        dev.device_id, dev.serial_number, dev.connection_type
                    );
                }
            }
            Ok(())
        }
        CliCommand::Info { udid } => {
            let sess = ActiveSession::open_device_with_transport(transport, udid.as_deref())?;
            let _ = writeln!(out, "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            let _ = writeln!(out, "  Device Name    : {}", sess.info.device_name);
            let _ = writeln!(out, "  Model          : {}", sess.info.product_type);
            let _ = writeln!(out, "  iOS Version    : {}", sess.info.product_version);
            let _ = writeln!(out, "  UDID           : {}", sess.info.udid);
            if let Some(b) = sess.info.battery_capacity {
                let charging = if sess.info.battery_is_charging.unwrap_or(false) {
                    " (Charging)"
                } else {
                    ""
                };
                let _ = writeln!(out, "  Battery        : {b}%{charging}");
            }
            if let (Some(t), Some(f)) = (sess.info.total_disk_bytes, sess.info.free_disk_bytes) {
                let _ = writeln!(
                    out,
                    "  Storage        : {:.2} GB free of {:.2} GB",
                    (f as f64) / 1e9,
                    (t as f64) / 1e9
                );
            }
            let _ = writeln!(out, "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            Ok(())
        }
        CliCommand::List { path, udid } => {
            let sess = ActiveSession::open_device_with_transport(transport, udid.as_deref())?;
            let mut afc = sess.open_afc()?;
            let entries = afc.list_directory_entries(&path)?;
            for e in entries {
                let kind = if e.is_dir { "<DIR>" } else { "" };
                let _ = writeln!(out, "{kind:8} {:>12}  {}", e.size, e.name);
            }
            Ok(())
        }
        CliCommand::Apps { udid } => {
            let sess = ActiveSession::open_device_with_transport(transport, udid.as_deref())?;
            let apps = sess.list_sharing_apps()?;
            let _ = writeln!(out, "Found {} app(s) with File Sharing:", apps.len());
            for app in apps {
                let _ = writeln!(out, "  {:<30} ({})", app.name, app.bundle_id);
            }
            Ok(())
        }
        CliCommand::ListApp { app_id, path, udid } => {
            let sess = ActiveSession::open_device_with_transport(transport, udid.as_deref())?;
            let mut afc = sess.open_app_house_arrest(&app_id)?;
            let entries = afc.list_directory_entries(&path)?;
            for e in entries {
                let kind = if e.is_dir { "<DIR>" } else { "" };
                let _ = writeln!(out, "{kind:8} {:>12}  {}", e.size, e.name);
            }
            Ok(())
        }
        CliCommand::Pull {
            remote_path,
            local_path,
            udid,
            verify,
            conflict_policy,
        } => {
            let dest = resolve_cli_pull_dest(&remote_path, local_path.as_deref(), conflict_policy)?;
            let Some(dest_path) = dest else {
                let _ = writeln!(out, "Skipped existing file for '{remote_path}'.");
                return Ok(());
            };
            let sess = ActiveSession::open_device_with_transport(transport, udid.as_deref())?;
            let mut afc = sess.open_afc()?;
            let expected_size = afc.stat_entry(&remote_path).ok().map(|s| s.size);
            let opts = TransferOptions {
                verify_checksum: verify,
                conflict_policy,
                ..TransferOptions::default()
            };
            let control = TransferControl::new();
            let started = Instant::now();
            let mut last_print = Instant::now();
            let mut printed_progress = false;
            let res = download_file_to_path(
                &mut afc,
                &remote_path,
                expected_size,
                &dest_path,
                &opts,
                &control,
                |_, done| {
                    if show_progress && last_print.elapsed().as_millis() >= 250 {
                        let mb = (done as f64) / (1024.0 * 1024.0);
                        let secs = started.elapsed().as_secs_f64().max(0.05);
                        let rate = mb / secs;
                        if let Some(total) = expected_size.filter(|&t| t > 0) {
                            let pct = ((done as f64) / (total as f64) * 100.0).min(100.0);
                            let _ = write!(
                                err,
                                "\rPulling... {mb:.1} MB ({pct:.1}%) at {rate:.1} MB/s   "
                            );
                        } else {
                            let _ = write!(err, "\rPulling... {mb:.1} MB at {rate:.1} MB/s   ");
                        }
                        let _ = err.flush();
                        printed_progress = true;
                        last_print = Instant::now();
                    }
                },
            )?;
            if printed_progress {
                let _ = writeln!(err);
            }
            print_transfer_summary(out, &res);
            Ok(())
        }
        CliCommand::PullApp {
            app_id,
            remote_path,
            local_path,
            udid,
            verify,
            conflict_policy,
        } => {
            let dest = resolve_cli_pull_dest(&remote_path, local_path.as_deref(), conflict_policy)?;
            let Some(dest_path) = dest else {
                let _ = writeln!(out, "Skipped existing file for '{remote_path}'.");
                return Ok(());
            };
            let sess = ActiveSession::open_device_with_transport(transport, udid.as_deref())?;
            let mut afc = sess.open_app_house_arrest(&app_id)?;
            let expected_size = afc.stat_entry(&remote_path).ok().map(|s| s.size);
            let opts = TransferOptions {
                verify_checksum: verify,
                conflict_policy,
                ..TransferOptions::default()
            };
            let control = TransferControl::new();
            let started = Instant::now();
            let mut last_print = Instant::now();
            let mut printed_progress = false;
            let res = download_file_to_path(
                &mut afc,
                &remote_path,
                expected_size,
                &dest_path,
                &opts,
                &control,
                |_, done| {
                    if show_progress && last_print.elapsed().as_millis() >= 250 {
                        let mb = (done as f64) / (1024.0 * 1024.0);
                        let secs = started.elapsed().as_secs_f64().max(0.05);
                        let rate = mb / secs;
                        if let Some(total) = expected_size.filter(|&t| t > 0) {
                            let pct = ((done as f64) / (total as f64) * 100.0).min(100.0);
                            let _ = write!(
                                err,
                                "\rPulling... {mb:.1} MB ({pct:.1}%) at {rate:.1} MB/s   "
                            );
                        } else {
                            let _ = write!(err, "\rPulling... {mb:.1} MB at {rate:.1} MB/s   ");
                        }
                        let _ = err.flush();
                        printed_progress = true;
                        last_print = Instant::now();
                    }
                },
            )?;
            if printed_progress {
                let _ = writeln!(err);
            }
            print_transfer_summary(out, &res);
            Ok(())
        }
    }
}

fn resolve_cli_pull_dest(
    remote_path: &str,
    local_arg: Option<&Path>,
    policy: ConflictPolicy,
) -> Result<Option<PathBuf>> {
    let remote_filename = sanitize_filename(remote_path)?;
    match local_arg {
        None => resolve_destination_path(Path::new("."), &remote_filename, policy),
        Some(p) if p.is_dir() => resolve_destination_path(p, &remote_filename, policy),
        Some(p) => {
            let parent = p
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let name = p.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                RustBridgeError::InvalidPath {
                    path: p.display().to_string(),
                    reason: "local destination path has no valid filename".to_string(),
                }
            })?;
            resolve_destination_path(parent, name, policy)
        }
    }
}

fn print_transfer_summary<Out: Write>(
    out: &mut Out,
    res: &crate::core::transfer::TransferFileResult,
) {
    if res.skipped {
        let _ = writeln!(out, "Skipped existing file: {}", res.local_path.display());
    } else if let Some(ref hash) = res.sha256_hex {
        let _ = writeln!(
            out,
            "Downloaded {} bytes to {} (sha256: {hash})",
            res.bytes_written,
            res.local_path.display()
        );
    } else {
        let _ = writeln!(
            out,
            "Downloaded {} bytes to {}",
            res.bytes_written,
            res.local_path.display()
        );
    }
}

fn write_help<Out: Write>(out: &mut Out) {
    let _ = writeln!(
        out,
        "RustBridge {APP_VERSION} — Reliable, pure-Rust iPhone USB transfer & file manager for Linux"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "USAGE:");
    let _ = writeln!(
        out,
        "  rustbridge                                              Launch GUI"
    );
    let _ = writeln!(
        out,
        "  rustbridge devices                                      List attached USB devices"
    );
    let _ = writeln!(
        out,
        "  rustbridge info [--udid <UDID>]                         Show device telemetry"
    );
    let _ = writeln!(out, "  rustbridge list [remote_dir] [--udid <UDID>]            List AFC directory (default /DCIM)");
    let _ = writeln!(
        out,
        "  rustbridge apps [--udid <UDID>]                         List file-sharing apps"
    );
    let _ = writeln!(
        out,
        "  rustbridge list-app <bundle_id> [dir] [--udid <UDID>]   List app container directory"
    );
    let _ = writeln!(out, "  rustbridge pull <remote> [local] [OPTIONS]              Download file atomically via AFC");
    let _ = writeln!(
        out,
        "  rustbridge pull-app <bundle_id> <remote> [local] [OPTS] Download file from app sandbox"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "OPTIONS:");
    let _ = writeln!(
        out,
        "  -u, --udid <UDID>    Select a specific device when multiple iOS devices are attached"
    );
    let _ = writeln!(
        out,
        "      --verify         Verify file integrity with streaming + read-back SHA-256"
    );
    let _ = writeln!(
        out,
        "      --overwrite      Atomically overwrite existing local file instead of renaming"
    );
    let _ = writeln!(
        out,
        "      --skip-existing  Skip transfer if local destination file already exists"
    );
    let _ = writeln!(out, "  -V, --version        Print version");
    let _ = writeln!(out, "  -h, --help           Show this help");
}
