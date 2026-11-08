#![allow(dead_code)]

use std::io::{self, Cursor, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
use serde::{Deserialize, Serialize};

use crate::core::afc::AfcClient;
use crate::core::tls::{wrap_tls, AnyStream};
use crate::core::usbmux::UsbmuxClient;

pub const LOCKDOWN_PORT: u16 = 62078;
pub const SERVICE_AFC: &str = "com.apple.afc";
pub const SERVICE_HOUSE_ARREST: &str = "com.apple.mobile.house_arrest";

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledApp {
    pub bundle_id: String,
    pub name: String,
    pub file_sharing_enabled: bool,
}

pub struct LockdownClient {
    stream: AnyStream,
}

impl LockdownClient {
    pub fn connect(device_id: u32) -> io::Result<Self> {
        let stream = UsbmuxClient::connect_to_device_port(device_id, LOCKDOWN_PORT)?;
        Ok(Self {
            stream: AnyStream::Plain(stream),
        })
    }

    pub fn send_request(&mut self, payload: &plist::Value) -> io::Result<plist::Value> {
        let mut body = Vec::new();
        plist::to_writer_xml(&mut body, payload)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let mut header = Vec::with_capacity(4);
        header.write_u32::<BigEndian>(body.len() as u32)?;

        self.stream.write_all(&header)?;
        self.stream.write_all(&body)?;
        self.stream.flush()?;

        let mut resp_hdr = [0u8; 4];
        self.stream.read_exact(&mut resp_hdr)?;
        let resp_len = Cursor::new(&resp_hdr).read_u32::<BigEndian>()? as usize;

        let mut resp_body = vec![0u8; resp_len];
        self.stream.read_exact(&mut resp_body)?;

        let val = plist::Value::from_reader(Cursor::new(&resp_body))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(val)
    }

    pub fn get_value(&mut self, key: Option<&str>, domain: Option<&str>) -> io::Result<plist::Value> {
        let mut dict = plist::Dictionary::new();
        dict.insert("Request".to_string(), plist::Value::String("GetValue".to_string()));
        dict.insert("Label".to_string(), plist::Value::String("rustbridge".to_string()));
        if let Some(k) = key {
            dict.insert("Key".to_string(), plist::Value::String(k.to_string()));
        }
        if let Some(d) = domain {
            dict.insert("Domain".to_string(), plist::Value::String(d.to_string()));
        }

        let resp = self.send_request(&plist::Value::Dictionary(dict))?;
        let val = resp
            .as_dictionary()
            .and_then(|d| d.get("Value"))
            .cloned()
            .unwrap_or(plist::Value::Dictionary(plist::Dictionary::new()));
        Ok(val)
    }

    pub fn start_session(
        &mut self,
        host_id: &str,
        system_buid: &str,
        cert_data: &[u8],
        key_data: &[u8],
    ) -> io::Result<()> {
        let mut dict = plist::Dictionary::new();
        dict.insert("Request".to_string(), plist::Value::String("StartSession".to_string()));
        dict.insert("HostID".to_string(), plist::Value::String(host_id.to_string()));
        dict.insert("SystemBUID".to_string(), plist::Value::String(system_buid.to_string()));
        dict.insert("Label".to_string(), plist::Value::String("rustbridge".to_string()));

        let resp = self.send_request(&plist::Value::Dictionary(dict))?;
        let d = resp.as_dictionary().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid StartSession response")
        })?;

        let enable_ssl = d.get("EnableSessionSSL").and_then(|v| v.as_boolean()).unwrap_or(false);
        if enable_ssl {
            let plain_stream = match std::mem::replace(&mut self.stream, AnyStream::Plain(UnixStream::pair()?.0)) {
                AnyStream::Plain(s) => s,
                AnyStream::Tls(_) => return Ok(()), // Already TLS
            };
            let tls_stream = wrap_tls(plain_stream, cert_data, key_data)?;
            self.stream = AnyStream::Tls(tls_stream);
        }
        Ok(())
    }

    pub fn start_service(&mut self, service_name: &str) -> io::Result<(u16, bool)> {
        let mut dict = plist::Dictionary::new();
        dict.insert("Request".to_string(), plist::Value::String("StartService".to_string()));
        dict.insert("Service".to_string(), plist::Value::String(service_name.to_string()));
        dict.insert("Label".to_string(), plist::Value::String("rustbridge".to_string()));

        let resp = self.send_request(&plist::Value::Dictionary(dict))?;
        let d = resp.as_dictionary().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid StartService response")
        })?;

        let port = d.get("Port").and_then(|v| v.as_unsigned_integer()).unwrap_or(0) as u16;
        let ssl = d.get("EnableServiceSSL").and_then(|v| v.as_boolean()).unwrap_or(false);

        if port == 0 {
            let err = d.get("Error").and_then(|v| v.as_string()).unwrap_or("Unknown error");
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("Failed to start service {}: {}", service_name, err),
            ));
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
    lockdown: Arc<Mutex<LockdownClient>>,
}

