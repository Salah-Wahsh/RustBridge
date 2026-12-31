use std::io::{Cursor, Read, Write};
use std::sync::{Arc, Mutex};

use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
use serde::{Deserialize, Serialize};

use crate::core::afc::AfcClient;
use crate::core::error::{Result, RustBridgeError};
use crate::core::tls::{wrap_tls, AnyStream};
use crate::core::transport::{UnixSocketTransport, UsbmuxTransport};
use crate::core::usbmux::{UsbDevice, UsbmuxClient};

pub const LOCKDOWN_PORT: u16 = 62078;
pub const SERVICE_AFC: &str = "com.apple.afc";
pub const SERVICE_HOUSE_ARREST: &str = "com.apple.mobile.house_arrest";
pub const SERVICE_INSTALLATION_PROXY: &str = "com.apple.mobile.installation_proxy";

pub const MAX_PLIST_FRAME_LEN: usize = 16 * 1024 * 1024;
const MAX_INSTALL_PROXY_PACKETS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub device_name: String,
    pub product_type: String,
    pub product_version: String,
    pub udid: String,
    pub battery_capacity: Option<u32>,
    pub battery_is_charging: Option<bool>,
    pub total_disk_bytes: Option<u64>,
    pub free_disk_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledApp {
    pub bundle_id: String,
    pub name: String,
    pub file_sharing_enabled: bool,
}

fn write_plist_frame<W: Write>(
    stream: &mut W,
    payload: &plist::Value,
    layer: &'static str,
) -> Result<()> {
    let mut body = Vec::new();
    plist::to_writer_xml(&mut body, payload).map_err(|e| RustBridgeError::Protocol {
        layer,
        detail: format!("failed to serialize XML plist: {e}"),
    })?;

    if body.len() > MAX_PLIST_FRAME_LEN {
        return Err(RustBridgeError::Protocol {
            layer,
            detail: format!("request plist too large ({} bytes)", body.len()),
        });
    }

    let len = u32::try_from(body.len()).map_err(|_| RustBridgeError::Protocol {
        layer,
        detail: "request plist length exceeds u32".to_string(),
    })?;

    let mut header = [0u8; 4];
    Cursor::new(&mut header[..])
        .write_u32::<BigEndian>(len)
        .map_err(|e| RustBridgeError::Protocol {
            layer,
            detail: format!("failed to encode frame length: {e}"),
        })?;

    stream
        .write_all(&header)
        .map_err(|e| RustBridgeError::from_transport_io(format!("{layer} write header"), e))?;
    stream
        .write_all(&body)
        .map_err(|e| RustBridgeError::from_transport_io(format!("{layer} write body"), e))?;
    stream
        .flush()
        .map_err(|e| RustBridgeError::from_transport_io(format!("{layer} flush"), e))?;
    Ok(())
}

fn read_plist_frame<R: Read>(stream: &mut R, layer: &'static str) -> Result<plist::Value> {
    let mut resp_hdr = [0u8; 4];
    stream
        .read_exact(&mut resp_hdr)
        .map_err(|e| RustBridgeError::from_transport_io(format!("{layer} read header"), e))?;

    let resp_len = Cursor::new(&resp_hdr)
        .read_u32::<BigEndian>()
        .map_err(|e| RustBridgeError::Protocol {
            layer,
            detail: format!("invalid frame length: {e}"),
        })? as usize;

    if resp_len == 0 || resp_len > MAX_PLIST_FRAME_LEN {
        return Err(RustBridgeError::Protocol {
            layer,
            detail: format!(
                "invalid response frame length {resp_len} (must be 1..={MAX_PLIST_FRAME_LEN})"
            ),
        });
    }

    let mut resp_body = vec![0u8; resp_len];
    stream
        .read_exact(&mut resp_body)
        .map_err(|e| RustBridgeError::from_transport_io(format!("{layer} read body"), e))?;

    plist::Value::from_reader(Cursor::new(&resp_body)).map_err(|e| RustBridgeError::Protocol {
        layer,
        detail: format!("failed to parse response plist: {e}"),
    })
}

fn map_lockdown_error(err_code: &str, udid: &str, service: Option<&str>) -> RustBridgeError {
    match err_code {
        "PasswordProtected" | "EscrowLocked" | "DeviceLocked" => RustBridgeError::DeviceLocked {
            detail: format!("lockdownd returned '{err_code}'"),
        },
        "InvalidHostID"
        | "PairingDialogResponsePending"
        | "UserDeniedPairing"
        | "PairProhibited"
        | "MCProtected" => RustBridgeError::PairingRequired {
            udid: udid.to_string(),
            detail: format!("lockdownd returned '{err_code}'"),
        },
        other => RustBridgeError::LockdownService {
            service: service.unwrap_or("lockdownd").to_string(),
            code: other.to_string(),
        },
    }
}

