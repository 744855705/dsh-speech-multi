//! The remotes this Mac can see and the pure rules for matching them.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::address::normalize_address;
use crate::discovery::{dedupe_by_address, pick_remote, Identified};

pub const VENDOR_ID: &str = "0x18d1";
pub const PRODUCT_ID: &str = "0x9450";
pub const FALLBACK_NAME: &str = "Chromecast Remote";
const VENDOR_NUMBER: i64 = 0x18d1;
const PRODUCT_NUMBER: i64 = 0x9450;
pub const KNOWN_FIRMWARES: &[&str] = &["26.2"];
pub const DISCOVERY_TTL_MS: u64 = 5_000;
pub const DISCOVERY_TIMEOUT_MS: u64 = 10_000;

/// One remote that is currently connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DarwinDiscovered {
    pub address: String,
    pub name: String,
    pub path: String,
    pub firmware: Option<String>,
}

impl Identified for DarwinDiscovered {
    fn address(&self) -> &str {
        &self.address
    }
}

/// Normalise an address printed by the system.
pub fn canonical(raw: Option<&str>) -> Option<String> {
    normalize_address(raw)
}

/// One HID node, as the IO registry prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidNode {
    pub address: String,
    pub vendor_id: i64,
    pub product_id: i64,
    pub firmware: Option<String>,
}

fn strip_quotes(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn property_of(line: &str) -> Option<(String, String)> {
    let first = line.find('"')?;
    let rest = &line[first + 1..];
    let closing = rest.find('"')?;
    let key = &rest[..closing];
    let after = rest[closing + 1..].trim_start();
    let after = after.strip_prefix('=')?;
    let value = after.trim();
    Some((key.to_string(), strip_quotes(value).to_string()))
}

/// Pick the HID nodes out of one `ioreg` dump.
pub fn hid_nodes_from(text: &str) -> Vec<HidNode> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    let mut properties: HashMap<String, String> = HashMap::new();
    let flush = |properties: &mut HashMap<String, String>, nodes: &mut Vec<HidNode>| {
        let address = canonical(properties.get("DeviceAddress").map(String::as_str));
        let vendor_id = properties
            .get("VendorID")
            .and_then(|value| value.trim().parse::<i64>().ok());
        let product_id = properties
            .get("ProductID")
            .and_then(|value| value.trim().parse::<i64>().ok());
        if let (Some(address), Some(vendor_id), Some(product_id)) = (address, vendor_id, product_id)
        {
            let firmware = properties
                .get("kBTFirmwareRevisionKey")
                .filter(|value| !value.is_empty())
                .cloned();
            nodes.push(HidNode {
                address,
                vendor_id,
                product_id,
                firmware,
            });
        }
        properties.clear();
    };
    for line in text.lines() {
        if line.contains("+-o ") {
            flush(&mut properties, &mut nodes);
            continue;
        }
        if let Some((key, value)) = property_of(line) {
            if matches!(
                key.as_str(),
                "VendorID" | "ProductID" | "DeviceAddress" | "kBTFirmwareRevisionKey"
            ) {
                properties.insert(key, value);
            }
        }
    }
    flush(&mut properties, &mut nodes);
    nodes
}

fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Pick the remotes out of one `system_profiler` report.
pub fn remotes_from(report: &Value, hid: &[HidNode]) -> Vec<DarwinDiscovered> {
    let Some(controllers) = report.get("SPBluetoothDataType").and_then(Value::as_array) else {
        return Vec::new();
    };
    let nodes: HashMap<&str, &HidNode> = hid
        .iter()
        .map(|node| (node.address.as_str(), node))
        .collect();
    let mut found = Vec::new();
    for controller in controllers {
        let Some(connected) = controller.get("device_connected").and_then(Value::as_array) else {
            continue;
        };
        for entry in connected {
            let Some(entry_object) = entry.as_object() else {
                continue;
            };
            for (name, info) in entry_object {
                let Some(device) = info.as_object() else {
                    continue;
                };
                let Some(address) = canonical(device.get("device_address").and_then(Value::as_str))
                else {
                    continue;
                };
                let vendor_id = js_string(device.get("device_vendorID")).to_lowercase();
                let product_id = js_string(device.get("device_productID")).to_lowercase();
                if vendor_id == VENDOR_ID && product_id == PRODUCT_ID {
                    found.push(DarwinDiscovered {
                        address: address.clone(),
                        name: if name.is_empty() {
                            FALLBACK_NAME.to_string()
                        } else {
                            name.clone()
                        },
                        path: address,
                        firmware: None,
                    });
                    continue;
                }
                if !vendor_id.is_empty() || !product_id.is_empty() {
                    continue;
                }
                let Some(node) = nodes.get(address.as_str()) else {
                    continue;
                };
                if node.vendor_id != VENDOR_NUMBER || node.product_id != PRODUCT_NUMBER {
                    continue;
                }
                let Some(firmware) = node.firmware.clone() else {
                    continue;
                };
                if !KNOWN_FIRMWARES.contains(&firmware.as_str()) {
                    continue;
                }
                found.push(DarwinDiscovered {
                    address: address.clone(),
                    name: if name.is_empty() {
                        FALLBACK_NAME.to_string()
                    } else {
                        name.clone()
                    },
                    path: address,
                    firmware: Some(firmware),
                });
            }
        }
    }
    dedupe_by_address(&found)
}

