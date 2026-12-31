use std::fmt;
use std::io;
use std::path::PathBuf;

use thiserror::Error;

/// Standard Apple File Conduit (AFC) status codes returned in `AFC_OP_STATUS` packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfcErrorCode {
    Success,
    Unknown,
    OpHeaderInvalid,
    NoResources,
    ReadError,
    WriteError,
    UnknownPacketType,
    InvalidArg,
    ObjectNotFound,
    ObjectIsDir,
    PermDenied,
    ServiceNotConnected,
    OpTimeout,
    TooMuchData,
    EndOfData,
    OpNotSupported,
    ObjectExists,
    ObjectBusy,
    NoSpaceLeft,
    OpWouldBlock,
    IoError,
    OpInterrupted,
    OpInProgress,
    InternalError,
    MuxError,
    NoMem,
    NotEnoughData,
    DirNotEmpty,
    Other(u64),
}

impl AfcErrorCode {
    pub fn from_u64(code: u64) -> Self {
        match code {
            0 => Self::Success,
            1 => Self::Unknown,
            2 => Self::OpHeaderInvalid,
            3 => Self::NoResources,
            4 => Self::ReadError,
            5 => Self::WriteError,
            6 => Self::UnknownPacketType,
            7 => Self::InvalidArg,
            8 => Self::ObjectNotFound,
            9 => Self::ObjectIsDir,
            10 => Self::PermDenied,
            11 => Self::ServiceNotConnected,
            12 => Self::OpTimeout,
            13 => Self::TooMuchData,
            14 => Self::EndOfData,
            15 => Self::OpNotSupported,
            16 => Self::ObjectExists,
            17 => Self::ObjectBusy,
            18 => Self::NoSpaceLeft,
            19 => Self::OpWouldBlock,
            20 => Self::IoError,
            21 => Self::OpInterrupted,
            22 => Self::OpInProgress,
            23 => Self::InternalError,
            30 => Self::MuxError,
            31 => Self::NoMem,
            32 => Self::NotEnoughData,
            33 => Self::DirNotEmpty,
            other => Self::Other(other),
        }
    }

    pub fn as_u64(self) -> u64 {
        match self {
            Self::Success => 0,
            Self::Unknown => 1,
            Self::OpHeaderInvalid => 2,
            Self::NoResources => 3,
            Self::ReadError => 4,
            Self::WriteError => 5,
            Self::UnknownPacketType => 6,
            Self::InvalidArg => 7,
            Self::ObjectNotFound => 8,
            Self::ObjectIsDir => 9,
            Self::PermDenied => 10,
            Self::ServiceNotConnected => 11,
            Self::OpTimeout => 12,
            Self::TooMuchData => 13,
            Self::EndOfData => 14,
            Self::OpNotSupported => 15,
            Self::ObjectExists => 16,
            Self::ObjectBusy => 17,
            Self::NoSpaceLeft => 18,
            Self::OpWouldBlock => 19,
            Self::IoError => 20,
            Self::OpInterrupted => 21,
            Self::OpInProgress => 22,
            Self::InternalError => 23,
            Self::MuxError => 30,
            Self::NoMem => 31,
            Self::NotEnoughData => 32,
            Self::DirNotEmpty => 33,
            Self::Other(c) => c,
        }
    }
}