pub struct LockdownClient {
    stream: Option<AnyStream>,
    udid: String,
}

impl LockdownClient {
    pub fn connect(device_id: u32) -> Result<Self> {
        let transport = UnixSocketTransport::default();
        Self::connect_with(&transport, device_id, String::new())
    }

    pub fn connect_with(
        transport: &dyn UsbmuxTransport,
        device_id: u32,
        udid: String,
    ) -> Result<Self> {
        let stream =
            UsbmuxClient::connect_to_device_port_with(transport, device_id, LOCKDOWN_PORT)?;
        Ok(Self {
            stream: Some(AnyStream::Plain(stream)),
            udid,
        })
    }

    fn stream_mut(&mut self) -> Result<&mut AnyStream> {
        self.stream
            .as_mut()
            .ok_or_else(|| RustBridgeError::DeviceDisconnected {
                detail: "lockdown stream is closed".to_string(),
            })
    }

    pub fn send_request(&mut self, payload: &plist::Value) -> Result<plist::Value> {
        let stream = self.stream_mut()?;
        write_plist_frame(stream, payload, "lockdown")?;
        read_plist_frame(stream, "lockdown")
    }

    pub fn get_value(&mut self, key: Option<&str>, domain: Option<&str>) -> Result<plist::Value> {
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "Request".to_string(),
            plist::Value::String("GetValue".to_string()),
        );
        dict.insert(
            "Label".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );
        if let Some(k) = key {
            dict.insert("Key".to_string(), plist::Value::String(k.to_string()));
        }
        if let Some(d) = domain {
            dict.insert("Domain".to_string(), plist::Value::String(d.to_string()));
        }

        let resp = self.send_request(&plist::Value::Dictionary(dict))?;
        let d = resp
            .as_dictionary()
            .ok_or_else(|| RustBridgeError::Protocol {
                layer: "lockdown",
                detail: "GetValue response is not a dictionary".to_string(),
            })?;

        if let Some(err) = d.get("Error").and_then(|v| v.as_string()) {
            return Err(map_lockdown_error(err, &self.udid, domain));
        }

        Ok(d.get("Value")
            .cloned()
            .unwrap_or_else(|| plist::Value::Dictionary(plist::Dictionary::new())))
    }

    pub fn start_session(
        &mut self,
        host_id: &str,
        system_buid: &str,
        cert_data: &[u8],
        key_data: &[u8],
    ) -> Result<()> {
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "Request".to_string(),
            plist::Value::String("StartSession".to_string()),
        );
        dict.insert(
            "HostID".to_string(),
            plist::Value::String(host_id.to_string()),
        );
        dict.insert(
            "SystemBUID".to_string(),
            plist::Value::String(system_buid.to_string()),
        );
        dict.insert(
            "Label".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );

        let resp = self.send_request(&plist::Value::Dictionary(dict))?;
        let d = resp
            .as_dictionary()
            .ok_or_else(|| RustBridgeError::Protocol {
                layer: "lockdown",
                detail: "StartSession response is not a dictionary".to_string(),
            })?;

        if let Some(err) = d.get("Error").and_then(|v| v.as_string()) {
            return Err(map_lockdown_error(err, &self.udid, Some("StartSession")));
        }

        let enable_ssl = d
            .get("EnableSessionSSL")
            .and_then(|v| v.as_boolean())
            .unwrap_or(false);

        if enable_ssl {
            let current =
                self.stream
                    .take()
                    .ok_or_else(|| RustBridgeError::DeviceDisconnected {
                        detail: "lockdown stream closed before TLS upgrade".to_string(),
                    })?;

            match current {
                AnyStream::Plain(plain_stream) => {
                    let tls_stream = wrap_tls(plain_stream, cert_data, key_data)?;
                    self.stream = Some(AnyStream::Tls(tls_stream));
                }
                AnyStream::Tls(tls_stream) => {
                    self.stream = Some(AnyStream::Tls(tls_stream));
                }
            }
        }
        Ok(())
    }

    pub fn start_service(&mut self, service_name: &str) -> Result<(u16, bool)> {
        self.start_service_with_escrow(service_name, None)
    }

    pub fn start_service_with_escrow(
        &mut self,
        service_name: &str,
        escrow_bag: Option<&[u8]>,
    ) -> Result<(u16, bool)> {
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "Request".to_string(),
            plist::Value::String("StartService".to_string()),
        );
        dict.insert(
            "Service".to_string(),
            plist::Value::String(service_name.to_string()),
        );
        dict.insert(
            "Label".to_string(),
            plist::Value::String("rustbridge".to_string()),
        );
        if let Some(bag) = escrow_bag {
            dict.insert("EscrowBag".to_string(), plist::Value::Data(bag.to_vec()));
        }

        let resp = self.send_request(&plist::Value::Dictionary(dict))?;
        let d = resp
            .as_dictionary()
            .ok_or_else(|| RustBridgeError::Protocol {
                layer: "lockdown",
                detail: "StartService response is not a dictionary".to_string(),
            })?;

        if let Some(err) = d.get("Error").and_then(|v| v.as_string()) {
            return Err(map_lockdown_error(err, &self.udid, Some(service_name)));
        }

        let port_u64 = d
            .get("Port")
            .and_then(|v| v.as_unsigned_integer())
            .unwrap_or(0);
        let port = u16::try_from(port_u64).unwrap_or(0);
        let ssl = d
            .get("EnableServiceSSL")
            .and_then(|v| v.as_boolean())
            .unwrap_or(false);

        if port == 0 {
            return Err(RustBridgeError::LockdownService {
                service: service_name.to_string(),
                code: "device returned port 0".to_string(),
            });
        }
        Ok((port, ssl))
    }
}

