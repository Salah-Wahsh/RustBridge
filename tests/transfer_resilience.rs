mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use common::{FaultInjection, MockDevice, MockTransport};
use rustbridge::core::afc::{AfcFileInfo, AFC_FOPEN_RDONLY};
use rustbridge::core::error::RustBridgeError;
use rustbridge::core::lockdown::ActiveSession;
use rustbridge::core::transfer::{
    download_batch, download_file_to_path, sha256_file, ConflictPolicy, TransferControl,
    TransferOptions,
};
use tempfile::tempdir;

fn list_part_files(dir: &std::path::Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".part"))
        .collect()
}

#[test]
fn atomic_download_with_sha256_and_unicode_paths() {
    let dev = MockDevice::sample(1, "UDID-UNI", "Salah's iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();
    let mut afc = sess.open_afc().unwrap();

    let dir = tempdir().unwrap();
    let dest = dir.path().join("صورة_القاهرة_🌅.heic");
    let opts = TransferOptions {
        verify_checksum: true,
        ..TransferOptions::default()
    };
    let control = TransferControl::new();

    let res = download_file_to_path(
        &mut afc,
        "/DCIM/100APPLE/صورة_القاهرة_🌅.heic",
        None,
        &dest,
        &opts,
        &control,
        |_, _| {},
    )
    .unwrap();

    assert_eq!(res.bytes_written, b"unicode-cairo-photo-bytes".len() as u64);
    assert!(res.sha256_hex.is_some());
    assert_eq!(fs::read(&dest).unwrap(), b"unicode-cairo-photo-bytes");
    assert_eq!(res.sha256_hex.unwrap(), sha256_file(&dest).unwrap());
    assert!(list_part_files(dir.path()).is_empty());
}

#[test]
fn cable_unplug_mid_transfer_never_leaves_partial_file_or_corrupts_existing() {
    let mut dev = MockDevice::sample(1, "UDID-UNPLUG", "Salah's iPhone");
    dev.afc_fs
        .add_file("/DCIM/100APPLE/big.mov", vec![0x77; 2 * 1024 * 1024]);
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    transport.set_fault(FaultInjection::DropAfterReadBytes(256 * 1024));

    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();
    let mut afc = sess.open_afc().unwrap();

    let dir = tempdir().unwrap();
    let dest = dir.path().join("big.mov");
    // Pre-existing good file must remain untouched if overwrite fails mid-transfer
    fs::write(&dest, b"original-good-data").unwrap();

    let opts = TransferOptions {
        chunk_size: 128 * 1024,
        conflict_policy: ConflictPolicy::Overwrite,
        verify_checksum: true,
    };
    let control = TransferControl::new();

    let err = download_file_to_path(
        &mut afc,
        "/DCIM/100APPLE/big.mov",
        None,
        &dest,
        &opts,
        &control,
        |_, _| {},
    )
    .unwrap_err();

    assert!(
        err.is_disconnect(),
        "expected disconnect error, got {err:?}"
    );
    assert_eq!(fs::read(&dest).unwrap(), b"original-good-data");
    assert!(
        list_part_files(dir.path()).is_empty(),
        "stale .part file was left behind!"
    );
}

#[test]
fn premature_eof_fails_integrity_check_and_cleans_temp_file() {
    let mut dev = MockDevice::sample(1, "UDID-TRUNC", "Salah's iPhone");
    dev.afc_fs
        .add_file("/DCIM/100APPLE/video.mp4", vec![0x33; 512 * 1024]);
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    transport.set_fault(FaultInjection::TruncateAfterReadBytes(100_000));

    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();
    let mut afc = sess.open_afc().unwrap();

    let dir = tempdir().unwrap();
    let dest = dir.path().join("video.mp4");
    let opts = TransferOptions {
        chunk_size: 64 * 1024,
        ..TransferOptions::default()
    };
    let control = TransferControl::new();

    let err = download_file_to_path(
        &mut afc,
        "/DCIM/100APPLE/video.mp4",
        None,
        &dest,
        &opts,
        &control,
        |_, _| {},
    )
    .unwrap_err();

    assert!(matches!(
        err,
        RustBridgeError::IntegrityMismatch {
            expected_bytes: 524_288,
            actual_bytes: 100_000,
            ..
        }
    ));
    assert!(!dest.exists());
    assert!(list_part_files(dir.path()).is_empty());
}

#[test]
fn pause_resume_and_cancel_mid_transfer() {
    let mut dev = MockDevice::sample(1, "UDID-CTRL", "Salah's iPhone");
    let payload: Vec<u8> = (0..(512 * 1024)).map(|i| (i % 251) as u8).collect();
    dev.afc_fs
        .add_file("/DCIM/100APPLE/stream.bin", payload.clone());
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    transport.set_fault(FaultInjection::ReadChunkDelay(Duration::from_millis(8)));

    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();
    let dir = tempdir().unwrap();

    // 1. Pause -> Resume completes intact with matching SHA-256
    let dest_ok = dir.path().join("stream_ok.bin");
    let control = TransferControl::new();
    let control_bg = control.clone();
    let pause_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(15));
        control_bg.set_paused(true);
        thread::sleep(Duration::from_millis(40));
        control_bg.set_paused(false);
    });

    let mut afc = sess.open_afc().unwrap();
    let opts = TransferOptions {
        chunk_size: 64 * 1024,
        verify_checksum: true,
        ..TransferOptions::default()
    };
    let res = download_file_to_path(
        &mut afc,
        "/DCIM/100APPLE/stream.bin",
        None,
        &dest_ok,
        &opts,
        &control,
        |_, _| {},
    )
    .unwrap();
    pause_thread.join().unwrap();
    assert_eq!(fs::read(&dest_ok).unwrap(), payload);
    assert!(res.sha256_hex.is_some());

    // 2. Cancel mid-transfer aborts cleanly and deletes .part file
    let dest_cancel = dir.path().join("stream_cancelled.bin");
    let cancel_ctrl = TransferControl::new();
    let cancel_bg = cancel_ctrl.clone();
    let cancel_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        cancel_bg.cancel();
    });

    let mut afc2 = sess.open_afc().unwrap();
    let err = download_file_to_path(
        &mut afc2,
        "/DCIM/100APPLE/stream.bin",
        None,
        &dest_cancel,
        &opts,
        &cancel_ctrl,
        |_, _| {},
    )
    .unwrap_err();
    cancel_thread.join().unwrap();
    assert!(matches!(err, RustBridgeError::Cancelled));
    assert!(!dest_cancel.exists());
    assert!(list_part_files(dir.path()).is_empty());
}

