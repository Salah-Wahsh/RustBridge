#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use byteorder::{BigEndian, LittleEndian, ReadBytesExt, WriteBytesExt};

use rustbridge::core::afc::{
    AFC_HEADER_LEN, AFC_MAGIC, AFC_OP_DATA, AFC_OP_FILE_CLOSE, AFC_OP_FILE_OPEN,
    AFC_OP_FILE_OPEN_RES, AFC_OP_FILE_READ, AFC_OP_FILE_SEEK, AFC_OP_FILE_WRITE,
    AFC_OP_GET_FILE_INFO, AFC_OP_MAKE_DIR, AFC_OP_READ_DIR, AFC_OP_REMOVE_PATH, AFC_OP_STATUS,
};
use rustbridge::core::error::{AfcErrorCode, Result};
use rustbridge::core::lockdown::{
    LOCKDOWN_PORT, SERVICE_AFC, SERVICE_HOUSE_ARREST, SERVICE_INSTALLATION_PROXY,
};
use rustbridge::core::transport::{BoxedStream, ByteStream, UsbmuxTransport};
use rustbridge::core::usbmux::{USBMUX_HEADER_LEN, USBMUX_MSG_PLIST, USBMUX_VERSION_PLIST};

const AFC_SERVICE_PORT: u16 = 50001;
const HOUSE_ARREST_PORT: u16 = 50002;
const INSTALL_PROXY_PORT: u16 = 50003;

/// Wraps any `ByteStream` and forces reads/writes to return at most `max_chunk` bytes per call,
/// deterministically exercising partial socket I/O handling across every protocol layer.
pub struct FragmentedStream<S> {
    inner: S,
    max_read: usize,
    max_write: usize,
}

impl<S> FragmentedStream<S> {
    pub fn new(inner: S, max_read: usize, max_write: usize) -> Self {
        Self {
            inner,
            max_read: max_read.max(1),
            max_write: max_write.max(1),
        }
    }
}

impl<S: Read> Read for FragmentedStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let cap = buf.len().min(self.max_read);
        self.inner.read(&mut buf[..cap])
    }
}

impl<S: Write> Write for FragmentedStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let cap = buf.len().min(self.max_write);
        self.inner.write(&buf[..cap])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<S: ByteStream> ByteStream for FragmentedStream<S> {
    fn set_io_timeouts(&self, read: Option<Duration>, write: Option<Duration>) -> io::Result<()> {
        self.inner.set_io_timeouts(read, write)
    }
}

#[derive(Clone)]
pub enum VirtualFile {
    Bytes(Vec<u8>),
    /// Deterministic sparse/pattern file supporting >4 GiB sizes with O(1) RAM.
    Pattern {
        size: u64,
        byte: u8,
    },
}

impl VirtualFile {
    pub fn len(&self) -> u64 {
        match self {
            Self::Bytes(v) => v.len() as u64,
            Self::Pattern { size, .. } => *size,
        }
    }

    pub fn read_slice(&self, offset: u64, len: usize) -> Vec<u8> {
        let total = self.len();
        if offset >= total || len == 0 {
            return Vec::new();
        }
        let avail = (total - offset).min(len as u64) as usize;
        match self {
            Self::Bytes(v) => {
                let start = offset as usize;
                v[start..start + avail].to_vec()
            }
            Self::Pattern { byte, .. } => vec![*byte; avail],
        }
    }
}

#[derive(Clone, Default)]
pub struct VirtualFs {
    pub dirs: HashMap<String, Vec<String>>,
    pub files: HashMap<String, VirtualFile>,
    pub denied_paths: Vec<String>,
}

impl VirtualFs {
    pub fn add_dir(&mut self, path: &str) {
        let norm = normalize_path(path);
        self.dirs.entry(norm.clone()).or_default();
        self.register_in_parent(&norm);
    }

    pub fn add_file(&mut self, path: &str, data: Vec<u8>) {
        let norm = normalize_path(path);
        self.files.insert(norm.clone(), VirtualFile::Bytes(data));
        self.register_in_parent(&norm);
    }

    pub fn add_pattern_file(&mut self, path: &str, size: u64, byte: u8) {
        let norm = normalize_path(path);
        self.files
            .insert(norm.clone(), VirtualFile::Pattern { size, byte });
        self.register_in_parent(&norm);
    }

