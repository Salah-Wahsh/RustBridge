use std::env;
use std::process::ExitCode;

use eframe::NativeOptions;
use egui::ViewportBuilder;
use rustbridge::cli::run_cli;
use rustbridge::gui::RustBridgeApp;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();

    if args.len() > 1 {
        return run_cli(&args);
    }

    let options = NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("RustBridge — Modern iPhone Transfer")
            .with_inner_size([1000.0, 700.0])
            .with_min_inner_size([760.0, 500.0])
            .with_active(true),
        ..Default::default()
    };

    match eframe::run_native(
        "RustBridge",
        options,
        Box::new(|cc| Ok(Box::new(RustBridgeApp::new(cc)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Failed to start RustBridge GUI: {e}");
            ExitCode::FAILURE
        }
    }
}
