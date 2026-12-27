//! The system switch that decides whether a media key launches a player.
#![allow(unsafe_code)]

use serde_json::Value;

use crate::platform::darwin::devices::{PRODUCT_ID, VENDOR_ID};
use crate::platform::{MediaKeyInfo, MediaKeyState, MediaKeySwitch};

/// The firmware the switch was measured against.
pub const MEASURED_FIRMWARE: &str = "26.5";

/// The macOS release the switch was measured on.
pub const MEASURED_MACOS: &str = "15.8.3";

/// What turns the media-key agent off, as the user runs it.
pub const DISABLE_COMMAND: &str =
    "launchctl disable gui/$(id -u)/com.apple.rcd && launchctl bootout gui/$(id -u)/com.apple.rcd";

/// What turns the media-key agent back on, as the user runs it.
pub const RESTORE_COMMAND: &str =
    "launchctl enable gui/$(id -u)/com.apple.rcd && launchctl bootstrap gui/$(id -u) /System/Library/LaunchAgents/com.apple.rcd.plist";

/// Whether one device and one system release are the measured pair.
pub fn measured(firmware: Option<&str>, macos: Option<&str>) -> bool {
    firmware == Some(MEASURED_FIRMWARE) && macos == Some(MEASURED_MACOS)
}

/// Whether launchd's override list has the media-key agent disabled.
pub fn rcd_disabled(overrides: &str) -> bool {
    let mut search_from = 0;
    while let Some(found) = overrides[search_from..].find("\"com.apple.rcd\"") {
        let index = search_from + found + "\"com.apple.rcd\"".len();
        let rest = overrides[index..].trim_start();
        if let Some(rest) = rest.strip_prefix("=>") {
            let rest = rest.trim_start();
            if rest.starts_with("disabled") {
                return true;
            }
        }
        search_from = index;
    }
    false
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

/// Pick the remote's firmware revision out of one system report.
pub fn firmware_from(report: &Value) -> Option<String> {
    let controllers = report
        .get("SPBluetoothDataType")
        .and_then(Value::as_array)?;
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
                let vendor = js_string(device.get("device_vendorID")).to_lowercase();
                if vendor != VENDOR_ID {
                    continue;
                }
                let product = js_string(device.get("device_productID")).to_lowercase();
                if product != PRODUCT_ID {
                    continue;
                }
                let firmware = device.get("device_firmwareVersion");
                return match firmware {
                    Some(Value::String(text)) => Some(text.clone()),
                    _ => None,
                };
            }
        }
    }
    None
}

async fn run_stdout(file: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    let child = speech_platform::hidden_tokio_command(file)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let output = tokio::time::timeout(
        std::time::Duration::from_millis(timeout_ms),
        child.wait_with_output(),
    )
    .await
    .ok()?
    .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        None
    }
}

async fn read_firmware() -> Option<String> {
    let text = run_stdout("system_profiler", &["SPBluetoothDataType", "-json"], 10_000).await?;
    let parsed = serde_json::from_str::<Value>(&text).ok()?;
    firmware_from(&parsed)
}

async fn read_macos() -> Option<String> {
    let text = run_stdout("sw_vers", &["-productVersion"], 5_000).await?;
    Some(text.trim().to_string())
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

async fn read_disabled_overrides() -> Option<String> {
    let uid = current_uid();
    let target = format!("gui/{uid}");
    run_stdout("launchctl", &["print-disabled", &target], 5_000).await
}

/// The measured media-key switch for this machine, when it applies.
pub async fn describe() -> Option<MediaKeyInfo> {
    let (firmware, macos) = tokio::join!(read_firmware(), read_macos());
    if !measured(firmware.as_deref(), macos.as_deref()) {
        return None;
    }
    let overrides = read_disabled_overrides().await?;
    let state = if rcd_disabled(&overrides) {
        MediaKeyState::Off
    } else {
        MediaKeyState::On
    };
    Some(MediaKeyInfo {
        state,
        command: if state == MediaKeyState::On {
            DISABLE_COMMAND.to_string()
        } else {
            RESTORE_COMMAND.to_string()
        },
    })
}

/// Switch adapter for the backend contract.
pub struct DarwinMediaKeySwitch;

#[async_trait::async_trait]
impl MediaKeySwitch for DarwinMediaKeySwitch {
    async fn describe(&self) -> Option<MediaKeyInfo> {
        describe().await
    }
}