    fn register_in_parent(&mut self, norm_path: &str) {
        if norm_path == "/" {
            return;
        }
        let (parent, name) = match norm_path.rfind('/') {
            Some(0) => ("/", &norm_path[1..]),
            Some(idx) => (&norm_path[..idx], &norm_path[idx + 1..]),
            None => ("/", norm_path),
        };
        let parent_norm = normalize_path(parent);
        if parent_norm != norm_path {
            let entry = self.dirs.entry(parent_norm.clone()).or_default();
            if !entry.iter().any(|n| n == name) {
                entry.push(name.to_string());
            }
            if parent_norm != "/" {
                self.register_in_parent(&parent_norm);
            }
        }
    }
}

fn normalize_path(p: &str) -> String {
    if p == "/" || p.is_empty() {
        return "/".to_string();
    }
    let trimmed = p.trim_end_matches('/');
    if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

#[derive(Clone, Default)]
pub enum FaultInjection {
    #[default]
    None,
    /// Drop the AFC TCP/Unix stream mid-read after `N` bytes have been served.
    DropAfterReadBytes(u64),
    /// Return premature EOF after `N` bytes (leaving client short of `st_size`).
    TruncateAfterReadBytes(u64),
    /// Return a lockdown error (e.g. "PasswordProtected" or "InvalidHostID") on StartSession.
    StartSessionError(String),
    /// Omit pair record in usbmuxd and fallback.
    MissingPairRecord,
    /// Return pair record missing HostCertificate/HostPrivateKey.
    CorruptPairRecordMissingCert,
    /// Delay every AFC `read_chunk` response to test cancellation & pause/resume deterministically.
    ReadChunkDelay(Duration),
    /// Return corrupted AFC magic bytes on first AFC response.
    BadAfcMagic,
    /// Return AFC header with `this_len = 16` (< 40).
    AfcHeaderUnderflow,
    /// Return AFC header with `entire_len` > 64 MiB.
    AfcHugePayloadLen,
    /// Return AFC header with wrong `packet_num`.
    AfcPacketNumMismatch,
    /// Return lockdown frame with `resp_len = u32::MAX`.
    LockdownHugeFrameLen,
    /// Return usbmux response with mismatched tag.
    UsbmuxTagMismatch,
    /// Return AFC `NoSpaceLeft` (code 18) on `write_chunk`.
    AfcWriteNoSpace,
}

#[derive(Clone)]
pub struct MockApp {
    pub bundle_id: String,
    pub name: String,
    pub file_sharing_enabled: bool,
    pub fs: VirtualFs,
}

#[derive(Clone)]
pub struct MockDevice {
    pub device_id: u32,
    pub udid: String,
    pub device_name: String,
    pub product_type: String,
    pub product_version: String,
    pub battery_capacity: u32,
    pub battery_is_charging: bool,
    pub total_disk_bytes: u64,
    pub free_disk_bytes: u64,
    pub afc_fs: VirtualFs,
    pub apps: Vec<MockApp>,
}

impl MockDevice {
    pub fn sample(device_id: u32, udid: &str, name: &str) -> Self {
        let mut afc_fs = VirtualFs::default();
        afc_fs.add_dir("/DCIM");
        afc_fs.add_dir("/DCIM/100APPLE");
        afc_fs.add_file(
            "/DCIM/100APPLE/IMG_0001.HEIC",
            b"fake-heic-photo-data-12345".to_vec(),
        );
        afc_fs.add_file(
            "/DCIM/100APPLE/صورة_القاهرة_🌅.heic",
            b"unicode-cairo-photo-bytes".to_vec(),
        );
        afc_fs.add_file("/DCIM/100APPLE/日本語ファイル.mov", vec![0xAB; 256 * 1024]);

        let mut vlc_fs = VirtualFs::default();
        vlc_fs.add_dir("/Documents");
        vlc_fs.add_file("/Documents/movie.mkv", vec![0x42; 512 * 1024]);
        vlc_fs.add_file("/Documents/report.pdf", b"vlc-report-content".to_vec());

        let mut brave_fs = VirtualFs::default();
        brave_fs.add_dir("/Documents");
        brave_fs.add_file("/Documents/report.pdf", b"brave-report-content".to_vec());

        Self {
            device_id,
            udid: udid.to_string(),
            device_name: name.to_string(),
            product_type: "iPhone15,2".to_string(),
            product_version: "17.5.1".to_string(),
            battery_capacity: 87,
            battery_is_charging: true,
            total_disk_bytes: 128_000_000_000,
            free_disk_bytes: 42_000_000_000,
            afc_fs,
            apps: vec![
                MockApp {
                    bundle_id: "org.videolan.vlc-ios".to_string(),
                    name: "VLC".to_string(),
                    file_sharing_enabled: true,
                    fs: vlc_fs,
                },
                MockApp {
                    bundle_id: "com.brave.ios.browser".to_string(),
                    name: "Brave".to_string(),
                    file_sharing_enabled: true,
                    fs: brave_fs,
                },
                MockApp {
                    bundle_id: "com.example.private".to_string(),
                    name: "NoSharingApp".to_string(),
                    file_sharing_enabled: false,
                    fs: VirtualFs::default(),
                },
            ],
        }
    }
}

pub struct MockState {
    pub devices: Vec<MockDevice>,
    pub fault: FaultInjection,
    pub fragmented_io: Option<(usize, usize)>,
}

#[derive(Clone)]
pub struct MockTransport {
    pub state: Arc<Mutex<MockState>>,
}

impl MockTransport {
    pub fn with_devices(devices: Vec<MockDevice>) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState {
                devices,
                fault: FaultInjection::None,
                fragmented_io: None,
            })),
        }
    }

    pub fn set_fault(&self, fault: FaultInjection) {
        self.state.lock().unwrap().fault = fault;
    }

    pub fn set_fragmented_io(&self, max_read: usize, max_write: usize) {
        self.state.lock().unwrap().fragmented_io = Some((max_read, max_write));
    }

    pub fn replace_devices(&self, devices: Vec<MockDevice>) {
        self.state.lock().unwrap().devices = devices;
    }
}