impl fmt::Display for AfcErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Success => "Success",
            Self::Unknown => "Unknown AFC error",
            Self::OpHeaderInvalid => "Invalid AFC packet header",
            Self::NoResources => "No resources on device",
            Self::ReadError => "Device read error",
            Self::WriteError => "Device write error",
            Self::UnknownPacketType => "Unknown AFC packet type",
            Self::InvalidArg => "Invalid argument",
            Self::ObjectNotFound => "Path not found on device",
            Self::ObjectIsDir => "Path is a directory",
            Self::PermDenied => "Permission denied on device",
            Self::ServiceNotConnected => "AFC service not connected",
            Self::OpTimeout => "AFC operation timed out",
            Self::TooMuchData => "Too much data",
            Self::EndOfData => "End of data",
            Self::OpNotSupported => "Operation not supported",
            Self::ObjectExists => "Path already exists",
            Self::ObjectBusy => "Resource busy on device",
            Self::NoSpaceLeft => "No space left on device",
            Self::OpWouldBlock => "Operation would block",
            Self::IoError => "Device I/O error",
            Self::OpInterrupted => "Operation interrupted",
            Self::OpInProgress => "Operation in progress",
            Self::InternalError => "Device internal error",
            Self::MuxError => "USB mux error",
            Self::NoMem => "Out of memory on device",
            Self::NotEnoughData => "Not enough data",
            Self::DirNotEmpty => "Directory not empty",
            Self::Other(_) => "Unrecognized AFC status",
        };
        write!(f, "{} (code {})", name, self.as_u64())
    }
}

/// Structured error type covering every transport, protocol, filesystem, and concurrency failure.
#[derive(Debug, Error)]
pub enum RustBridgeError {
    #[error("usbmuxd is unavailable at {path}: {detail}")]
    UsbmuxUnavailable { path: String, detail: String },

    #[error("No USB-connected iOS device found")]
    NoDeviceFound,

    #[error("Device with UDID '{udid}' is not connected")]
    DeviceNotFound { udid: String },

    #[error("Device '{udid}' is not paired or trust was reset: {detail}")]
    PairingRequired { udid: String, detail: String },

    #[error("Device is locked: {detail}")]
    DeviceLocked { detail: String },

    #[error("Device disconnected during operation: {detail}")]
    DeviceDisconnected { detail: String },

    #[error("{layer} protocol error: {detail}")]
    Protocol { layer: &'static str, detail: String },

    #[error("TLS error: {detail}")]
    Tls { detail: String },

    #[error("Lockdown refused service '{service}': {code}")]
    LockdownService { service: String, code: String },

    #[error("App '{app_id}' file sharing error: {detail}")]
    HouseArrest { app_id: String, detail: String },

    #[error("AFC {op} failed{}: {code}", path.as_deref().map(|p| format!(" on '{p}'")).unwrap_or_default())]
    AfcStatus {
        op: &'static str,
        code: AfcErrorCode,
        path: Option<String>,
    },

    #[error("Not enough disk space while writing '{path}'")]
    DiskFull { path: PathBuf },

    #[error("Permission denied for '{path}': {detail}")]
    PermissionDenied { path: PathBuf, detail: String },

    #[error("Transfer integrity check failed for '{path}': expected {expected_bytes} bytes, got {actual_bytes} bytes")]
    IntegrityMismatch {
        path: String,
        expected_bytes: u64,
        actual_bytes: u64,
    },

    #[error("Checksum verification failed for '{path}': expected {expected}, got {actual}")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },

    #[error("Invalid path '{path}': {reason}")]
    InvalidPath { path: String, reason: String },

    #[error("Operation cancelled")]
    Cancelled,

    #[error("I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

pub type Result<T> = std::result::Result<T, RustBridgeError>;

impl RustBridgeError {
    /// Classify a transport I/O error into either `DeviceDisconnected` or `Io`.
    pub fn from_transport_io(context: impl Into<String>, err: io::Error) -> Self {
        let ctx = context.into();
        match err.kind() {
            io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::NotConnected => Self::DeviceDisconnected {
                detail: format!("{ctx}: {err}"),
            },
            _ => Self::Io {
                context: ctx,
                source: err,
            },
        }
    }

    /// Classify a local filesystem I/O error into `DiskFull`, `PermissionDenied`, or `Io`.
    pub fn from_fs_io(
        path: impl Into<PathBuf>,
        context: impl Into<String>,
        err: io::Error,
    ) -> Self {
        let path_buf = path.into();
        if is_enospc(&err) {
            return Self::DiskFull { path: path_buf };
        }
        if err.kind() == io::ErrorKind::PermissionDenied {
            return Self::PermissionDenied {
                path: path_buf,
                detail: err.to_string(),
            };
        }
        Self::Io {
            context: format!("{} ({})", context.into(), path_buf.display()),
            source: err,
        }
    }

    /// Returns true if the error indicates the USB session or socket was dropped.
    pub fn is_disconnect(&self) -> bool {
        matches!(
            self,
            Self::DeviceDisconnected { .. }
                | Self::AfcStatus {
                    code: AfcErrorCode::ServiceNotConnected | AfcErrorCode::MuxError,
                    ..
                }
        )
    }

    /// Returns true if the user can meaningfully retry after fixing the transient condition.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::DeviceDisconnected { .. }
                | Self::DeviceLocked { .. }
                | Self::PairingRequired { .. }
                | Self::NoDeviceFound
                | Self::DeviceNotFound { .. }
                | Self::IntegrityMismatch { .. }
                | Self::ChecksumMismatch { .. }
                | Self::AfcStatus {
                    code: AfcErrorCode::OpTimeout
                        | AfcErrorCode::ServiceNotConnected
                        | AfcErrorCode::MuxError
                        | AfcErrorCode::ObjectBusy,
                    ..
                }
        )
    }