impl ActiveSession {
    pub fn open_first_device() -> io::Result<Self> {
        let devices = UsbmuxClient::list_devices()?;
        let dev = devices.into_iter().next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "No USB-connected iPhone found. Please plug in your iPhone and tap 'Trust'.")
        })?;

        let pair_record = UsbmuxClient::read_pair_record(&dev.serial_number)?;
        let host_id = pair_record.get("HostID").and_then(|v| v.as_string()).unwrap_or("").to_string();
        let system_buid = pair_record.get("SystemBUID").and_then(|v| v.as_string()).unwrap_or("").to_string();
        let host_cert = pair_record.get("HostCertificate").and_then(|v| v.as_data()).map(|s| s.to_vec()).unwrap_or_default();
        let host_key = pair_record.get("HostPrivateKey").and_then(|v| v.as_data()).map(|s| s.to_vec()).unwrap_or_default();

        let mut lockdown = LockdownClient::connect(dev.device_id)?;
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

        // Start TLS session
        lockdown.start_session(&host_id, &system_buid, &host_cert, &host_key)?;

        // Query disk and battery inside the secure session
        let disk_val = lockdown.get_value(None, Some("com.apple.disk_usage")).ok();
        let d_dict = disk_val.as_ref().and_then(|v| v.as_dictionary());
        let total_disk = d_dict.and_then(|d| d.get("TotalDiskCapacity")).and_then(|v| v.as_unsigned_integer());
        let free_disk = d_dict.and_then(|d| d.get("TotalDataAvailable")).and_then(|v| v.as_unsigned_integer());

        let batt_val = lockdown.get_value(None, Some("com.apple.mobile.battery")).ok();
        let batt_dict = batt_val.as_ref().and_then(|v| v.as_dictionary());
        let batt_pct = batt_dict.and_then(|d| d.get("BatteryCurrentCapacity")).and_then(|v| v.as_unsigned_integer()).map(|v| v as u32);
        let batt_charging = batt_dict.and_then(|d| d.get("BatteryIsCharging")).and_then(|v| v.as_boolean());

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
            lockdown: Arc::new(Mutex::new(lockdown)),
        })
    }

    pub fn open_afc(&self) -> io::Result<AfcClient> {
        let (port, need_ssl) = self.lockdown
            .lock()
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("Lock error: {}", e)))?
            .start_service(SERVICE_AFC)?;

        let stream = UsbmuxClient::connect_to_device_port(self.device_id, port)?;
        let host_cert = self.pair_record.get("HostCertificate").and_then(|v| v.as_data()).unwrap();
        let host_key = self.pair_record.get("HostPrivateKey").and_then(|v| v.as_data()).unwrap();

        let any_stream = if need_ssl {
            AnyStream::Tls(wrap_tls(stream, host_cert, host_key)?)
        } else {
            AnyStream::Plain(stream)
        };

        Ok(AfcClient::new(any_stream))
    }

    pub fn open_app_house_arrest(&self, app_id: &str) -> io::Result<AfcClient> {
        let (port, need_ssl) = self.lockdown
            .lock()
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("Lock error: {}", e)))?
            .start_service(SERVICE_HOUSE_ARREST)?;

        let stream = UsbmuxClient::connect_to_device_port(self.device_id, port)?;
        let host_cert = self.pair_record.get("HostCertificate").and_then(|v| v.as_data()).unwrap();
        let host_key = self.pair_record.get("HostPrivateKey").and_then(|v| v.as_data()).unwrap();

        let mut any_stream = if need_ssl {
            AnyStream::Tls(wrap_tls(stream, host_cert, host_key)?)
        } else {
            AnyStream::Plain(stream)
        };

        // Send VendDocuments handshake
        let mut cmd = plist::Dictionary::new();
        cmd.insert("Command".to_string(), plist::Value::String("VendDocuments".to_string()));
        cmd.insert("Identifier".to_string(), plist::Value::String(app_id.to_string()));

        let mut body = Vec::new();
        plist::to_writer_xml(&mut body, &plist::Value::Dictionary(cmd))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let mut header = Vec::with_capacity(4);
        header.write_u32::<BigEndian>(body.len() as u32)?;
        any_stream.write_all(&header)?;
        any_stream.write_all(&body)?;
        any_stream.flush()?;

        let mut resp_hdr = [0u8; 4];
        any_stream.read_exact(&mut resp_hdr)?;
        let resp_len = Cursor::new(&resp_hdr).read_u32::<BigEndian>()? as usize;
        let mut resp_body = vec![0u8; resp_len];
        any_stream.read_exact(&mut resp_body)?;

        let val = plist::Value::from_reader(Cursor::new(&resp_body))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let status = val.as_dictionary()
            .and_then(|d| d.get("Status"))
            .and_then(|v| v.as_string())
            .unwrap_or("");

        if status != "Complete" {
            let err = val.as_dictionary()
                .and_then(|d| d.get("Error"))
                .and_then(|v| v.as_string())
                .unwrap_or("App file sharing not permitted or app not found");
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Failed to open app '{}': {}", app_id, err),
            ));
        }

        Ok(AfcClient::new(any_stream))
    }

    pub fn list_sharing_apps(&self) -> io::Result<Vec<InstalledApp>> {
        let (port, need_ssl) = self.lockdown
            .lock()
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("Lock error: {}", e)))?
            .start_service("com.apple.mobile.installation_proxy")?;

        let stream = UsbmuxClient::connect_to_device_port(self.device_id, port)?;
        let host_cert = self.pair_record.get("HostCertificate").and_then(|v| v.as_data()).unwrap();
        let host_key = self.pair_record.get("HostPrivateKey").and_then(|v| v.as_data()).unwrap();

        let mut any_stream = if need_ssl {
            AnyStream::Tls(wrap_tls(stream, host_cert, host_key)?)
        } else {
            AnyStream::Plain(stream)
        };

        // Prepare Browse command
        let mut client_options = plist::Dictionary::new();
        client_options.insert("ApplicationType".to_string(), plist::Value::String("User".to_string()));
        let mut attrs = Vec::new();
        attrs.push(plist::Value::String("CFBundleIdentifier".to_string()));
        attrs.push(plist::Value::String("CFBundleDisplayName".to_string()));
        attrs.push(plist::Value::String("CFBundleName".to_string()));
        attrs.push(plist::Value::String("UIFileSharingEnabled".to_string()));
        client_options.insert("ReturnAttributes".to_string(), plist::Value::Array(attrs));

        let mut req = plist::Dictionary::new();
        req.insert("Command".to_string(), plist::Value::String("Browse".to_string()));
        req.insert("ClientOptions".to_string(), plist::Value::Dictionary(client_options));

        let mut body = Vec::new();
        plist::to_writer_xml(&mut body, &plist::Value::Dictionary(req))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let mut header = Vec::with_capacity(4);
        header.write_u32::<BigEndian>(body.len() as u32)?;
        any_stream.write_all(&header)?;
        any_stream.write_all(&body)?;
        any_stream.flush()?;

        let mut apps = Vec::new();
        loop {
            let mut resp_hdr = [0u8; 4];
            any_stream.read_exact(&mut resp_hdr)?;
            let resp_len = Cursor::new(&resp_hdr).read_u32::<BigEndian>()? as usize;
            let mut resp_body = vec![0u8; resp_len];
            any_stream.read_exact(&mut resp_body)?;

            let val = plist::Value::from_reader(Cursor::new(&resp_body))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

            if let Some(dict) = val.as_dictionary() {
                if let Some(list) = dict.get("CurrentList").and_then(|v| v.as_array()) {
                    for item in list {
                        if let Some(app_d) = item.as_dictionary() {
                            let bundle_id = app_d.get("CFBundleIdentifier")
                                .and_then(|v| v.as_string())
                                .unwrap_or("").to_string();
                            let name = app_d.get("CFBundleDisplayName")
                                .or_else(|| app_d.get("CFBundleName"))
                                .and_then(|v| v.as_string())
                                .unwrap_or(&bundle_id)
                                .to_string();
                            let sharing = app_d.get("UIFileSharingEnabled")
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
                if let Some(status) = dict.get("Status").and_then(|v| v.as_string()) {
                    if status == "Complete" {
                        break;
                    }
                }
            }
        }

        apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(apps)
    }
}