impl UsbmuxTransport for MockTransport {
    fn connect_usbmux(&self) -> Result<BoxedStream> {
        let (client_end, server_end) = UnixStream::pair().expect("UnixStream::pair failed");
        client_end
            .set_read_timeout(Some(Duration::from_secs(5)))
            .ok();
        client_end
            .set_write_timeout(Some(Duration::from_secs(5)))
            .ok();
        server_end
            .set_read_timeout(Some(Duration::from_secs(5)))
            .ok();
        server_end
            .set_write_timeout(Some(Duration::from_secs(5)))
            .ok();

        let state = Arc::clone(&self.state);
        let frag = state.lock().unwrap().fragmented_io;

        thread::spawn(move || {
            let _ = handle_usbmux_connection(server_end, state);
        });

        let stream = match frag {
            Some((r, w)) => BoxedStream::new(FragmentedStream::new(client_end, r, w)),
            None => BoxedStream::new(client_end),
        };
        Ok(stream)
    }

    fn read_fallback_pair_record(&self, _udid: &str) -> Result<Option<plist::Dictionary>> {
        Ok(None)
    }
}

fn handle_usbmux_connection(
    mut stream: UnixStream,
    state: Arc<Mutex<MockState>>,
) -> io::Result<()> {
    let mut hdr = [0u8; USBMUX_HEADER_LEN];
    stream.read_exact(&mut hdr)?;
    let mut cur = Cursor::new(&hdr);
    let total_len = cur.read_u32::<LittleEndian>()? as usize;
    let _version = cur.read_u32::<LittleEndian>()?;
    let _msg_type = cur.read_u32::<LittleEndian>()?;
    let tag = cur.read_u32::<LittleEndian>()?;

    let mut body = vec![0u8; total_len.saturating_sub(USBMUX_HEADER_LEN)];
    stream.read_exact(&mut body)?;

    let req = plist::Value::from_reader(Cursor::new(&body))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let dict = req
        .as_dictionary()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not dict"))?;
    let msg_type = dict
        .get("MessageType")
        .and_then(|v| v.as_string())
        .unwrap_or("");

    let fault = state.lock().unwrap().fault.clone();
    let resp_tag = if matches!(fault, FaultInjection::UsbmuxTagMismatch) {
        tag.wrapping_add(99)
    } else {
        tag
    };

    match msg_type {
        "ListDevices" => {
            let devices = state.lock().unwrap().devices.clone();
            let list: Vec<plist::Value> = devices
                .iter()
                .map(|d| {
                    let mut props = plist::Dictionary::new();
                    props.insert(
                        "ConnectionType".to_string(),
                        plist::Value::String("USB".to_string()),
                    );
                    props.insert(
                        "SerialNumber".to_string(),
                        plist::Value::String(d.udid.clone()),
                    );
                    let mut item = plist::Dictionary::new();
                    item.insert(
                        "DeviceID".to_string(),
                        plist::Value::Integer((d.device_id as i64).into()),
                    );
                    item.insert("Properties".to_string(), plist::Value::Dictionary(props));
                    plist::Value::Dictionary(item)
                })
                .collect();
            let mut resp = plist::Dictionary::new();
            resp.insert("DeviceList".to_string(), plist::Value::Array(list));
            send_usbmux_plist(&mut stream, resp_tag, &plist::Value::Dictionary(resp))?;
        }
        "ReadPairRecord" => {
            let mut resp = plist::Dictionary::new();
            match fault {
                FaultInjection::MissingPairRecord => {
                    resp.insert("Number".to_string(), plist::Value::Integer(2.into()));
                }
                FaultInjection::CorruptPairRecordMissingCert => {
                    let mut rec = plist::Dictionary::new();
                    rec.insert(
                        "HostID".to_string(),
                        plist::Value::String("HOST-1".to_string()),
                    );
                    rec.insert(
                        "SystemBUID".to_string(),
                        plist::Value::String("BUID-1".to_string()),
                    );
                    let mut rec_bytes = Vec::new();
                    plist::to_writer_xml(&mut rec_bytes, &plist::Value::Dictionary(rec)).unwrap();
                    resp.insert("PairRecordData".to_string(), plist::Value::Data(rec_bytes));
                }
                _ => {
                    let mut rec = plist::Dictionary::new();
                    rec.insert(
                        "HostID".to_string(),
                        plist::Value::String("HOST-1".to_string()),
                    );
                    rec.insert(
                        "SystemBUID".to_string(),
                        plist::Value::String("BUID-1".to_string()),
                    );
                    rec.insert(
                        "HostCertificate".to_string(),
                        plist::Value::Data(b"mock-cert".to_vec()),
                    );
                    rec.insert(
                        "HostPrivateKey".to_string(),
                        plist::Value::Data(b"mock-key".to_vec()),
                    );
                    let mut rec_bytes = Vec::new();
                    plist::to_writer_xml(&mut rec_bytes, &plist::Value::Dictionary(rec)).unwrap();
                    resp.insert("PairRecordData".to_string(), plist::Value::Data(rec_bytes));
                }
            }
            send_usbmux_plist(&mut stream, resp_tag, &plist::Value::Dictionary(resp))?;
        }
        "Connect" => {
            let dev_id = dict
                .get("DeviceID")
                .and_then(|v| v.as_unsigned_integer())
                .unwrap_or(0) as u32;
            let raw_port = dict
                .get("PortNumber")
                .and_then(|v| v.as_unsigned_integer())
                .unwrap_or(0) as u16;
            let port = u16::from_be(raw_port);

            let exists = state
                .lock()
                .unwrap()
                .devices
                .iter()
                .any(|d| d.device_id == dev_id);

            let mut resp = plist::Dictionary::new();
            resp.insert(
                "MessageType".to_string(),
                plist::Value::String("Result".to_string()),
            );
            resp.insert(
                "Number".to_string(),
                plist::Value::Integer((if exists { 0 } else { 2 }).into()),
            );
            send_usbmux_plist(&mut stream, resp_tag, &plist::Value::Dictionary(resp))?;

            if !exists {
                return Ok(());
            }

            match port {
                LOCKDOWN_PORT => handle_lockdown(stream, dev_id, state)?,
                AFC_SERVICE_PORT => {
                    let fs = state
                        .lock()
                        .unwrap()
                        .devices
                        .iter()
                        .find(|d| d.device_id == dev_id)
                        .map(|d| d.afc_fs.clone())
                        .unwrap_or_default();
                    handle_afc(stream, fs, state)?;
                }
                HOUSE_ARREST_PORT => handle_house_arrest(stream, dev_id, state)?,
                INSTALL_PROXY_PORT => handle_install_proxy(stream, dev_id, state)?,
                _ => {}
            }
        }
        _ => {}
    }

    Ok(())
}