    /// Actionable recovery suggestion for CLI and GUI users.
    pub fn user_hint(&self) -> &'static str {
        match self {
            Self::UsbmuxUnavailable { .. } => {
                "Ensure 'usbmuxd' is installed and running (e.g. 'sudo systemctl start usbmuxd') and plug in your iPhone."
            }
            Self::NoDeviceFound | Self::DeviceNotFound { .. } => {
                "Connect your iPhone with a USB data cable, unlock it, and tap 'Trust This Computer'."
            }
            Self::PairingRequired { .. } => {
                "Unlock your iPhone, tap 'Trust This Computer', or run 'idevicepair pair' once, then retry."
            }
            Self::DeviceLocked { .. } => {
                "Unlock your iPhone screen and keep it awake, then retry."
            }
            Self::DeviceDisconnected { .. } => {
                "Check the USB cable connection, unlock your iPhone, reconnect, and retry."
            }
            Self::DiskFull { .. } => {
                "Free up disk space on the destination drive or choose a different output folder."
            }
            Self::PermissionDenied { .. } => {
                "Choose a writable destination folder or check directory permissions."
            }
            Self::IntegrityMismatch { .. } | Self::ChecksumMismatch { .. } => {
                "The incomplete temporary file was automatically discarded. Reconnect and retry the transfer."
            }
            Self::Cancelled => "No partial files were left in the destination folder.",
            Self::AfcStatus {
                code: AfcErrorCode::NoSpaceLeft,
                ..
            } => "Free up storage space on your iPhone and retry.",
            _ => "Click Refresh/Reconnect or verify the USB connection and try again.",
        }
    }
}

/// Detect Linux `ENOSPC` (28) / `EDQUOT` (122) or `io::ErrorKind::StorageFull`.
pub fn is_enospc(err: &io::Error) -> bool {
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(28) | Some(122)) {
        return true;
    }
    err.kind() == io::ErrorKind::StorageFull
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enospc_detected_from_raw_os_error() {
        let err = io::Error::from_raw_os_error(28);
        assert!(is_enospc(&err));
        let rb = RustBridgeError::from_fs_io("/tmp/test.bin", "write", err);
        assert!(matches!(rb, RustBridgeError::DiskFull { .. }));
    }

    #[test]
    fn afc_status_roundtrip() {
        assert_eq!(AfcErrorCode::from_u64(8), AfcErrorCode::ObjectNotFound);
        assert_eq!(AfcErrorCode::from_u64(18), AfcErrorCode::NoSpaceLeft);
        assert_eq!(AfcErrorCode::from_u64(999), AfcErrorCode::Other(999));
        assert_eq!(AfcErrorCode::NoSpaceLeft.as_u64(), 18);
    }

    #[test]
    fn disconnect_errors_classified() {
        let err = RustBridgeError::from_transport_io(
            "afc read",
            io::Error::new(io::ErrorKind::BrokenPipe, "cable unplugged"),
        );
        assert!(err.is_disconnect());
        assert!(err.is_retryable());
    }
}