#[derive(Clone)]
pub struct ActiveSession {
    pub device_id: u32,
    pub udid: String,
    pub info: DeviceInfo,
    pair_record: plist::Dictionary,
    transport: Arc<dyn UsbmuxTransport>,
    lockdown: Arc<Mutex<LockdownClient>>,
}

impl ActiveSession {
    pub fn list_devices() -> Result<Vec<UsbDevice>> {
        let transport = UnixSocketTransport::default();
        UsbmuxClient::list_devices_with(&transport)
    }

    pub fn list_devices_with(transport: &dyn UsbmuxTransport) -> Result<Vec<UsbDevice>> {
        UsbmuxClient::list_devices_with(transport)
    }

    pub fn open_first_device() -> Result<Self> {
        Self::open_device(None)
    }

    pub fn open_device(udid: Option<&str>) -> Result<Self> {
        let transport: Arc<dyn UsbmuxTransport> = Arc::new(UnixSocketTransport::default());
        Self::open_device_with_transport(transport, udid)
    }

    pub fn open_device_with_transport(
        transport: Arc<dyn UsbmuxTransport>,
        udid: Option<&str>,
    ) -> Result<Self> {
        let devices = UsbmuxClient::list_devices_with(transport.as_ref())?;
        let dev = match udid {
            Some(target) => devices
                .into_iter()
                .find(|d| d.serial_number == target)
                .ok_or_else(|| RustBridgeError::DeviceNotFound {
                    udid: target.to_string(),
                })?,
            None => devices
                .into_iter()
                .next()
                .ok_or(RustBridgeError::NoDeviceFound)?,
        };

        let pair_record =
            UsbmuxClient::read_pair_record_with(transport.as_ref(), &dev.serial_number)?;
        let host_id = pair_record
            .get("HostID")
            .and_then(|v| v.as_string())
            .ok_or_else(|| RustBridgeError::PairingRequired {
                udid: dev.serial_number.clone(),
                detail: "pairing record missing HostID".to_string(),
            })?
            .to_string();
        let system_buid = pair_record
            .get("SystemBUID")
            .and_then(|v| v.as_string())
            .ok_or_else(|| RustBridgeError::PairingRequired {
                udid: dev.serial_number.clone(),
                detail: "pairing record missing SystemBUID".to_string(),
            })?
            .to_string();
        let host_cert = pair_record
            .get("HostCertificate")
            .and_then(|v| v.as_data())
            .ok_or_else(|| RustBridgeError::PairingRequired {
                udid: dev.serial_number.clone(),
                detail: "pairing record missing HostCertificate".to_string(),
            })?
            .to_vec();
        let host_key = pair_record
            .get("HostPrivateKey")
            .and_then(|v| v.as_data())
            .ok_or_else(|| RustBridgeError::PairingRequired {
                udid: dev.serial_number.clone(),
                detail: "pairing record missing HostPrivateKey".to_string(),
            })?
            .to_vec();

        let mut lockdown = LockdownClient::connect_with(
            transport.as_ref(),
            dev.device_id,
            dev.serial_number.clone(),
        )?;
        let basic_info = lockdown.get_value(None, None)?;
        let b_dict = basic_info.as_dictionary();

        let dev_name = b_dict
            .and_then(|d| d.get("DeviceName"))
            .and_then(|v| v.as_string())
            .unwrap_or("iPhone")
            .to_string();
        let prod_type = b_dict
            .and_then(|d| d.get("ProductType"))
            .and_then(|v| v.as_string())
            .unwrap_or("iPhone")
            .to_string();
        let prod_ver = b_dict
            .and_then(|d| d.get("ProductVersion"))
            .and_then(|v| v.as_string())
            .unwrap_or("Unknown")
            .to_string();

        lockdown.start_session(&host_id, &system_buid, &host_cert, &host_key)?;

        // Query disk and battery telemetry inside the authenticated session.
        let disk_val = lockdown.get_value(None, Some("com.apple.disk_usage")).ok();
        let d_dict = disk_val.as_ref().and_then(|v| v.as_dictionary());
        let total_disk = d_dict
            .and_then(|d| d.get("TotalDiskCapacity"))
            .and_then(|v| v.as_unsigned_integer());
        let free_disk = d_dict
            .and_then(|d| d.get("TotalDataAvailable"))
            .and_then(|v| v.as_unsigned_integer());

        let batt_val = lockdown
            .get_value(None, Some("com.apple.mobile.battery"))
            .ok();
        let batt_dict = batt_val.as_ref().and_then(|v| v.as_dictionary());
        let batt_pct = batt_dict
            .and_then(|d| d.get("BatteryCurrentCapacity"))
            .and_then(|v| v.as_unsigned_integer())
            .and_then(|v| u32::try_from(v).ok());
        let batt_charging = batt_dict
            .and_then(|d| d.get("BatteryIsCharging"))
            .and_then(|v| v.as_boolean());

        let info = DeviceInfo {
            device_name: dev_name,
            product_type: prod_type,
            product_version: prod_ver,
            udid: dev.serial_number.clone(),
            battery_capacity: batt_pct,
            battery_is_charging: batt_charging,
            total_disk_bytes: total_disk,
            free_disk_bytes: free_disk,
        };

        Ok(Self {
            device_id: dev.device_id,
            udid: dev.serial_number,
            info,
            pair_record,
            transport,
            lockdown: Arc::new(Mutex::new(lockdown)),
        })
    }