fn send_usbmux_plist(stream: &mut UnixStream, tag: u32, val: &plist::Value) -> io::Result<()> {
    let mut body = Vec::new();
    plist::to_writer_xml(&mut body, val)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut hdr = Vec::with_capacity(USBMUX_HEADER_LEN);
    hdr.write_u32::<LittleEndian>((USBMUX_HEADER_LEN + body.len()) as u32)?;
    hdr.write_u32::<LittleEndian>(USBMUX_VERSION_PLIST)?;
    hdr.write_u32::<LittleEndian>(USBMUX_MSG_PLIST)?;
    hdr.write_u32::<LittleEndian>(tag)?;
    stream.write_all(&hdr)?;
    stream.write_all(&body)?;
    stream.flush()
}

fn read_be_plist(stream: &mut UnixStream) -> io::Result<plist::Value> {
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr)?;
    let len = Cursor::new(&hdr).read_u32::<BigEndian>()? as usize;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    plist::Value::from_reader(Cursor::new(&body))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn write_be_plist(stream: &mut UnixStream, val: &plist::Value) -> io::Result<()> {
    let mut body = Vec::new();
    plist::to_writer_xml(&mut body, val)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut hdr = [0u8; 4];
    Cursor::new(&mut hdr[..]).write_u32::<BigEndian>(body.len() as u32)?;
    stream.write_all(&hdr)?;
    stream.write_all(&body)?;
    stream.flush()
}

