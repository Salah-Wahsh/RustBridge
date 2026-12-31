use std::collections::HashMap;
use std::io::{Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};

use crate::core::error::{AfcErrorCode, Result, RustBridgeError};
use crate::core::tls::AnyStream;

pub const AFC_MAGIC: &[u8; 8] = b"CFA6LPAA";
pub const AFC_HEADER_LEN: usize = 40;
pub const MAX_AFC_HEADER_DATA_LEN: usize = 16 * 1024 * 1024;
pub const MAX_AFC_PAYLOAD_LEN: usize = 64 * 1024 * 1024;

pub const AFC_OP_STATUS: u64 = 0x01;
pub const AFC_OP_DATA: u64 = 0x02;
pub const AFC_OP_READ_DIR: u64 = 0x03;
pub const AFC_OP_REMOVE_PATH: u64 = 0x08;
pub const AFC_OP_MAKE_DIR: u64 = 0x09;
pub const AFC_OP_GET_FILE_INFO: u64 = 0x0A;
pub const AFC_OP_GET_DEVINFO: u64 = 0x0B;
pub const AFC_OP_FILE_OPEN: u64 = 0x0D;
pub const AFC_OP_FILE_OPEN_RES: u64 = 0x0E;
pub const AFC_OP_FILE_READ: u64 = 0x0F;
pub const AFC_OP_FILE_WRITE: u64 = 0x10;
pub const AFC_OP_FILE_SEEK: u64 = 0x11;
pub const AFC_OP_FILE_CLOSE: u64 = 0x14;

pub const AFC_FOPEN_RDONLY: u64 = 1;
pub const AFC_FOPEN_RW: u64 = 2;
pub const AFC_FOPEN_WRONLY: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfcFileInfo {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub mtime_nanos: u64,
    pub app_id: Option<String>,
    pub app_name: Option<String>,
}