    /// Re-establish a fresh session to the same device UDID (handles USB replug where `device_id` changes).
    pub fn reconnect(&self) -> Result<Self> {
        Self::open_device_with_transport(Arc::clone(&self.transport), Some(&self.udid))
    }

    fn pair_credentials(&self) -> Result<(&[u8], &[u8])> {
        let cert = self
            .pair_record
            .get("HostCertificate")
            .and_then(|v| v.as_data())
            .ok_or_else(|| RustBridgeError::PairingRequired {
                udid: self.udid.clone(),
                detail: "pairing record missing HostCertificate".to_string(),
            })?;
        let key = self
            .pair_record
            .get("HostPrivateKey")
            .and_then(|v| v.as_data())
            .ok_or_else(|| RustBridgeError::PairingRequired {
                udid: self.udid.clone(),
                detail: "pairing record missing HostPrivateKey".to_string(),
            })?;
        Ok((cert, key))
    }

    fn connect_service_stream(&self, service_name: &str) -> Result<AnyStream> {
        let escrow_bag = self.pair_record.get("EscrowBag").and_then(|v| v.as_data());

        let (port, need_ssl) = {
            let mut guard =
                self.lockdown
                    .lock()
                    .map_err(|_| RustBridgeError::DeviceDisconnected {
                        detail: "lockdown session mutex poisoned".to_string(),
                    })?;
            match guard.start_service(service_name) {
                Ok(res) => res,
                Err(RustBridgeError::DeviceLocked { .. }) if escrow_bag.is_some() => {
                    guard.start_service_with_escrow(service_name, escrow_bag)?
                }
                Err(e) => return Err(e),
            }
        };

        let stream = UsbmuxClient::connect_to_device_port_with(
            self.transport.as_ref(),
            self.device_id,
            port,
        )?;

        if need_ssl {
            let (host_cert, host_key) = self.pair_credentials()?;
            Ok(AnyStream::Tls(wrap_tls(stream, host_cert, host_key)?))
        } else {
            Ok(AnyStream::Plain(stream))
        }
    }

    pub fn open_afc(&self) -> Result<AfcClient> {
        let stream = self.connect_service_stream(SERVICE_AFC)?;
        Ok(AfcClient::new(stream))
    }