fn handle_lockdown(
    mut stream: UnixStream,
    dev_id: u32,
    state: Arc<Mutex<MockState>>,
) -> io::Result<()> {
    loop {
        let req = match read_be_plist(&mut stream) {
            Ok(v) => v,
            Err(_) => return Ok(()),
        };
        let fault = state.lock().unwrap().fault.clone();
        if matches!(fault, FaultInjection::LockdownHugeFrameLen) {
            let mut hdr = [0u8; 4];
            Cursor::new(&mut hdr[..]).write_u32::<BigEndian>(u32::MAX)?;
            stream.write_all(&hdr)?;
            stream.flush()?;
            return Ok(());
        }

        let dict = req.as_dictionary().unwrap();
        let req_type = dict
            .get("Request")
            .and_then(|v| v.as_string())
            .unwrap_or("");
        let dev = state
            .lock()
            .unwrap()
            .devices
            .iter()
            .find(|d| d.device_id == dev_id)
            .cloned();
        let Some(dev) = dev else {
            return Ok(());
        };

        let mut resp = plist::Dictionary::new();
        match req_type {
            "GetValue" => {
                let domain = dict.get("Domain").and_then(|v| v.as_string());
                let mut val = plist::Dictionary::new();
                match domain {
                    None => {
                        val.insert(
                            "DeviceName".to_string(),
                            plist::Value::String(dev.device_name),
                        );
                        val.insert(
                            "ProductType".to_string(),
                            plist::Value::String(dev.product_type),
                        );
                        val.insert(
                            "ProductVersion".to_string(),
                            plist::Value::String(dev.product_version),
                        );
                    }
                    Some("com.apple.disk_usage") => {
                        val.insert(
                            "TotalDiskCapacity".to_string(),
                            plist::Value::Integer(dev.total_disk_bytes.into()),
                        );
                        val.insert(
                            "TotalDataAvailable".to_string(),
                            plist::Value::Integer(dev.free_disk_bytes.into()),
                        );
                    }
                    Some("com.apple.mobile.battery") => {
                        val.insert(
                            "BatteryCurrentCapacity".to_string(),
                            plist::Value::Integer(dev.battery_capacity.into()),
                        );
                        val.insert(
                            "BatteryIsCharging".to_string(),
                            plist::Value::Boolean(dev.battery_is_charging),
                        );
                    }
                    _ => {}
                }
                resp.insert("Value".to_string(), plist::Value::Dictionary(val));
            }
            "StartSession" => {
                if let FaultInjection::StartSessionError(code) = fault {
                    resp.insert("Error".to_string(), plist::Value::String(code));
                } else {
                    // Mock runs plain session (EnableSessionSSL = false) for deterministic protocol tests
                    resp.insert("EnableSessionSSL".to_string(), plist::Value::Boolean(false));
                    resp.insert(
                        "SessionID".to_string(),
                        plist::Value::String("MOCK-SESSION".to_string()),
                    );
                }
            }
            "StartService" => {
                let svc = dict
                    .get("Service")
                    .and_then(|v| v.as_string())
                    .unwrap_or("");
                let port = match svc {
                    SERVICE_AFC => Some(AFC_SERVICE_PORT),
                    SERVICE_HOUSE_ARREST => Some(HOUSE_ARREST_PORT),
                    SERVICE_INSTALLATION_PROXY => Some(INSTALL_PROXY_PORT),
                    _ => None,
                };
                if let Some(p) = port {
                    resp.insert("Port".to_string(), plist::Value::Integer((p as u64).into()));
                    resp.insert("EnableServiceSSL".to_string(), plist::Value::Boolean(false));
                } else {
                    resp.insert(
                        "Error".to_string(),
                        plist::Value::String("InvalidService".to_string()),
                    );
                }
            }
            _ => {}
        }
        write_be_plist(&mut stream, &plist::Value::Dictionary(resp))?;
    }
}

