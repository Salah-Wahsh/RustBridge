use std::io::{Cursor, Read, Write};
use std::time::Duration;

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use serde::{Deserialize, Serialize};

use crate::core::error::{Result, RustBridgeError};
use crate::core::transport::{BoxedStream, UnixSocketTransport, UsbmuxTransport};

pub const USBMUX_HEADER_LEN: usize = 16;
pub const USBMUX_VERSION_PLIST: u32 = 1;
pub const USBMUX_MSG_PLIST: u32 = 8;
pub const MAX_USBMUX_BODY_LEN: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDevice {
    pub device_id: u32,
    pub serial_number: String,
    pub connection_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceEvent {
    Attached(UsbDevice),
    Detached(u32),
}

pub struct UsbmuxClient {
    stream: BoxedStream,
    tag: u32,
}

impl UsbmuxClient {
    pub fn connect() -> Result<Self> {
        let transport = UnixSocketTransport::default();
        Self::connect_with(&transport)
    }

    pub fn connect_with(transport: &dyn UsbmuxTransport) -> Result<Self> {
        let stream = transport.connect_usbmux()?;
        Ok(Self { stream, tag: 1 })
    }

    pub fn from_stream(stream: BoxedStream) -> Self {
        Self { stream, tag: 1 }
    }

    pub fn into_stream(self) -> BoxedStream {
        self.stream
    }

    pub fn send_request(&mut self, payload: &plist::Value) -> Result<plist::Value> {
        let mut body = Vec::new();
        plist::to_writer_xml(&mut body, payload).map_err(|e| RustBridgeError::Protocol {
            layer: "usbmux",
            detail: format!("failed to serialize request plist: {e}"),
        })?;

        if body.len() > MAX_USBMUX_BODY_LEN {
            return Err(RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!("request body too large ({} bytes)", body.len()),
            });
        }

        let total_len = u32::try_from(USBMUX_HEADER_LEN + body.len()).map_err(|_| {
            RustBridgeError::Protocol {
                layer: "usbmux",
                detail: "request length exceeds u32".to_string(),
            }
        })?;

        let sent_tag = self.tag;
        self.tag = self.tag.wrapping_add(1).max(1);

        let mut header = [0u8; USBMUX_HEADER_LEN];
        {
            let mut cur = Cursor::new(&mut header[..]);
            cur.write_u32::<LittleEndian>(total_len)
                .map_err(|e| RustBridgeError::Protocol {
                    layer: "usbmux",
                    detail: format!("header write error: {e}"),
                })?;
            cur.write_u32::<LittleEndian>(USBMUX_VERSION_PLIST)
                .map_err(|e| RustBridgeError::Protocol {
                    layer: "usbmux",
                    detail: format!("header write error: {e}"),
                })?;
            cur.write_u32::<LittleEndian>(USBMUX_MSG_PLIST)
                .map_err(|e| RustBridgeError::Protocol {
                    layer: "usbmux",
                    detail: format!("header write error: {e}"),
                })?;
            cur.write_u32::<LittleEndian>(sent_tag)
                .map_err(|e| RustBridgeError::Protocol {
                    layer: "usbmux",
                    detail: format!("header write error: {e}"),
                })?;
        }

        self.stream
            .write_all(&header)
            .map_err(|e| RustBridgeError::from_transport_io("usbmux write header", e))?;
        self.stream
            .write_all(&body)
            .map_err(|e| RustBridgeError::from_transport_io("usbmux write body", e))?;
        self.stream
            .flush()
            .map_err(|e| RustBridgeError::from_transport_io("usbmux flush", e))?;

        let mut resp_header = [0u8; USBMUX_HEADER_LEN];
        self.stream
            .read_exact(&mut resp_header)
            .map_err(|e| RustBridgeError::from_transport_io("usbmux read response header", e))?;

        let mut cur = Cursor::new(&resp_header);
        let resp_len = cur
            .read_u32::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!("invalid response length field: {e}"),
            })? as usize;
        let _version = cur
            .read_u32::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!("invalid response version field: {e}"),
            })?;
        let _msg_type = cur
            .read_u32::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!("invalid response msg_type field: {e}"),
            })?;
        let resp_tag = cur
            .read_u32::<LittleEndian>()
            .map_err(|e| RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!("invalid response tag field: {e}"),
            })?;

        if resp_len < USBMUX_HEADER_LEN {
            return Err(RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!("response length {resp_len} is smaller than 16-byte header"),
            });
        }

        let body_len = resp_len - USBMUX_HEADER_LEN;
        if body_len > MAX_USBMUX_BODY_LEN {
            return Err(RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!(
                    "response body length {body_len} exceeds safety limit {MAX_USBMUX_BODY_LEN}"
                ),
            });
        }

        if resp_tag != 0 && resp_tag != sent_tag {
            return Err(RustBridgeError::Protocol {
                layer: "usbmux",
                detail: format!("response tag mismatch: expected {sent_tag}, got {resp_tag}"),
            });
        }

        let mut resp_body = vec![0u8; body_len];
        self.stream
            .read_exact(&mut resp_body)
            .map_err(|e| RustBridgeError::from_transport_io("usbmux read response body", e))?;

        plist::Value::from_reader(Cursor::new(&resp_body)).map_err(|e| RustBridgeError::Protocol {
            layer: "usbmux",
            detail: format!("invalid response plist: {e}"),
        })
    }

    pub fn list_devices() -> Result<Vec<UsbDevice>> {
        let transport = UnixSocketTransport::default();
        Self::list_devices_with(&transport)
    }

    pub fn list_devices_with(transport: &dyn UsbmuxTransport) -> Result<Vec<UsbDevice>> {
        let mut client = Self::connect_with(transport)?;
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "MessageType".to_string(),
            plist::Value::String("ListDevices".to_string()),
        );
        dict.insert(
            "ClientVersionString".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );
        dict.insert(
            "ProgName".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );

        let resp = client.send_request(&plist::Value::Dictionary(dict))?;
        let mut devices = Vec::new();

        if let Some(list) = resp
            .as_dictionary()
            .and_then(|d| d.get("DeviceList"))
            .and_then(|v| v.as_array())
        {
            for item in list {
                if let Some(d) = item.as_dictionary() {
                    let Some(dev_id_u64) = d.get("DeviceID").and_then(|v| v.as_unsigned_integer())
                    else {
                        continue;
                    };
                    let Ok(dev_id) = u32::try_from(dev_id_u64) else {
                        continue;
                    };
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

    pub fn read_pair_record(udid: &str) -> Result<plist::Dictionary> {
        let transport = UnixSocketTransport::default();
        Self::read_pair_record_with(&transport, udid)
    }

    pub fn read_pair_record_with(
        transport: &dyn UsbmuxTransport,
        udid: &str,
    ) -> Result<plist::Dictionary> {
        let mut client = Self::connect_with(transport)?;
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "MessageType".to_string(),
            plist::Value::String("ReadPairRecord".to_string()),
        );
        dict.insert(
            "PairRecordID".to_string(),
            plist::Value::String(udid.to_string()),
        );
        dict.insert(
            "ClientVersionString".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );
        dict.insert(
            "ProgName".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );

        let resp = client.send_request(&plist::Value::Dictionary(dict))?;
        if let Some(rec_data) = resp
            .as_dictionary()
            .and_then(|d| d.get("PairRecordData"))
            .and_then(|v| v.as_data())
        {
            let parsed = plist::Value::from_reader(Cursor::new(rec_data)).map_err(|e| {
                RustBridgeError::Protocol {
                    layer: "usbmux",
                    detail: format!("invalid PairRecordData plist for {udid}: {e}"),
                }
            })?;
            if let Some(dict) = parsed.into_dictionary() {
                return Ok(dict);
            }
        }

        if let Some(dict) = transport.read_fallback_pair_record(udid)? {
            return Ok(dict);
        }

        Err(RustBridgeError::PairingRequired {
            udid: udid.to_string(),
            detail: "no pairing record found in usbmuxd or /var/lib/lockdown".to_string(),
        })
    }

    pub fn connect_to_device_port(device_id: u32, port: u16) -> Result<BoxedStream> {
        let transport = UnixSocketTransport::default();
        Self::connect_to_device_port_with(&transport, device_id, port)
    }

    pub fn connect_to_device_port_with(
        transport: &dyn UsbmuxTransport,
        device_id: u32,
        port: u16,
    ) -> Result<BoxedStream> {
        let mut client = Self::connect_with(transport)?;
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "MessageType".to_string(),
            plist::Value::String("Connect".to_string()),
        );
        dict.insert(
            "DeviceID".to_string(),
            plist::Value::Integer(device_id.into()),
        );
        dict.insert(
            "PortNumber".to_string(),
            plist::Value::Integer((port.to_be() as i64).into()),
        );
        dict.insert(
            "ClientVersionString".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );
        dict.insert(
            "ProgName".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );

        let resp = client.send_request(&plist::Value::Dictionary(dict))?;
        let number = resp
            .as_dictionary()
            .and_then(|d| d.get("Number"))
            .and_then(|v| v.as_signed_integer())
            .unwrap_or(-1);

        if number != 0 {
            return match number {
                2 => Err(RustBridgeError::DeviceDisconnected {
                    detail: format!(
                        "usbmuxd reports device {device_id} is no longer attached (code 2)"
                    ),
                }),
                3 => Err(RustBridgeError::LockdownService {
                    service: format!("port:{port}"),
                    code: "connection refused by device (usbmux code 3)".to_string(),
                }),
                other => Err(RustBridgeError::Protocol {
                    layer: "usbmux",
                    detail: format!(
                        "Connect to device {device_id} port {port} failed with code {other}"
                    ),
                }),
            };
        }

        // Extend socket timeouts for large file streaming transfers
        client
            .stream
            .set_io_timeouts(Some(Duration::from_secs(30)), Some(Duration::from_secs(30)))
            .map_err(|e| RustBridgeError::Io {
                context: "setting device stream timeouts".to_string(),
                source: e,
            })?;
        Ok(client.stream)
    }
}