#[test]
fn duplicate_filenames_across_apps_auto_rename_without_overwrite() {
    let dev = MockDevice::sample(1, "UDID-DUP", "Salah's iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();

    let files = vec![
        AfcFileInfo {
            name: "report.pdf".to_string(),
            path: "/Documents/report.pdf".to_string(),
            size: b"vlc-report-content".len() as u64,
            is_dir: false,
            mtime_nanos: 0,
            app_id: Some("org.videolan.vlc-ios".to_string()),
            app_name: Some("VLC".to_string()),
        },
        AfcFileInfo {
            name: "report.pdf".to_string(),
            path: "/Documents/report.pdf".to_string(),
            size: b"brave-report-content".len() as u64,
            is_dir: false,
            mtime_nanos: 0,
            app_id: Some("com.brave.ios.browser".to_string()),
            app_name: Some("Brave".to_string()),
        },
    ];

    let dir = tempdir().unwrap();
    let opts = TransferOptions {
        conflict_policy: ConflictPolicy::AutoRename,
        verify_checksum: true,
        ..TransferOptions::default()
    };
    let control = TransferControl::new();
    let summary = download_batch(&sess, &files, None, dir.path(), &opts, &control, |_| {}).unwrap();

    assert_eq!(summary.files.len(), 2);
    assert_eq!(
        fs::read(dir.path().join("report.pdf")).unwrap(),
        b"vlc-report-content"
    );
    assert_eq!(
        fs::read(dir.path().join("report (1).pdf")).unwrap(),
        b"brave-report-content"
    );
}

#[test]
fn permission_denied_on_readonly_destination_returns_structured_error() {
    let dev = MockDevice::sample(1, "UDID-PERM", "Salah's iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();
    let mut afc = sess.open_afc().unwrap();

    let dir = tempdir().unwrap();
    let ro_dir = dir.path().join("readonly");
    fs::create_dir(&ro_dir).unwrap();
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let dest = ro_dir.join("IMG_0001.HEIC");
    let opts = TransferOptions::default();
    let control = TransferControl::new();

    let res = download_file_to_path(
        &mut afc,
        "/DCIM/100APPLE/IMG_0001.HEIC",
        None,
        &dest,
        &opts,
        &control,
        |_, _| {},
    );

    // Restore permissions so tempdir cleans up cleanly
    let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755));

    // Note: if running as root (uid 0), Linux bypasses 0o555 checks; otherwise assert PermissionDenied.
    if std::env::var("USER").as_deref() != Ok("root") {
        assert!(matches!(res, Err(RustBridgeError::PermissionDenied { .. })));
    }
}