impl AfcFileInfo {
    /// Stable unique selection key distinguishing files with identical paths across different iOS apps.
    pub fn selection_key(&self) -> (Option<String>, String) {
        (self.app_id.clone(), self.path.clone())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AfcStat {
    pub size: u64,
    pub is_dir: bool,
    pub mtime_nanos: u64,
}

pub struct AfcClient {
    stream: AnyStream,
    packet_num: u64,
}

impl AfcClient {
    pub fn new(stream: AnyStream) -> Self {
        Self {
            stream,
            packet_num: 0,
        }
    }

    fn read_exact_bytes(&mut self, n: usize, ctx: &'static str) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.stream
            .read_exact(&mut buf)
            .map_err(|e| RustBridgeError::from_transport_io(ctx, e))?;
        Ok(buf)
    }

    fn parse_status(header_data: &[u8]) -> Result<AfcErrorCode> {
        if header_data.len() < 8 {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!(
                    "AFC_OP_STATUS header too short: expected >= 8 bytes, got {}",
                    header_data.len()
                ),
            });
        }
        let code = Cursor::new(&header_data[..8])
            .read_u64::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("failed to parse AFC status code: {e}"),
            })?;
        Ok(AfcErrorCode::from_u64(code))
    }

    pub fn request(
        &mut self,
        op: u64,
        header_data: &[u8],
        payload: &[u8],
    ) -> Result<(u64, Vec<u8>, Vec<u8>)> {
        if header_data.len() > MAX_AFC_HEADER_DATA_LEN {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!(
                    "AFC request header_data too large ({} bytes)",
                    header_data.len()
                ),
            });
        }
        if payload.len() > MAX_AFC_PAYLOAD_LEN {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("AFC request payload too large ({} bytes)", payload.len()),
            });
        }

        self.packet_num = self.packet_num.wrapping_add(1).max(1);
        let this_len = (AFC_HEADER_LEN as u64)
            .checked_add(header_data.len() as u64)
            .ok_or_else(|| RustBridgeError::Protocol {
                layer: "afc",
                detail: "AFC this_len overflow".to_string(),
            })?;
        let entire_len = this_len.checked_add(payload.len() as u64).ok_or_else(|| {
            RustBridgeError::Protocol {
                layer: "afc",
                detail: "AFC entire_len overflow".to_string(),
            }
        })?;

        let mut hdr = [0u8; AFC_HEADER_LEN];
        {
            let mut cur = Cursor::new(&mut hdr[..]);
            cur.write_all(AFC_MAGIC)
                .and_then(|_| cur.write_u64::<LittleEndian>(entire_len))
                .and_then(|_| cur.write_u64::<LittleEndian>(this_len))
                .and_then(|_| cur.write_u64::<LittleEndian>(self.packet_num))
                .and_then(|_| cur.write_u64::<LittleEndian>(op))
                .map_err(|e| RustBridgeError::Protocol {
                    layer: "afc",
                    detail: format!("failed to encode AFC header: {e}"),
                })?;
        }

        self.stream
            .write_all(&hdr)
            .map_err(|e| RustBridgeError::from_transport_io("afc write header", e))?;
        if !header_data.is_empty() {
            self.stream
                .write_all(header_data)
                .map_err(|e| RustBridgeError::from_transport_io("afc write header_data", e))?;
        }
        if !payload.is_empty() {
            self.stream
                .write_all(payload)
                .map_err(|e| RustBridgeError::from_transport_io("afc write payload", e))?;
        }
        self.stream
            .flush()
            .map_err(|e| RustBridgeError::from_transport_io("afc flush", e))?;

        let resp_hdr = self.read_exact_bytes(AFC_HEADER_LEN, "afc read response header")?;
        let mut cur = Cursor::new(&resp_hdr);
        let mut magic = [0u8; 8];
        cur.read_exact(&mut magic)
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("failed reading AFC magic: {e}"),
            })?;
        if &magic != AFC_MAGIC {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("invalid AFC magic bytes: {magic:02X?}"),
            });
        }

        let r_entire = cur
            .read_u64::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("invalid AFC entire_len: {e}"),
            })?;
        let r_this = cur
            .read_u64::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("invalid AFC this_len: {e}"),
            })?;
        let r_pkt = cur
            .read_u64::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("invalid AFC packet_num: {e}"),
            })?;
        let r_op = cur
            .read_u64::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("invalid AFC operation: {e}"),
            })?;

        if r_this < AFC_HEADER_LEN as u64 {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("AFC this_len ({r_this}) smaller than header size (40)"),
            });
        }
        if r_entire < r_this {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("AFC entire_len ({r_entire}) smaller than this_len ({r_this})"),
            });
        }
        if r_pkt != self.packet_num {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!(
                    "AFC packet sequence mismatch: expected {}, got {r_pkt}",
                    self.packet_num
                ),
            });
        }

        let hdr_data_len = usize::try_from(r_this - AFC_HEADER_LEN as u64).map_err(|_| {
            RustBridgeError::Protocol {
                layer: "afc",
                detail: "AFC header_data length overflow".to_string(),
            }
        })?;
        if hdr_data_len > MAX_AFC_HEADER_DATA_LEN {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!(
                    "AFC header_data length ({hdr_data_len}) exceeds limit ({MAX_AFC_HEADER_DATA_LEN})"
                ),
            });
        }

        let payload_len =
            usize::try_from(r_entire - r_this).map_err(|_| RustBridgeError::Protocol {
                layer: "afc",
                detail: "AFC payload length overflow".to_string(),
            })?;
        if payload_len > MAX_AFC_PAYLOAD_LEN {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!(
                    "AFC payload length ({payload_len}) exceeds limit ({MAX_AFC_PAYLOAD_LEN})"
                ),
            });
        }

        let r_hdr_data = if hdr_data_len > 0 {
            self.read_exact_bytes(hdr_data_len, "afc read response header_data")?
        } else {
            Vec::new()
        };

        let r_payload = if payload_len > 0 {
            self.read_exact_bytes(payload_len, "afc read response payload")?
        } else {
            Vec::new()
        };

        Ok((r_op, r_hdr_data, r_payload))
    }

    pub fn get_file_info(&mut self, path: &str) -> Result<HashMap<String, String>> {
        let mut arg = Vec::with_capacity(path.len() + 1);
        arg.extend_from_slice(path.as_bytes());
        arg.push(0);

        let (op, h, p) = self.request(AFC_OP_GET_FILE_INFO, &arg, &[])?;
        match op {
            AFC_OP_DATA => {
                let mut map = HashMap::new();
                let parts: Vec<&[u8]> = p.split(|&b| b == 0).filter(|s| !s.is_empty()).collect();
                for [k_bytes, v_bytes] in parts.as_chunks::<2>().0 {
                    let k = String::from_utf8_lossy(k_bytes).into_owned();
                    let v = String::from_utf8_lossy(v_bytes).into_owned();
                    map.insert(k, v);
                }
                Ok(map)
            }
            AFC_OP_STATUS => {
                let code = Self::parse_status(&h)?;
                Err(RustBridgeError::AfcStatus {
                    op: "get_file_info",
                    code,
                    path: Some(path.to_string()),
                })
            }
            other => Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("unexpected response op 0x{other:X} for get_file_info"),
            }),
        }
    }

    /// Allocation-light stat parser used during large directory scans (10,000+ entries).
    pub fn stat_entry(&mut self, path: &str) -> Result<AfcStat> {
        let mut arg = Vec::with_capacity(path.len() + 1);
        arg.extend_from_slice(path.as_bytes());
        arg.push(0);

        let (op, h, p) = self.request(AFC_OP_GET_FILE_INFO, &arg, &[])?;
        match op {
            AFC_OP_DATA => {
                let mut stat = AfcStat::default();
                let mut iter = p.split(|&b| b == 0).filter(|s| !s.is_empty());
                while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                    match k {
                        b"st_size" => {
                            if let Ok(s) = std::str::from_utf8(v) {
                                stat.size = s.parse::<u64>().unwrap_or(0);
                            }
                        }
                        b"st_ifmt" => {
                            stat.is_dir = v == b"S_IFDIR";
                        }
                        b"st_mtime" => {
                            if let Ok(s) = std::str::from_utf8(v) {
                                stat.mtime_nanos = s.parse::<u64>().unwrap_or(0);
                            }
                        }
                        _ => {}
                    }
                }
                Ok(stat)
            }
            AFC_OP_STATUS => {
                let code = Self::parse_status(&h)?;
                Err(RustBridgeError::AfcStatus {
                    op: "stat_entry",
                    code,
                    path: Some(path.to_string()),
                })
            }
            other => Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("unexpected response op 0x{other:X} for stat_entry"),
            }),
        }
    }

    pub fn read_directory(&mut self, path: &str) -> Result<Vec<String>> {
        let mut arg = Vec::with_capacity(path.len() + 1);
        arg.extend_from_slice(path.as_bytes());
        arg.push(0);

        let (op, h, p) = self.request(AFC_OP_READ_DIR, &arg, &[])?;
        match op {
            AFC_OP_DATA => {
                let items: Vec<String> = p
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty() && *s != b"." && *s != b"..")
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect();
                Ok(items)
            }
            AFC_OP_STATUS => {
                let code = Self::parse_status(&h)?;
                Err(RustBridgeError::AfcStatus {
                    op: "read_directory",
                    code,
                    path: Some(path.to_string()),
                })
            }
            other => Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("unexpected response op 0x{other:X} for read_directory"),
            }),
        }
    }

    pub fn list_directory_entries(&mut self, dir_path: &str) -> Result<Vec<AfcFileInfo>> {
        self.list_directory_entries_cancellable(dir_path, None, None)
    }

    /// Lists a directory with optional cancellation and progress reporting `(scanned, total)`.
    /// Stops immediately on cancellation or transport disconnect so 10,000+ file scans never hang.
    pub fn list_directory_entries_cancellable(
        &mut self,
        dir_path: &str,
        cancel: Option<&AtomicBool>,
        on_progress: Option<&dyn Fn(usize, usize)>,
    ) -> Result<Vec<AfcFileInfo>> {
        let names = self.read_directory(dir_path)?;
        let total = names.len();
        let mut entries = Vec::with_capacity(total);

        for (idx, name) in names.into_iter().enumerate() {
            if let Some(flag) = cancel {
                if flag.load(Ordering::Relaxed) {
                    return Err(RustBridgeError::Cancelled);
                }
            }

            let full_path = if dir_path.ends_with('/') {
                format!("{dir_path}{name}")
            } else {
                format!("{dir_path}/{name}")
            };

            let stat = match self.stat_entry(&full_path) {
                Ok(s) => s,
                Err(e) if e.is_disconnect() => return Err(e),
                Err(_) => AfcStat::default(),
            };

            entries.push(AfcFileInfo {
                name,
                path: full_path,
                size: stat.size,
                is_dir: stat.is_dir,
                mtime_nanos: stat.mtime_nanos,
                app_id: None,
                app_name: None,
            });

            if let Some(cb) = on_progress {
                if (idx + 1) % 64 == 0 || idx + 1 == total {
                    cb(idx + 1, total);
                }
            }
        }

        // Sort: directories first, then case-insensitive alphabetical
        entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        });

        Ok(entries)
    }

    pub fn open_file(&mut self, path: &str, mode: u64) -> Result<u64> {
        let mut header = Vec::with_capacity(8 + path.len() + 1);
        header
            .write_u64::<LittleEndian>(mode)
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("failed to encode open_file mode: {e}"),
            })?;
        header.extend_from_slice(path.as_bytes());
        header.push(0);

        let (op, h, _p) = self.request(AFC_OP_FILE_OPEN, &header, &[])?;
        match op {
            AFC_OP_FILE_OPEN_RES => {
                if h.len() < 8 {
                    return Err(RustBridgeError::Protocol {
                        layer: "afc",
                        detail: format!(
                            "AFC_OP_FILE_OPEN_RES header too short ({} bytes)",
                            h.len()
                        ),
                    });
                }
                let handle = Cursor::new(&h[..8])
                    .read_u64::<LittleEndian>()
                    .map_err(|e| RustBridgeError::Protocol {
                        layer: "afc",
                        detail: format!("failed reading file handle: {e}"),
                    })?;
                Ok(handle)
            }
            AFC_OP_STATUS => {
                let code = Self::parse_status(&h)?;
                Err(RustBridgeError::AfcStatus {
                    op: "open_file",
                    code,
                    path: Some(path.to_string()),
                })
            }
            other => Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("unexpected response op 0x{other:X} for open_file"),
            }),
        }
    }

    pub fn read_chunk(&mut self, handle: u64, size: u64) -> Result<Vec<u8>> {
        let mut header = [0u8; 16];
        {
            let mut cur = Cursor::new(&mut header[..]);
            cur.write_u64::<LittleEndian>(handle)
                .and_then(|_| cur.write_u64::<LittleEndian>(size))
                .map_err(|e| RustBridgeError::Protocol {
                    layer: "afc",
                    detail: format!("failed to encode read_chunk header: {e}"),
                })?;
        }

        let (op, h, p) = self.request(AFC_OP_FILE_READ, &header, &[])?;
        match op {
            AFC_OP_DATA => Ok(p),
            AFC_OP_STATUS => {
                let code = Self::parse_status(&h)?;
                if matches!(code, AfcErrorCode::Success | AfcErrorCode::EndOfData) {
                    Ok(Vec::new())
                } else {
                    Err(RustBridgeError::AfcStatus {
                        op: "read_chunk",
                        code,
                        path: None,
                    })
                }
            }
            other => Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("unexpected response op 0x{other:X} for read_chunk"),
            }),
        }
    }

    pub fn write_chunk(&mut self, handle: u64, data: &[u8]) -> Result<()> {
        let mut header = [0u8; 8];
        Cursor::new(&mut header[..])
            .write_u64::<LittleEndian>(handle)
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("failed to encode write_chunk header: {e}"),
            })?;

        let (op, h, _p) = self.request(AFC_OP_FILE_WRITE, &header, data)?;
        if op != AFC_OP_STATUS {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("expected AFC_OP_STATUS for write_chunk, got 0x{op:X}"),
            });
        }
        let code = Self::parse_status(&h)?;
        if code != AfcErrorCode::Success {
            return Err(RustBridgeError::AfcStatus {
                op: "write_chunk",
                code,
                path: None,
            });
        }
        Ok(())
    }

    pub fn seek_file(&mut self, handle: u64, whence: u64, offset: i64) -> Result<()> {
        let mut header = [0u8; 24];
        {
            let mut cur = Cursor::new(&mut header[..]);
            cur.write_u64::<LittleEndian>(handle)
                .and_then(|_| cur.write_u64::<LittleEndian>(whence))
                .and_then(|_| cur.write_i64::<LittleEndian>(offset))
                .map_err(|e| RustBridgeError::Protocol {
                    layer: "afc",
                    detail: format!("failed to encode seek_file header: {e}"),
                })?;
        }
        let (op, h, _p) = self.request(AFC_OP_FILE_SEEK, &header, &[])?;
        if op != AFC_OP_STATUS {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("expected AFC_OP_STATUS for seek_file, got 0x{op:X}"),
            });
        }
        let code = Self::parse_status(&h)?;
        if code != AfcErrorCode::Success {
            return Err(RustBridgeError::AfcStatus {
                op: "seek_file",
                code,
                path: None,
            });
        }
        Ok(())
    }

    pub fn close_file(&mut self, handle: u64) -> Result<()> {
        let mut header = [0u8; 8];
        Cursor::new(&mut header[..])
            .write_u64::<LittleEndian>(handle)
            .map_err(|e| RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("failed to encode close_file header: {e}"),
            })?;

        let (op, h, _p) = self.request(AFC_OP_FILE_CLOSE, &header, &[])?;
        if op != AFC_OP_STATUS {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("expected AFC_OP_STATUS for close_file, got 0x{op:X}"),
            });
        }
        let code = Self::parse_status(&h)?;
        if code != AfcErrorCode::Success {
            return Err(RustBridgeError::AfcStatus {
                op: "close_file",
                code,
                path: None,
            });
        }
        Ok(())
    }

    pub fn remove_path(&mut self, path: &str) -> Result<()> {
        let mut arg = Vec::with_capacity(path.len() + 1);
        arg.extend_from_slice(path.as_bytes());
        arg.push(0);

        let (op, h, _p) = self.request(AFC_OP_REMOVE_PATH, &arg, &[])?;
        if op != AFC_OP_STATUS {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("expected AFC_OP_STATUS for remove_path, got 0x{op:X}"),
            });
        }
        let code = Self::parse_status(&h)?;
        if code != AfcErrorCode::Success {
            return Err(RustBridgeError::AfcStatus {
                op: "remove_path",
                code,
                path: Some(path.to_string()),
            });
        }
        Ok(())
    }

    pub fn make_dir(&mut self, path: &str) -> Result<()> {
        let mut arg = Vec::with_capacity(path.len() + 1);
        arg.extend_from_slice(path.as_bytes());
        arg.push(0);

        let (op, h, _p) = self.request(AFC_OP_MAKE_DIR, &arg, &[])?;
        if op != AFC_OP_STATUS {
            return Err(RustBridgeError::Protocol {
                layer: "afc",
                detail: format!("expected AFC_OP_STATUS for make_dir, got 0x{op:X}"),
            });
        }
        let code = Self::parse_status(&h)?;
        if code != AfcErrorCode::Success {
            return Err(RustBridgeError::AfcStatus {
                op: "make_dir",
                code,
                path: Some(path.to_string()),
            });
        }
        Ok(())
    }
}
