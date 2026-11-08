#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Write};
use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use crate::core::tls::AnyStream;

pub const AFC_MAGIC: &[u8; 8] = b"CFA6LPAA";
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
pub const AFC_OP_FILE_CLOSE: u64 = 0x14;

pub const AFC_FOPEN_RDONLY: u64 = 1;
pub const AFC_FOPEN_WRONLY: u64 = 3;

#[derive(Debug, Clone)]
pub struct AfcFileInfo {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub mtime_nanos: u64,
    pub app_id: Option<String>,
    pub app_name: Option<String>,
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

    fn read_exact_bytes(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.stream.read_exact(&mut buf)?;
        Ok(buf)
    }

    pub fn request(
        &mut self,
        op: u64,
        header_data: &[u8],
        payload: &[u8],
    ) -> io::Result<(u64, Vec<u8>, Vec<u8>)> {
        self.packet_num += 1;
        let entire_len = (40 + header_data.len() + payload.len()) as u64;
        let this_len = (40 + header_data.len()) as u64;

        let mut hdr = Vec::with_capacity(40);
        hdr.write_all(AFC_MAGIC)?;
        hdr.write_u64::<LittleEndian>(entire_len)?;
        hdr.write_u64::<LittleEndian>(this_len)?;
        hdr.write_u64::<LittleEndian>(self.packet_num)?;
        hdr.write_u64::<LittleEndian>(op)?;

        self.stream.write_all(&hdr)?;
        if !header_data.is_empty() {
            self.stream.write_all(header_data)?;
        }
        if !payload.is_empty() {
            self.stream.write_all(payload)?;
        }
        self.stream.flush()?;

        let resp_hdr = self.read_exact_bytes(40)?;
        let mut cur = Cursor::new(&resp_hdr);
        let mut magic = [0u8; 8];
        cur.read_exact(&mut magic)?;
        if &magic != AFC_MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid AFC magic"));
        }
        let r_entire = cur.read_u64::<LittleEndian>()?;
        let r_this = cur.read_u64::<LittleEndian>()?;
        let _r_pkt = cur.read_u64::<LittleEndian>()?;
        let r_op = cur.read_u64::<LittleEndian>()?;

        let r_hdr_data = if r_this > 40 {
            self.read_exact_bytes((r_this - 40) as usize)?
        } else {
            Vec::new()
        };

        let r_payload = if r_entire > r_this {
            self.read_exact_bytes((r_entire - r_this) as usize)?
        } else {
            Vec::new()
        };

        Ok((r_op, r_hdr_data, r_payload))
    }

    pub fn get_file_info(&mut self, path: &str) -> io::Result<Option<HashMap<String, String>>> {
        let mut arg = path.as_bytes().to_vec();
        arg.push(0); // null terminator

        let (op, _h, p) = self.request(AFC_OP_GET_FILE_INFO, &arg, &[])?;
        if op == AFC_OP_DATA {
            let mut map = HashMap::new();
            let parts: Vec<&[u8]> = p.split(|&b| b == 0).filter(|s| !s.is_empty()).collect();
            for chunk in parts.chunks_exact(2) {
                let k = String::from_utf8_lossy(chunk[0]).to_string();
                let v = String::from_utf8_lossy(chunk[1]).to_string();
                map.insert(k, v);
            }
            Ok(Some(map))
        } else {
            Ok(None)
        }
    }

    pub fn read_directory(&mut self, path: &str) -> io::Result<Vec<String>> {
        let mut arg = path.as_bytes().to_vec();
        arg.push(0);

        let (op, _h, p) = self.request(AFC_OP_READ_DIR, &arg, &[])?;
        if op == AFC_OP_DATA {
            let items: Vec<String> = p
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty() && *s != b"." && *s != b"..")
                .map(|s| String::from_utf8_lossy(s).to_string())
                .collect();
            Ok(items)
        } else {
            Ok(Vec::new())
        }
    }

    pub fn list_directory_entries(&mut self, dir_path: &str) -> io::Result<Vec<AfcFileInfo>> {
        let names = self.read_directory(dir_path)?;
        let mut entries = Vec::new();

        for name in names {
            let full_path = if dir_path.ends_with('/') {
                format!("{}{}", dir_path, name)
            } else {
                format!("{}/{}", dir_path, name)
            };

            let (size, is_dir, mtime) = if let Ok(Some(info)) = self.get_file_info(&full_path) {
                let s = info.get("st_size").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                let is_directory = info.get("st_ifmt").map(|v| v == "S_IFDIR").unwrap_or(false);
                let m = info.get("st_mtime").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                (s, is_directory, m)
            } else {
                (0, false, 0)
            };

            entries.push(AfcFileInfo {
                name,
                path: full_path,
                size,
                is_dir,
                mtime_nanos: mtime,
                app_id: None,
                app_name: None,
            });
        }

        // Sort: directories first, then alphabetical
        entries.sort_by(|a, b| {
            if a.is_dir == b.is_dir {
                a.name.to_lowercase().cmp(&b.name.to_lowercase())
            } else if a.is_dir {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });

        Ok(entries)
    }

    pub fn open_file(&mut self, path: &str, mode: u64) -> io::Result<u64> {
        let mut header = Vec::with_capacity(8 + path.len() + 1);
        header.write_u64::<LittleEndian>(mode)?;
        header.write_all(path.as_bytes())?;
        header.push(0);

        let (op, h, _p) = self.request(AFC_OP_FILE_OPEN, &header, &[])?;
        if op != AFC_OP_FILE_OPEN_RES || h.len() < 8 {
            return Err(io::Error::new(io::ErrorKind::Other, format!("AFC open_file failed on '{}'", path)));
        }

        let handle = Cursor::new(&h).read_u64::<LittleEndian>()?;
        Ok(handle)
    }

    pub fn read_chunk(&mut self, handle: u64, size: u64) -> io::Result<Vec<u8>> {
        let mut header = Vec::with_capacity(16);
        header.write_u64::<LittleEndian>(handle)?;
        header.write_u64::<LittleEndian>(size)?;

        let (op, _h, p) = self.request(AFC_OP_FILE_READ, &header, &[])?;
        if op == AFC_OP_DATA {
            Ok(p)
        } else {
            Err(io::Error::new(io::ErrorKind::UnexpectedEof, "AFC read_chunk failed"))
        }
    }

    pub fn write_chunk(&mut self, handle: u64, data: &[u8]) -> io::Result<()> {
        let mut header = Vec::with_capacity(8);
        header.write_u64::<LittleEndian>(handle)?;

        let (op, h, _p) = self.request(AFC_OP_FILE_WRITE, &header, data)?;
        if op == AFC_OP_STATUS && !h.is_empty() {
            let status = Cursor::new(&h).read_u64::<LittleEndian>()?;
            if status != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    format!("AFC write status error code {} (7 = iPhone disk full)", status),
                ));
            }
        }
        Ok(())
    }

    pub fn close_file(&mut self, handle: u64) -> io::Result<()> {
        let mut header = Vec::with_capacity(8);
        header.write_u64::<LittleEndian>(handle)?;
        let _ = self.request(AFC_OP_FILE_CLOSE, &header, &[])?;
        Ok(())
    }

    pub fn remove_path(&mut self, path: &str) -> io::Result<()> {
        let mut arg = path.as_bytes().to_vec();
        arg.push(0);
        let _ = self.request(AFC_OP_REMOVE_PATH, &arg, &[])?;
        Ok(())
    }
}
