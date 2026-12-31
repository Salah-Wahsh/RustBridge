mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use common::{FaultInjection, MockDevice, MockTransport};
use rustbridge::core::afc::AFC_FOPEN_RDONLY;
use rustbridge::core::error::{AfcErrorCode, RustBridgeError};
use rustbridge::core::lockdown::ActiveSession;

#[test]
fn fragmented_socket_reads_and_writes_across_all_protocols() {
    let dev = MockDevice::sample(1, "00008110-AAAA", "Salah's iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    // Force 7-byte max reads and 5-byte max writes across usbmuxd, lockdownd, install_proxy, house_arrest, and AFC
    transport.set_fragmented_io(7, 5);

    let sess = ActiveSession::open_device_with_transport(transport.clone(), None).unwrap();
    assert_eq!(sess.info.device_name, "Salah's iPhone");
    assert_eq!(sess.info.battery_capacity, Some(87));
    assert_eq!(sess.info.total_disk_bytes, Some(128_000_000_000));

    let apps = sess.list_sharing_apps().unwrap();
    assert_eq!(apps.len(), 2);
    assert_eq!(apps[0].name, "Brave");
    assert_eq!(apps[1].name, "VLC");

    let mut afc = sess.open_afc().unwrap();
    let entries = afc.list_directory_entries("/DCIM/100APPLE").unwrap();
    assert_eq!(entries.len(), 3);

    let mut vlc = sess.open_app_house_arrest("org.videolan.vlc-ios").unwrap();
    let vlc_entries = vlc.list_directory_entries("/Documents").unwrap();
    assert_eq!(vlc_entries.len(), 2);
}

#[test]
fn multi_device_selection_and_unknown_udid() {
    let dev1 = MockDevice::sample(10, "UDID-PHONE-1", "Personal iPhone");
    let dev2 = MockDevice::sample(20, "UDID-IPAD-2", "Work iPad Pro");
    let transport = Arc::new(MockTransport::with_devices(vec![dev1, dev2]));

    let devices = ActiveSession::list_devices_with(transport.as_ref()).unwrap();
    assert_eq!(devices.len(), 2);

    let sess2 =
        ActiveSession::open_device_with_transport(transport.clone(), Some("UDID-IPAD-2")).unwrap();
    assert_eq!(sess2.device_id, 20);
    assert_eq!(sess2.info.device_name, "Work iPad Pro");

    let err = ActiveSession::open_device_with_transport(transport, Some("NON-EXISTENT"))
        .err()
        .expect("should fail for unknown UDID");
    assert!(matches!(err, RustBridgeError::DeviceNotFound { .. }));
}

#[test]
fn reconnect_handles_usb_replug_with_new_device_id() {
    let dev1 = MockDevice::sample(1, "UDID-REPLUG", "Salah's iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev1]));

    let sess = ActiveSession::open_device_with_transport(transport.clone(), None).unwrap();
    assert_eq!(sess.device_id, 1);

    // Simulate cable unplug and replug -> usbmuxd assigns a brand new device_id = 42
    let dev_replugged = MockDevice::sample(42, "UDID-REPLUG", "Salah's iPhone");
    transport.replace_devices(vec![dev_replugged]);

    // Old session fails cleanly with DeviceDisconnected (usbmux code 2)
    let err = sess.open_afc().err().expect("old device_id should fail");
    assert!(err.is_disconnect());

    // Reconnect locates the same UDID under its new device_id
    let fresh = sess.reconnect().unwrap();
    assert_eq!(fresh.device_id, 42);
    let mut afc = fresh.open_afc().unwrap();
    assert!(!afc.read_directory("/DCIM/100APPLE").unwrap().is_empty());
}

#[test]
fn locked_device_and_pairing_errors_return_structured_variants() {
    let dev = MockDevice::sample(1, "UDID-LOCK", "Locked iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));

    // 1. Screen locked (PasswordProtected)
    transport.set_fault(FaultInjection::StartSessionError(
        "PasswordProtected".to_string(),
    ));
    let err = ActiveSession::open_device_with_transport(transport.clone(), None)
        .err()
        .unwrap();
    assert!(matches!(err, RustBridgeError::DeviceLocked { .. }));

    // 2. Pairing trust reset (InvalidHostID)
    transport.set_fault(FaultInjection::StartSessionError(
        "InvalidHostID".to_string(),
    ));
    let err = ActiveSession::open_device_with_transport(transport.clone(), None)
        .err()
        .unwrap();
    assert!(matches!(err, RustBridgeError::PairingRequired { .. }));

    // 3. Missing pairing record
    transport.set_fault(FaultInjection::MissingPairRecord);
    let err = ActiveSession::open_device_with_transport(transport.clone(), None)
        .err()
        .unwrap();
    assert!(matches!(err, RustBridgeError::PairingRequired { .. }));

    // 4. Corrupt pairing record missing cert/key (must NOT panic!)
    transport.set_fault(FaultInjection::CorruptPairRecordMissingCert);
    let err = ActiveSession::open_device_with_transport(transport, None)
        .err()
        .unwrap();
    assert!(matches!(err, RustBridgeError::PairingRequired { .. }));
}

#[test]
fn malformed_wire_frames_never_panic_or_oom() {
    let dev = MockDevice::sample(1, "UDID-FUZZ", "Fuzz iPhone");
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));

    // 1. Usbmux tag mismatch
    transport.set_fault(FaultInjection::UsbmuxTagMismatch);
    assert!(matches!(
        ActiveSession::list_devices_with(transport.as_ref()),
        Err(RustBridgeError::Protocol {
            layer: "usbmux",
            ..
        })
    ));

    // 2. Lockdown u32::MAX frame length (would OOM without bounds check)
    transport.set_fault(FaultInjection::LockdownHugeFrameLen);
    assert!(matches!(
        ActiveSession::open_device_with_transport(transport.clone(), None),
        Err(RustBridgeError::Protocol {
            layer: "lockdown",
            ..
        })
    ));

    // Connect cleanly, then inject AFC framing faults
    transport.set_fault(FaultInjection::None);
    let sess = ActiveSession::open_device_with_transport(transport.clone(), None).unwrap();

    for (fault, label) in [
        (FaultInjection::BadAfcMagic, "bad magic"),
        (FaultInjection::AfcHeaderUnderflow, "header underflow"),
        (FaultInjection::AfcHugePayloadLen, "huge payload"),
        (FaultInjection::AfcPacketNumMismatch, "packet num mismatch"),
    ] {
        transport.set_fault(fault);
        let mut afc = sess.open_afc().unwrap();
        let res = afc.read_directory("/DCIM");
        assert!(
            matches!(res, Err(RustBridgeError::Protocol { layer: "afc", .. })),
            "expected AFC protocol error for {label}, got {res:?}"
        );
    }
}

#[test]
fn afc_status_codes_are_propagated_not_swallowed() {
    let mut dev = MockDevice::sample(1, "UDID-ERR", "Test iPhone");
    dev.afc_fs.denied_paths.push("/Private".to_string());
    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let sess = ActiveSession::open_device_with_transport(transport.clone(), None).unwrap();
    let mut afc = sess.open_afc().unwrap();

    // Missing directory returns ObjectNotFound instead of silently returning empty Vec
    let err = afc.read_directory("/DoesNotExist").unwrap_err();
    assert!(matches!(
        err,
        RustBridgeError::AfcStatus {
            code: AfcErrorCode::ObjectNotFound,
            ..
        }
    ));

    // Permission denied on directory
    let err = afc.read_directory("/Private").unwrap_err();
    assert!(matches!(
        err,
        RustBridgeError::AfcStatus {
            code: AfcErrorCode::PermDenied,
            ..
        }
    ));

    // Opening a directory as a file returns ObjectIsDir
    let err = afc.open_file("/DCIM", AFC_FOPEN_RDONLY).unwrap_err();
    assert!(matches!(
        err,
        RustBridgeError::AfcStatus {
            code: AfcErrorCode::ObjectIsDir,
            ..
        }
    ));

    // Removing a missing file returns ObjectNotFound instead of silently Ok
    let err = afc.remove_path("/DCIM/ghost.jpg").unwrap_err();
    assert!(matches!(
        err,
        RustBridgeError::AfcStatus {
            code: AfcErrorCode::ObjectNotFound,
            ..
        }
    ));

    // Device disk full on write returns NoSpaceLeft (code 18)
    let h = afc
        .open_file("/DCIM/100APPLE/IMG_0001.HEIC", AFC_FOPEN_RDONLY)
        .unwrap();
    transport.set_fault(FaultInjection::AfcWriteNoSpace);
    let err = afc.write_chunk(h, b"payload").unwrap_err();
    assert!(matches!(
        err,
        RustBridgeError::AfcStatus {
            code: AfcErrorCode::NoSpaceLeft,
            ..
        }
    ));
}

#[test]
fn large_directory_scan_supports_progress_and_cancellation() {
    let mut dev = MockDevice::sample(1, "UDID-BIGLIB", "Huge Library iPhone");
    dev.afc_fs.add_dir("/DCIM/101APPLE");
    // Simulate 2,000 photos in a single DCIM folder
    for i in 0..2_000 {
        let name = format!("IMG_{i:05}.HEIC");
        let path = format!("/DCIM/101APPLE/{name}");
        dev.afc_fs.files.insert(
            path,
            common::VirtualFile::Pattern {
                size: 4_000_000,
                byte: 0,
            },
        );
        dev.afc_fs
            .dirs
            .entry("/DCIM/101APPLE".to_string())
            .or_default()
            .push(name);
    }

    let transport = Arc::new(MockTransport::with_devices(vec![dev]));
    let sess = ActiveSession::open_device_with_transport(transport, None).unwrap();

    // 1. Cancel midway via progress callback
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_clone = Arc::clone(&cancel);
    let progress_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&progress_hits);

    let mut afc = sess.open_afc().unwrap();
    let res = afc.list_directory_entries_cancellable(
        "/DCIM/101APPLE",
        Some(&cancel),
        Some(&move |done, _total| {
            hits_clone.fetch_add(1, Ordering::Relaxed);
            if done >= 128 {
                cancel_clone.store(true, Ordering::Relaxed);
            }
        }),
    );
    assert!(matches!(res, Err(RustBridgeError::Cancelled)));
    assert!(progress_hits.load(Ordering::Relaxed) >= 2);

    // 2. Full scan completes cleanly with all 2,000 entries
    let mut afc2 = sess.open_afc().unwrap();
    let entries = afc2.list_directory_entries("/DCIM/101APPLE").unwrap();
    assert_eq!(entries.len(), 2_000);
}

#[test]
fn unix_socket_transport_handles_missing_daemon_and_blocks_udid_traversal() {
    use rustbridge::core::transport::{UnixSocketTransport, UsbmuxTransport};

    let transport = UnixSocketTransport::with_paths(
        "/tmp/rustbridge-nonexistent-usbmuxd.sock",
        "/tmp/rustbridge-nonexistent-lockdown",
    );
    assert!(matches!(
        transport.connect_usbmux(),
        Err(RustBridgeError::UsbmuxUnavailable { .. })
    ));
    assert!(matches!(
        transport.read_fallback_pair_record("../../etc/passwd"),
        Err(RustBridgeError::InvalidPath { .. })
    ));
    assert!(matches!(
        transport.read_fallback_pair_record("VALID-UDID-1234"),
        Ok(None)
    ));
}
