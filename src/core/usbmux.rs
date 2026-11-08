#![allow(dead_code)]

use std::io::{self, Cursor, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;
use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use serde::{Deserialize, Serialize};

pub const USBMUX_SOCKET_PATH: &str = "/var/run/usbmuxd";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsbDevice {
    pub device_id: u32,
    pub serial_number: String,
    pub connection_type: String,
}

#[derive(Debug, Clone)]
pub enum DeviceEvent {
    Attached(UsbDevice),
    Detached(u32),
}

pub struct UsbmuxClient {
    stream: UnixStream,
    tag: u32,
}

impl UsbmuxClient {
    pub fn connect() -> io::Result<Self> {
        let stream = match UnixStream::connect(USBMUX_SOCKET_PATH) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "No iPhone detected on USB (usbmuxd is idle). Please plug in your iPhone and unlock the screen.",
                ));
            }
            Err(e) => return Err(e),
        };
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self { stream, tag: 1 })
    }

    pub fn send_request(&mut self, payload: &plist::Value) -> io::Result<plist::Value> {
        let mut body = Vec::new();
        plist::to_writer_xml(&mut body, payload)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let total_len = 16 + body.len() as u32;
        let mut header = Vec::with_capacity(16);
        header.write_u32::<LittleEndian>(total_len)?;
        header.write_u32::<LittleEndian>(1)?; // Version = 1
        header.write_u32::<LittleEndian>(8)?; // MessageType = 8 (plist)
        header.write_u32::<LittleEndian>(self.tag)?;
        self.tag += 1;

        self.stream.write_all(&header)?;
        self.stream.write_all(&body)?;
        self.stream.flush()?;

        // Read response header
        let mut resp_header = [0u8; 16];
        self.stream.read_exact(&mut resp_header)?;
        let mut cur = Cursor::new(&resp_header);
        let resp_len = cur.read_u32::<LittleEndian>()?;
        let _version = cur.read_u32::<LittleEndian>()?;
        let _msg_type = cur.read_u32::<LittleEndian>()?;
        let _tag = cur.read_u32::<LittleEndian>()?;

        if resp_len < 16 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid usbmux response length"));
        }

        let body_len = (resp_len - 16) as usize;
        let mut resp_body = vec![0u8; body_len];
        self.stream.read_exact(&mut resp_body)?;

        let val = plist::Value::from_reader(Cursor::new(&resp_body))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(val)
    }

    pub fn list_devices() -> io::Result<Vec<UsbDevice>> {
        let mut client = Self::connect()?;
        let mut dict = plist::Dictionary::new();
        dict.insert("MessageType".to_string(), plist::Value::String("ListDevices".to_string()));
        dict.insert("ClientVersionString".to_string(), plist::Value::String("rustbridge".to_string()));
        dict.insert("ProgName".to_string(), plist::Value::String("rustbridge".to_string()));

        let resp = client.send_request(&plist::Value::Dictionary(dict))?;
        let mut devices = Vec::new();

        if let Some(list) = resp.as_dictionary().and_then(|d| d.get("DeviceList")).and_then(|v| v.as_array()) {
            for item in list {
                if let Some(d) = item.as_dictionary() {
                    let dev_id = d.get("DeviceID").and_then(|v| v.as_unsigned_integer()).unwrap_or(0) as u32;
                    let props = d.get("Properties").and_then(|v| v.as_dictionary());
                    let conn_type = props
                        .and_then(|p| p.get("ConnectionType"))
                        .and_then(|v| v.as_string())
                        .unwrap_or("Unknown")
                        .to_string();
                    let serial = props
                        .and_then(|p| p.get("SerialNumber"))
                        .and_then(|v| v.as_string())
                        .unwrap_or("")
                        .to_string();

                    if conn_type == "USB" && !serial.is_empty() {
                        devices.push(UsbDevice {
                            device_id: dev_id,
                            serial_number: serial,
                            connection_type: conn_type,
                        });
                    }
                }
            }
        }
        Ok(devices)
    }

    pub fn read_pair_record(udid: &str) -> io::Result<plist::Dictionary> {
        let mut client = Self::connect()?;
        let mut dict = plist::Dictionary::new();
        dict.insert("MessageType".to_string(), plist::Value::String("ReadPairRecord".to_string()));
        dict.insert("PairRecordID".to_string(), plist::Value::String(udid.to_string()));
        dict.insert("ClientVersionString".to_string(), plist::Value::String("rustbridge".to_string()));
        dict.insert("ProgName".to_string(), plist::Value::String("rustbridge".to_string()));

        let resp = client.send_request(&plist::Value::Dictionary(dict))?;
        if let Some(rec_data) = resp.as_dictionary().and_then(|d| d.get("PairRecordData")).and_then(|v| v.as_data()) {
            let parsed = plist::Value::from_reader(Cursor::new(rec_data))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Some(dict) = parsed.into_dictionary() {
                return Ok(dict);
            }
        }

        // Fallback: check /var/lib/lockdown/<udid>.plist
        let fallback_path = format!("/var/lib/lockdown/{}.plist", udid);
        if let Ok(file) = std::fs::File::open(&fallback_path) {
            if let Ok(val) = plist::Value::from_reader(file) {
                if let Some(dict) = val.into_dictionary() {
                    return Ok(dict);
                }
            }
        }

        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Pairing record for device {} not found. Ensure the iPhone is unlocked and trusted.", udid),
        ))
    }

    pub fn connect_to_device_port(device_id: u32, port: u16) -> io::Result<UnixStream> {
        let mut client = Self::connect()?;
        let mut dict = plist::Dictionary::new();
        dict.insert("MessageType".to_string(), plist::Value::String("Connect".to_string()));
        dict.insert("DeviceID".to_string(), plist::Value::Integer(device_id.into()));
        dict.insert("PortNumber".to_string(), plist::Value::Integer((port.to_be() as i64).into()));
        dict.insert("ClientVersionString".to_string(), plist::Value::String("rustbridge".to_string()));
        dict.insert("ProgName".to_string(), plist::Value::String("rustbridge".to_string()));

        let resp = client.send_request(&plist::Value::Dictionary(dict))?;
        let number = resp
            .as_dictionary()
            .and_then(|d| d.get("Number"))
            .and_then(|v| v.as_signed_integer())
            .unwrap_or(-1);

        if number != 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("usbmux Connect to device {} port {} returned error code {}", device_id, port, number),
            ));
        }

        // Set longer timeouts for streaming transfers
        client.stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        client.stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        Ok(client.stream)
    }
}
