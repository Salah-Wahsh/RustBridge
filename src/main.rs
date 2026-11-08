mod core;
mod gui;

use std::env;
use eframe::NativeOptions;
use egui::ViewportBuilder;
use crate::core::lockdown::ActiveSession;
use crate::gui::RustBridgeApp;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = env::args().collect();

    // Check if user requested CLI mode
    if args.len() > 1 && (args[1] == "--help" || args[1] == "-h" || args[1] == "info" || args[1] == "list") {
        run_cli(&args);
        return Ok(());
    }

    // Default: Launch the sleek modern GUI
    let options = NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("RustBridge — Modern iPhone Transfer")
            .with_inner_size([960.0, 680.0])
            .with_min_inner_size([740.0, 480.0])
            .with_active(true),
        ..Default::default()
    };

    eframe::run_native(
        "RustBridge",
        options,
        Box::new(|cc| Ok(Box::new(RustBridgeApp::new(cc)))),
    )
}

fn run_cli(args: &[String]) {
    match args[1].as_str() {
        "info" => {
            println!("⚡ RustBridge CLI — Querying connected device...");
            match ActiveSession::open_first_device() {
                Ok(sess) => {
                    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                    println!("  Device Name    : {}", sess.info.device_name);
                    println!("  Model          : {}", sess.info.product_type);
                    println!("  iOS Version    : {}", sess.info.product_version);
                    println!("  UDID           : {}", sess.info.udid);
                    if let Some(b) = sess.info.battery_capacity {
                        println!("  Battery        : {}% {}", b, if sess.info.battery_is_charging.unwrap_or(false) { "⚡ (Charging)" } else { "" });
                    }
                    if let (Some(t), Some(f)) = (sess.info.total_disk_bytes, sess.info.free_disk_bytes) {
                        println!("  Storage        : {:.2} GB free of {:.2} GB", (f as f64) / 1e9, (t as f64) / 1e9);
                    }
                    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                }
                Err(e) => eprintln!("❌ Error: {}", e),
            }
        }
        "list" => {
            let path = args.get(2).map(|s| s.as_str()).unwrap_or("/DCIM");
            println!("⚡ Listing '{}'...", path);
            match ActiveSession::open_first_device() {
                Ok(sess) => match sess.open_afc() {
                    Ok(mut afc) => match afc.list_directory_entries(path) {
                        Ok(entries) => {
                            for e in entries {
                                println!("{:8} {:>10}  {}", if e.is_dir { "<DIR>" } else { "" }, e.size, e.name);
                            }
                        }
                        Err(e) => eprintln!("❌ Failed to list: {}", e),
                    },
                    Err(e) => eprintln!("❌ AFC Error: {}", e),
                },
                Err(e) => eprintln!("❌ Connection Error: {}", e),
            }
        }
        _ => {
            println!("⚡ RustBridge — Blazing fast, pure Rust iPhone manager for Linux");
            println!("Usage:");
            println!("  rustbridge            Launch dynamic modern GUI");
            println!("  rustbridge info       Query connected iPhone details in terminal");
            println!("  rustbridge list [dir] List files on iPhone (default /DCIM)");
            println!("  rustbridge --help     Show this help");
        }
    }
}
