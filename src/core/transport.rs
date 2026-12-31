use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use crate::core::error::{Result, RustBridgeError};

pub const DEFAULT_USBMUX_SOCKET_PATH: &str = "/var/run/usbmuxd";
pub const DEFAULT_LOCKDOWN_DIR: &str = "/var/lib/lockdown";

/// Bidirectional byte stream abstraction allowing real Unix sockets and deterministic mock streams.
pub trait ByteStream: Read + Write + Send + 'static {
    fn set_io_timeouts(&self, read: Option<Duration>, write: Option<Duration>) -> io::Result<()> {
        let _ = (read, write);
        Ok(())
    }
}

impl ByteStream for UnixStream {
    fn set_io_timeouts(&self, read: Option<Duration>, write: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(read)?;
        self.set_write_timeout(write)?;
        Ok(())
    }
}

/// Newtype wrapper around `Box<dyn ByteStream>` implementing `Read` and `Write`
/// so it can be wrapped directly by `rustls::StreamOwned`.
pub struct BoxedStream(Box<dyn ByteStream>);

impl BoxedStream {
    pub fn new<S: ByteStream>(stream: S) -> Self {
        Self(Box::new(stream))
    }

    pub fn set_io_timeouts(
        &self,
        read: Option<Duration>,
        write: Option<Duration>,
    ) -> io::Result<()> {
        self.0.set_io_timeouts(read, write)
    }
}

impl Read for BoxedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for BoxedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Transport factory for talking to `usbmuxd` and reading fallback pairing records.
pub trait UsbmuxTransport: Send + Sync + 'static {
    /// Open a fresh control/tunnel connection to usbmuxd.
    fn connect_usbmux(&self) -> Result<BoxedStream>;

    /// Optional fallback lookup for pairing records on disk (e.g. `/var/lib/lockdown/<udid>.plist`).
    fn read_fallback_pair_record(&self, udid: &str) -> Result<Option<plist::Dictionary>>;
}

/// Production transport backed by the Linux `usbmuxd` Unix domain socket.
#[derive(Debug, Clone)]
pub struct UnixSocketTransport {
    socket_path: PathBuf,
    lockdown_dir: PathBuf,
}

impl Default for UnixSocketTransport {
    fn default() -> Self {
        let socket_path = std::env::var("USBMUXD_SOCKET_ADDRESS")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_USBMUX_SOCKET_PATH));
        Self {
            socket_path,
            lockdown_dir: PathBuf::from(DEFAULT_LOCKDOWN_DIR),
        }
    }
}

impl UnixSocketTransport {
    pub fn with_paths(socket_path: impl Into<PathBuf>, lockdown_dir: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            lockdown_dir: lockdown_dir.into(),
        }
    }
}

impl UsbmuxTransport for UnixSocketTransport {
    fn connect_usbmux(&self) -> Result<BoxedStream> {
        let stream = UnixStream::connect(&self.socket_path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                RustBridgeError::UsbmuxUnavailable {
                    path: self.socket_path.display().to_string(),
                    detail: format!("{e} (usbmuxd may be idle or stopped)"),
                }
            }
            io::ErrorKind::PermissionDenied => RustBridgeError::PermissionDenied {
                path: self.socket_path.clone(),
                detail: format!("Cannot access usbmuxd socket: {e}"),
            },
            _ => RustBridgeError::Io {
                context: format!("connecting to usbmuxd at {}", self.socket_path.display()),
                source: e,
            },
        })?;
        let boxed = BoxedStream::new(stream);
        boxed
            .set_io_timeouts(Some(Duration::from_secs(10)), Some(Duration::from_secs(10)))
            .map_err(|e| RustBridgeError::Io {
                context: "configuring usbmuxd socket timeouts".to_string(),
                source: e,
            })?;
        Ok(boxed)
    }

    fn read_fallback_pair_record(&self, udid: &str) -> Result<Option<plist::Dictionary>> {
        // Prevent path traversal via malformed UDID
        if udid.is_empty()
            || udid.contains('/')
            || udid.contains('\\')
            || udid.contains("..")
            || udid.contains('\0')
        {
            return Err(RustBridgeError::InvalidPath {
                path: udid.to_string(),
                reason: "UDID contains forbidden path characters".to_string(),
            });
        }
        let fallback_path = self.lockdown_dir.join(format!("{udid}.plist"));
        let file = match std::fs::File::open(&fallback_path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
            Err(e) => {
                return Err(RustBridgeError::from_fs_io(
                    fallback_path,
                    "reading fallback lockdown pairing record",
                    e,
                ));
            }
        };
        let val = plist::Value::from_reader(file).map_err(|e| RustBridgeError::Protocol {
            layer: "lockdown",
            detail: format!("invalid pairing record plist for {udid}: {e}"),
        })?;
        Ok(val.into_dictionary())
    }
}