fn handle_install_proxy(
    mut stream: UnixStream,
    dev_id: u32,
    state: Arc<Mutex<MockState>>,
) -> io::Result<()> {
    let _req = read_be_plist(&mut stream)?;
    let apps = state
        .lock()
        .unwrap()
        .devices
        .iter()
        .find(|d| d.device_id == dev_id)
        .map(|d| d.apps.clone())
        .unwrap_or_default();

    let list: Vec<plist::Value> = apps
        .iter()
        .map(|a| {
            let mut d = plist::Dictionary::new();
            d.insert(
                "CFBundleIdentifier".to_string(),
                plist::Value::String(a.bundle_id.clone()),
            );
            d.insert(
                "CFBundleDisplayName".to_string(),
                plist::Value::String(a.name.clone()),
            );
            d.insert(
                "UIFileSharingEnabled".to_string(),
                plist::Value::Boolean(a.file_sharing_enabled),
            );
            plist::Value::Dictionary(d)
        })
        .collect();

    let mut resp1 = plist::Dictionary::new();
    resp1.insert("CurrentList".to_string(), plist::Value::Array(list));
    resp1.insert(
        "Status".to_string(),
        plist::Value::String("BrowsingApplications".to_string()),
    );
    write_be_plist(&mut stream, &plist::Value::Dictionary(resp1))?;

    let mut resp2 = plist::Dictionary::new();
    resp2.insert(
        "Status".to_string(),
        plist::Value::String("Complete".to_string()),
    );
    write_be_plist(&mut stream, &plist::Value::Dictionary(resp2))
}

fn handle_house_arrest(
    mut stream: UnixStream,
    dev_id: u32,
    state: Arc<Mutex<MockState>>,
) -> io::Result<()> {
    let req = read_be_plist(&mut stream)?;
    let dict = req.as_dictionary().unwrap();
    let app_id = dict
        .get("Identifier")
        .and_then(|v| v.as_string())
        .unwrap_or("");

    let app_fs = state
        .lock()
        .unwrap()
        .devices
        .iter()
        .find(|d| d.device_id == dev_id)
        .and_then(|d| {
            d.apps
                .iter()
                .find(|a| a.bundle_id == app_id && a.file_sharing_enabled)
        })
        .map(|a| a.fs.clone());

    let mut resp = plist::Dictionary::new();
    match app_fs {
        Some(fs) => {
            resp.insert(
                "Status".to_string(),
                plist::Value::String("Complete".to_string()),
            );
            write_be_plist(&mut stream, &plist::Value::Dictionary(resp))?;
            handle_afc(stream, fs, state)?;
        }
        None => {
            resp.insert(
                "Error".to_string(),
                plist::Value::String("InstallationLookupFailed".to_string()),
            );
            write_be_plist(&mut stream, &plist::Value::Dictionary(resp))?;
        }
    }
    Ok(())
}

struct OpenHandle {
    path: String,
    offset: u64,
    bytes_served: u64,
}

