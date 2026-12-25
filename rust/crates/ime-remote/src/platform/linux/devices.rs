//! The remotes this machine has seen.

use std::fs;

use crate::address::normalize_address;
use crate::discovery::{dedupe_by_address, pick_remote};
use crate::platform::Remote;

/// The remote's ids, as sysfs prints them in `HID_ID`.
pub const HID_ID: &str = "0005:000018D1:00009450";

/// Where sysfs publishes the raw report devices.
pub const HIDRAW_ROOT: &str = "/sys/class/hidraw";

fn is_hex_digit4(text: &str) -> bool {
    text.len() == 4 && text.chars().all(|character| character.is_ascii_hexdigit())
}

fn is_placeholder_id(id: &str) -> bool {
    let mut parts = id.split(':');
    let (Some(model), Some(vendor), Some(product), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    is_hex_digit4(model)
        && !vendor.is_empty()
        && vendor.chars().all(|character| character == '0')
        && !product.is_empty()
        && product.chars().all(|character| character == '0')
}

fn field_of(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(value) = line.strip_prefix(name) {
            if let Some(value) = value.strip_prefix('=') {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// Read one hidraw device's identity from its uevent text.
pub fn identity_from(entry: &str, text: &str) -> Option<Remote> {
    let id = field_of(text, "HID_ID").unwrap_or_default();
    let address = normalize_address(field_of(text, "HID_UNIQ").as_deref())?;
    let name = field_of(text, "HID_NAME").unwrap_or_default();
    let known =
        id == HID_ID || (is_placeholder_id(&id) && name.to_lowercase().contains("chromecast"));
    if !known {
        return None;
    }
    Some(Remote {
        address,
        name: if name.is_empty() {
            "Chromecast Remote".to_string()
        } else {
            name
        },
        path: format!("/dev/{entry}"),
    })
}

fn identity_of(entry: &str) -> Option<Remote> {
    let text = fs::read_to_string(format!("{HIDRAW_ROOT}/{entry}/device/uevent")).ok()?;
    identity_from(entry, &text)
}

/// Every remote currently connected.
pub fn discover() -> Vec<Remote> {
    let Ok(entries) = fs::read_dir(HIDRAW_ROOT) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(device) = identity_of(&name) {
            found.push(device);
        }
    }
    dedupe_by_address(&found)
}

/// The node for one remote.
pub fn device_at(address: &str) -> Option<Remote> {
    let wanted = normalize_address(Some(address))?;
    discover()
        .into_iter()
        .find(|device| device.address == wanted)
}

/// Which remote to use when the user has not chosen one.
pub fn resolve_address(chosen: Option<&str>) -> Option<String> {
    pick_remote(chosen, &discover())
}
