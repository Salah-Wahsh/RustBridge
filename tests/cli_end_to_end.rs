mod common;

use std::fs;
use std::process::ExitCode;
use std::sync::Arc;

use common::{FaultInjection, MockDevice, MockTransport};
use rustbridge::cli::run_cli_with_transport;
use tempfile::tempdir;

fn run(args: &[&str], transport: Arc<MockTransport>) -> (ExitCode, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli_with_transport(&owned, transport, &mut out, &mut err);
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

#[test]
fn cli_devices_info_list_apps_and_list_app() {
    let dev1 = MockDevice::sample(1, "UDID-AAA", "Alpha iPhone");
    let dev2 = MockDevice::sample(2, "UDID-BBB", "Beta iPad");
    let transport = Arc::new(MockTransport::with_devices(vec![dev1, dev2]));

    let (code, out, err) = run(&["rustbridge", "devices"], transport.clone());
    assert_eq!(code, ExitCode::SUCCESS, "stderr: {err}");
    assert!(out.contains("UDID-AAA"));
    assert!(out.contains("UDID-BBB"));

    let (code, out, err) = run(
        &["rustbridge", "info", "--udid", "UDID-BBB"],
        transport.clone(),
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr: {err}");
    assert!(out.contains("Beta iPad"));
    assert!(out.contains("UDID-BBB"));

    let (code, out, err) = run(
        &["rustbridge", "list", "/DCIM/100APPLE", "--udid", "UDID-AAA"],
        transport.clone(),
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr: {err}");
    assert!(out.contains("IMG_0001.HEIC"));
    assert!(out.contains("صورة_القاهرة_🌅.heic"));

    let (code, out, err) = run(&["rustbridge", "apps"], transport.clone());
    assert_eq!(code, ExitCode::SUCCESS, "stderr: {err}");
    assert!(out.contains("org.videolan.vlc-ios"));
    assert!(out.contains("com.brave.ios.browser"));
    assert!(!out.contains("com.example.private"));

    let (code, out, err) = run(
        &[
            "rustbridge",
            "list-app",
            "org.videolan.vlc-ios",
            "/Documents",
        ],
        transport,
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr: {err}");
    assert!(out.contains("movie.mkv"));
}

#[test]
fn cli_pull_and_pull_app_with_verify_and_failure_cleanup() {
    let dev = MockDevice::sample(1, "UDID-PULL", "Salah's iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let dir = tempdir().unwrap();

    let out_photo = dir.path().join("photo.heic");
    let (code, out, err) = run(
        &[
            "rustbridge",
            "pull",
            "/DCIM/100APPLE/IMG_0001.HEIC",
            out_photo.to_str().unwrap(),
            "--verify",
        ],
        transport.clone(),
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr: {err}");
    assert!(out.contains("sha256:"));
    assert_eq!(fs::read(&out_photo).unwrap(), b"fake-heic-photo-data-12345");

    let out_movie = dir.path().join("movie.mkv");
    let (code, out, err) = run(
        &[
            "rustbridge",
            "pull-app",
            "org.videolan.vlc-ios",
            "/Documents/movie.mkv",
            out_movie.to_str().unwrap(),
            "--verify",
        ],
        transport.clone(),
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr: {err}");
    assert!(out.contains("sha256:"));
    assert_eq!(fs::read(&out_movie).unwrap().len(), 512 * 1024);

    // Cable unplug during pull-app MUST exit non-zero and leave NO corrupt file behind
    transport.set_fault(FaultInjection::DropAfterReadBytes(16 * 1024));
    let out_broken = dir.path().join("should_not_exist.mkv");
    let (code, _out, err) = run(
        &[
            "rustbridge",
            "pull-app",
            "org.videolan.vlc-ios",
            "/Documents/movie.mkv",
            out_broken.to_str().unwrap(),
        ],
        transport,
    );
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("Error:"));
    assert!(err.contains("Hint:"));
    assert!(!out_broken.exists());
}

#[test]
fn cli_invalid_args_and_locked_device_exit_nonzero_without_panicking() {
    let dev = MockDevice::sample(1, "UDID-ERR", "Salah's iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));

    // Missing required args for pull (previously panicked with .expect())
    let (code, _out, err) = run(&["rustbridge", "pull"], transport.clone());
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("Usage: rustbridge pull"));

    // Unknown command
    let (code, _out, err) = run(&["rustbridge", "bogus-cmd"], transport.clone());
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("Unknown command"));

    // Locked device gives actionable Hint
    transport.set_fault(FaultInjection::StartSessionError(
        "PasswordProtected".to_string(),
    ));
    let (code, _out, err) = run(&["rustbridge", "info"], transport);
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("Device is locked"));
    assert!(err.contains("Unlock your iPhone"));
}