fn handle_afc(
    mut stream: UnixStream,
    mut fs: VirtualFs,
    state: Arc<Mutex<MockState>>,
) -> io::Result<()> {
    let next_handle = AtomicU64::new(1);
    let mut handles: HashMap<u64, OpenHandle> = HashMap::new();

    loop {
        let mut hdr = [0u8; AFC_HEADER_LEN];
        if stream.read_exact(&mut hdr).is_err() {
            return Ok(());
        }
        let mut cur = Cursor::new(&hdr);
        let mut magic = [0u8; 8];
        cur.read_exact(&mut magic)?;
        let entire_len = cur.read_u64::<LittleEndian>()?;
        let this_len = cur.read_u64::<LittleEndian>()?;
        let pkt_num = cur.read_u64::<LittleEndian>()?;
        let op = cur.read_u64::<LittleEndian>()?;

        let mut hdr_data = vec![0u8; (this_len - 40) as usize];
        if !hdr_data.is_empty() {
            stream.read_exact(&mut hdr_data)?;
        }
        let mut payload = vec![0u8; (entire_len - this_len) as usize];
        if !payload.is_empty() {
            stream.read_exact(&mut payload)?;
        }

        let fault = state.lock().unwrap().fault.clone();
        match fault {
            FaultInjection::BadAfcMagic => {
                let mut bad = [0u8; 40];
                bad[..8].copy_from_slice(b"BADMAGIC");
                stream.write_all(&bad)?;
                stream.flush()?;
                return Ok(());
            }
            FaultInjection::AfcHeaderUnderflow => {
                let mut bad = Vec::with_capacity(40);
                bad.write_all(AFC_MAGIC)?;
                bad.write_u64::<LittleEndian>(16)?;
                bad.write_u64::<LittleEndian>(16)?;
                bad.write_u64::<LittleEndian>(pkt_num)?;
                bad.write_u64::<LittleEndian>(AFC_OP_STATUS)?;
                stream.write_all(&bad)?;
                stream.flush()?;
                return Ok(());
            }
            FaultInjection::AfcHugePayloadLen => {
                let mut bad = Vec::with_capacity(40);
                bad.write_all(AFC_MAGIC)?;
                bad.write_u64::<LittleEndian>(200 * 1024 * 1024)?;
                bad.write_u64::<LittleEndian>(40)?;
                bad.write_u64::<LittleEndian>(pkt_num)?;
                bad.write_u64::<LittleEndian>(AFC_OP_DATA)?;
                stream.write_all(&bad)?;
                stream.flush()?;
                return Ok(());
            }
            FaultInjection::AfcPacketNumMismatch => {
                send_afc_status(&mut stream, pkt_num + 7, AfcErrorCode::Success)?;
                continue;
            }
            _ => {}
        }

        match op {
            AFC_OP_READ_DIR => {
                let path = parse_cstr(&hdr_data);
                let norm = normalize_path(&path);
                if fs.denied_paths.contains(&norm) {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::PermDenied)?;
                } else if let Some(children) = fs.dirs.get(&norm) {
                    let mut out = Vec::new();
                    out.extend_from_slice(b".\0..\0");
                    for name in children {
                        out.extend_from_slice(name.as_bytes());
                        out.push(0);
                    }
                    send_afc_packet(&mut stream, pkt_num, AFC_OP_DATA, &[], &out)?;
                } else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::ObjectNotFound)?;
                }
            }
            AFC_OP_GET_FILE_INFO => {
                let path = parse_cstr(&hdr_data);
                let norm = normalize_path(&path);
                if fs.denied_paths.contains(&norm) {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::PermDenied)?;
                } else if fs.dirs.contains_key(&norm) {
                    let mut out = Vec::new();
                    push_kv(&mut out, "st_size", "0");
                    push_kv(&mut out, "st_ifmt", "S_IFDIR");
                    push_kv(&mut out, "st_mtime", "1700000000000000000");
                    send_afc_packet(&mut stream, pkt_num, AFC_OP_DATA, &[], &out)?;
                } else if let Some(f) = fs.files.get(&norm) {
                    let mut out = Vec::new();
                    push_kv(&mut out, "st_size", &f.len().to_string());
                    push_kv(&mut out, "st_ifmt", "S_IFREG");
                    push_kv(&mut out, "st_mtime", "1700000000000000000");
                    send_afc_packet(&mut stream, pkt_num, AFC_OP_DATA, &[], &out)?;
                } else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::ObjectNotFound)?;
                }
            }
            AFC_OP_FILE_OPEN => {
                let path = parse_cstr(&hdr_data[8..]);
                let norm = normalize_path(&path);
                if fs.denied_paths.contains(&norm) {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::PermDenied)?;
                } else if fs.dirs.contains_key(&norm) {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::ObjectIsDir)?;
                } else if fs.files.contains_key(&norm) {
                    let h = next_handle.fetch_add(1, Ordering::Relaxed);
                    handles.insert(
                        h,
                        OpenHandle {
                            path: norm,
                            offset: 0,
                            bytes_served: 0,
                        },
                    );
                    let mut hbytes = [0u8; 8];
                    Cursor::new(&mut hbytes[..]).write_u64::<LittleEndian>(h)?;
                    send_afc_packet(&mut stream, pkt_num, AFC_OP_FILE_OPEN_RES, &hbytes, &[])?;
                } else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::ObjectNotFound)?;
                }
            }
            AFC_OP_FILE_READ => {
                let mut hcur = Cursor::new(&hdr_data);
                let h = hcur.read_u64::<LittleEndian>()?;
                let req_len = hcur.read_u64::<LittleEndian>()? as usize;

                if let FaultInjection::ReadChunkDelay(d) = fault {
                    thread::sleep(d);
                }

                let Some(oh) = handles.get_mut(&h) else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::InvalidArg)?;
                    continue;
                };
                let Some(file) = fs.files.get(&oh.path) else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::ObjectNotFound)?;
                    continue;
                };

                match fault {
                    FaultInjection::DropAfterReadBytes(limit) if oh.bytes_served >= limit => {
                        // Simulate sudden USB cable unplug
                        drop(stream);
                        return Ok(());
                    }
                    FaultInjection::TruncateAfterReadBytes(limit) if oh.bytes_served >= limit => {
                        // Return clean empty EOF early before st_size
                        send_afc_packet(&mut stream, pkt_num, AFC_OP_DATA, &[], &[])?;
                        continue;
                    }
                    _ => {}
                }

                let cap = match fault {
                    FaultInjection::DropAfterReadBytes(limit)
                    | FaultInjection::TruncateAfterReadBytes(limit) => {
                        let rem = limit.saturating_sub(oh.bytes_served) as usize;
                        req_len.min(rem.max(1))
                    }
                    _ => req_len,
                };

                let slice = file.read_slice(oh.offset, cap);
                oh.offset += slice.len() as u64;
                oh.bytes_served += slice.len() as u64;
                send_afc_packet(&mut stream, pkt_num, AFC_OP_DATA, &[], &slice)?;
            }
            AFC_OP_FILE_SEEK => {
                let mut hcur = Cursor::new(&hdr_data);
                let h = hcur.read_u64::<LittleEndian>()?;
                let whence = hcur.read_u64::<LittleEndian>()?;
                let offset = hcur.read_i64::<LittleEndian>()?;
                if let Some(oh) = handles.get_mut(&h) {
                    if whence == 0 && offset >= 0 {
                        oh.offset = offset as u64;
                        send_afc_status(&mut stream, pkt_num, AfcErrorCode::Success)?;
                    } else {
                        send_afc_status(&mut stream, pkt_num, AfcErrorCode::InvalidArg)?;
                    }
                } else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::InvalidArg)?;
                }
            }
            AFC_OP_FILE_WRITE => {
                if matches!(fault, FaultInjection::AfcWriteNoSpace) {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::NoSpaceLeft)?;
                } else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::Success)?;
                }
            }
            AFC_OP_FILE_CLOSE => {
                let h = Cursor::new(&hdr_data).read_u64::<LittleEndian>()?;
                handles.remove(&h);
                send_afc_status(&mut stream, pkt_num, AfcErrorCode::Success)?;
            }
            AFC_OP_REMOVE_PATH => {
                let path = parse_cstr(&hdr_data);
                let norm = normalize_path(&path);
                if fs.denied_paths.contains(&norm) {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::PermDenied)?;
                } else if fs.files.remove(&norm).is_some() {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::Success)?;
                } else {
                    send_afc_status(&mut stream, pkt_num, AfcErrorCode::ObjectNotFound)?;
                }
            }
            AFC_OP_MAKE_DIR => {
                let path = parse_cstr(&hdr_data);
                fs.add_dir(&path);
                send_afc_status(&mut stream, pkt_num, AfcErrorCode::Success)?;
            }
            _ => {
                send_afc_status(&mut stream, pkt_num, AfcErrorCode::OpNotSupported)?;
            }
        }
    }
}