#[test]
fn huge_file_over_4gib_uses_64bit_sizes_and_offsets_without_overflow() {
    const FIVE_GIB: u64 = 5 * 1024 * 1024 * 1024;
    const OFFSET_PAST_4GIB: i64 = (4 * 1024 * 1024 * 1024) + 1234;

    let mut dev = MockDevice::sample(1, "UDID-HUGE", "Salah's iPhone");
    dev.afc_fs
        .add_pattern_file("/DCIM/100APPLE/AllCollege.7z", FIVE_GIB, 0x5A);

    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();
    let mut afc = sess.open_afc().unwrap();

    let stat = afc.stat_entry("/DCIM/100APPLE/AllCollege.7z").unwrap();
    assert_eq!(stat.size, FIVE_GIB);
    assert!(!stat.is_dir);

    // Seek past the 4 GiB (u32::MAX) boundary and read a chunk cleanly
    let h = afc
        .open_file("/DCIM/100APPLE/AllCollege.7z", AFC_FOPEN_RDONLY)
        .unwrap();
    afc.seek_file(h, 0, OFFSET_PAST_4GIB).unwrap();
    let chunk = afc.read_chunk(h, 64 * 1024).unwrap();
    assert_eq!(chunk.len(), 64 * 1024);
    assert!(chunk.iter().all(|&b| b == 0x5A));
    afc.close_file(h).unwrap();
}

#[test]
fn zero_byte_file_transfers_atomically_with_valid_sha256() {
    let mut dev = MockDevice::sample(1, "UDID-ZERO", "Salah's iPhone");
    dev.afc_fs.add_file("/DCIM/100APPLE/empty.txt", Vec::new());

    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();
    let mut afc = sess.open_afc().unwrap();

    let dir = tempdir().unwrap();
    let dest = dir.path().join("empty.txt");
    let opts = TransferOptions {
        verify_checksum: true,
        ..TransferOptions::default()
    };
    let control = TransferControl::new();

    let res = download_file_to_path(
        &mut afc,
        "/DCIM/100APPLE/empty.txt",
        None,
        &dest,
        &opts,
        &control,
        |_, _| {},
    )
    .unwrap();

    assert_eq!(res.bytes_written, 0);
    assert_eq!(
        res.sha256_hex.as_deref(),
        Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
    );
    assert_eq!(fs::read(&dest).unwrap().len(), 0);
    assert!(list_part_files(dir.path()).is_empty());
}