/// Whether any connected entry arrived without PnP ids.
pub fn needs_hid(report: &Value) -> bool {
    let Some(controllers) = report.get("SPBluetoothDataType").and_then(Value::as_array) else {
        return false;
    };
    for controller in controllers {
        let Some(connected) = controller.get("device_connected").and_then(Value::as_array) else {
            continue;
        };
        for entry in connected {
            let Some(entry_object) = entry.as_object() else {
                continue;
            };
            for info in entry_object.values() {
                let Some(device) = info.as_object() else {
                    continue;
                };
                if !device.contains_key("device_vendorID")
                    && !device.contains_key("device_productID")
                {
                    return true;
                }
            }
        }
    }
    false
}

async fn run_system(command: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    let child = speech_platform::hidden_tokio_command(command)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

async fn read_report(timeout_ms: u64) -> Option<Value> {
    let stdout = run_system(
        "system_profiler",
        &["SPBluetoothDataType", "-json"],
        timeout_ms,
    )
    .await?;
    serde_json::from_str(&stdout).ok()
}

async fn read_hid_nodes(timeout_ms: u64) -> Vec<HidNode> {
    let Some(stdout) = run_system(
        "ioreg",
        &["-r", "-c", "IOHIDDevice", "-l", "-w", "0"],
        timeout_ms,
    )
    .await
    else {
        return Vec::new();
    };
    hid_nodes_from(&stdout)
}

struct CacheEntry {
    value: Vec<DarwinDiscovered>,
    at: Instant,
}

static CACHE: Mutex<Option<CacheEntry>> = Mutex::new(None);

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Every remote currently connected.
pub async fn discover(fresh: bool) -> Vec<DarwinDiscovered> {
    if !fresh {
        let cached = lock_recover(&CACHE);
        if let Some(entry) = cached.as_ref() {
            if entry.at.elapsed() < Duration::from_millis(DISCOVERY_TTL_MS) {
                return entry.value.clone();
            }
        }
    }
    let report = read_report(DISCOVERY_TIMEOUT_MS).await;
    let hid = match &report {
        Some(report) if needs_hid(report) => read_hid_nodes(DISCOVERY_TIMEOUT_MS).await,
        _ => Vec::new(),
    };
    let value = match report {
        Some(report) => remotes_from(&report, &hid),
        None => Vec::new(),
    };
    {
        let mut cached = lock_recover(&CACHE);
        *cached = Some(CacheEntry {
            value: value.clone(),
            at: Instant::now(),
        });
    }
    value
}

/// Forget the cached discovery answer.
pub fn forget_discovery_cache() {
    *lock_recover(&CACHE) = None;
}

/// The firmware the HID node for one address reports.
pub async fn firmware_at(address: &str) -> Option<String> {
    let wanted = canonical(Some(address))?;
    let nodes = read_hid_nodes(DISCOVERY_TIMEOUT_MS).await;
    nodes
        .into_iter()
        .find(|node| node.address == wanted)
        .and_then(|node| node.firmware)
}

/// The firmware of one discovered entry when discovery already read it.
pub fn firmware_from_discovered(remotes: &[DarwinDiscovered], address: &str) -> Option<String> {
    let wanted = canonical(Some(address))?;
    remotes
        .iter()
        .find(|remote| remote.address == wanted)
        .and_then(|remote| remote.firmware.clone())
}

/// Which remote to use when the user has not chosen one.
pub async fn resolve_address(
    chosen: Option<&str>,
    available: Option<&[DarwinDiscovered]>,
) -> Option<String> {
    match available {
        Some(remotes) => pick_remote(chosen, remotes),
        None => {
            let remotes = discover(false).await;
            pick_remote(chosen, &remotes)
        }
    }
}