fn parse_cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn push_kv(buf: &mut Vec<u8>, k: &str, v: &str) {
    buf.extend_from_slice(k.as_bytes());
    buf.push(0);
    buf.extend_from_slice(v.as_bytes());
    buf.push(0);
}

fn send_afc_status(stream: &mut UnixStream, pkt_num: u64, code: AfcErrorCode) -> io::Result<()> {
    let mut h = [0u8; 8];
    Cursor::new(&mut h[..]).write_u64::<LittleEndian>(code.as_u64())?;
    send_afc_packet(stream, pkt_num, AFC_OP_STATUS, &h, &[])
}

fn send_afc_packet(
    stream: &mut UnixStream,
    pkt_num: u64,
    op: u64,
    header_data: &[u8],
    payload: &[u8],
) -> io::Result<()> {
    let this_len = (AFC_HEADER_LEN + header_data.len()) as u64;
    let entire_len = this_len + payload.len() as u64;
    let mut hdr = Vec::with_capacity(AFC_HEADER_LEN);
    hdr.write_all(AFC_MAGIC)?;
    hdr.write_u64::<LittleEndian>(entire_len)?;
    hdr.write_u64::<LittleEndian>(this_len)?;
    hdr.write_u64::<LittleEndian>(pkt_num)?;
    hdr.write_u64::<LittleEndian>(op)?;
    stream.write_all(&hdr)?;
    if !header_data.is_empty() {
        stream.write_all(header_data)?;
    }
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    stream.flush()
}