    pub fn open_app_house_arrest(&self, app_id: &str) -> Result<AfcClient> {
        let mut any_stream = self.connect_service_stream(SERVICE_HOUSE_ARREST)?;

        let mut cmd = plist::Dictionary::new();
        cmd.insert(
            "Command".to_string(),
            plist::Value::String("VendDocuments".to_string()),
        );
        cmd.insert(
            "Identifier".to_string(),
            plist::Value::String(app_id.to_string()),
        );

        write_plist_frame(
            &mut any_stream,
            &plist::Value::Dictionary(cmd),
            "house_arrest",
        )?;
        let val = read_plist_frame(&mut any_stream, "house_arrest")?;

        let dict = val
            .as_dictionary()
            .ok_or_else(|| RustBridgeError::Protocol {
                layer: "house_arrest",
                detail: "VendDocuments response is not a dictionary".to_string(),
            })?;

        let status = dict.get("Status").and_then(|v| v.as_string()).unwrap_or("");

        if status != "Complete" {
            let err = dict
                .get("Error")
                .and_then(|v| v.as_string())
                .unwrap_or("App file sharing not permitted or app not found");
            return Err(RustBridgeError::HouseArrest {
                app_id: app_id.to_string(),
                detail: err.to_string(),
            });
        }

        Ok(AfcClient::new(any_stream))
    }

    pub fn list_sharing_apps(&self) -> Result<Vec<InstalledApp>> {
        let mut any_stream = self.connect_service_stream(SERVICE_INSTALLATION_PROXY)?;

        let mut client_options = plist::Dictionary::new();
        client_options.insert(
            "ApplicationType".to_string(),
            plist::Value::String("User".to_string()),
        );
        let attrs = vec![
            plist::Value::String("CFBundleIdentifier".to_string()),
            plist::Value::String("CFBundleDisplayName".to_string()),
            plist::Value::String("CFBundleName".to_string()),
            plist::Value::String("UIFileSharingEnabled".to_string()),
        ];
        client_options.insert("ReturnAttributes".to_string(), plist::Value::Array(attrs));

        let mut req = plist::Dictionary::new();
        req.insert(
            "Command".to_string(),
            plist::Value::String("Browse".to_string()),
        );
        req.insert(
            "ClientOptions".to_string(),
            plist::Value::Dictionary(client_options),
        );

        write_plist_frame(
            &mut any_stream,
            &plist::Value::Dictionary(req),
            "installation_proxy",
        )?;

        let mut apps = Vec::new();
        for _ in 0..MAX_INSTALL_PROXY_PACKETS {
            let val = read_plist_frame(&mut any_stream, "installation_proxy")?;
            let dict = val
                .as_dictionary()
                .ok_or_else(|| RustBridgeError::Protocol {
                    layer: "installation_proxy",
                    detail: "Browse response is not a dictionary".to_string(),
                })?;

            if let Some(err) = dict.get("Error").and_then(|v| v.as_string()) {
                return Err(RustBridgeError::LockdownService {
                    service: SERVICE_INSTALLATION_PROXY.to_string(),
                    code: err.to_string(),
                });
            }

            if let Some(list) = dict.get("CurrentList").and_then(|v| v.as_array()) {
                for item in list {
                    if let Some(app_d) = item.as_dictionary() {
                        let bundle_id = app_d
                            .get("CFBundleIdentifier")
                            .and_then(|v| v.as_string())
                            .unwrap_or("")
                            .to_string();
                        let name = app_d
                            .get("CFBundleDisplayName")
                            .or_else(|| app_d.get("CFBundleName"))
                            .and_then(|v| v.as_string())
                            .unwrap_or(&bundle_id)
                            .to_string();
                        let sharing = app_d
                            .get("UIFileSharingEnabled")
                            .and_then(|v| v.as_boolean())
                            .unwrap_or(false);

                        if !bundle_id.is_empty() && sharing {
                            apps.push(InstalledApp {
                                bundle_id,
                                name,
                                file_sharing_enabled: sharing,
                            });
                        }
                    }
                }
            }

            if dict
                .get("Status")
                .and_then(|v| v.as_string())
                .is_some_and(|s| s == "Complete")
            {
                apps.sort_by_key(|a| a.name.to_lowercase());
                return Ok(apps);
            }
        }

        Err(RustBridgeError::Protocol {
            layer: "installation_proxy",
            detail: format!("exceeded {MAX_INSTALL_PROXY_PACKETS} packets without Complete status"),
        })
    }
}
