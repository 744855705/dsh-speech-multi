use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use ime_remote::actions::chord::parse_chord;
use ime_remote::actions::darwin::{
    macos_helper_path, macos_key_mapping, MacOsKeyMapping, MACOS_KEY_CODES,
};
use ime_remote::actions::linux::{
    linux_key_codes, parse_linux_codes, LINUX_KEY_CODES, LINUX_X11_KEYSYMS, UINPUT_UDEV_COMMAND,
};
use ime_remote::actions::win32::{
    base64_encode, powershell_launch_args, windows_virtual_key_codes, WINDOWS_VK_CODES,
};
use ime_remote::link::child_transport::{start_child_transport, ChildTransportOptions};
use ime_remote::link::line_protocol::{parse_chunk, HelperMessage};
use ime_remote::platform::darwin::devices::{
    hid_nodes_from, needs_hid, remotes_from, resolve_address, HidNode,
};
use ime_remote::platform::darwin::helper_process::{helper_path_in, helper_problem_in};
use ime_remote::platform::darwin::keys::accepts_native_report;
use ime_remote::platform::darwin::log_recovery::{
    is_remote_key_report, parse_log_line, LogAttributor, LogLine,
};
use ime_remote::platform::darwin::media_keys::{
    firmware_from, measured, rcd_disabled, MEASURED_FIRMWARE, MEASURED_MACOS,
};
use ime_remote::platform::darwin::profile::mentions_bluetooth_logging;
use ime_remote::platform::linux::access::{KEYS_COMMAND, KEYS_RULE};
use ime_remote::platform::linux::bluez::{address_from_dbus_path, characteristic_interface_name};
use ime_remote::platform::linux::devices::{identity_from, HID_ID};
use ime_remote::platform::linux::hidraw::{take_reports, REPORT_BYTES};
use ime_remote::platform::win32::access::{dword_from_reg_query, etw_settings_ok, ETW_COMMAND};
use ime_remote::platform::win32::binding_store::AddressBindings;
use ime_remote::platform::win32::devices::remotes_from_candidates;
use ime_remote::platform::win32::helper_process::{
    parse_windows_candidate_lines, windows_remote_helper_path_in, windows_remote_helper_problem,
    WindowsCandidate,
};
use ime_remote::platform::win32::keys::{choose_key_args, report_for_decoder};

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "ime-remote-platform-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

async fn wait_for<T, F>(mut check: F, label: &str) -> T
where
    F: FnMut() -> Option<T>,
{
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(value) = check() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {label}"))
}

#[test]
fn linux_dbus_path_extracts_address() {
    assert_eq!(
        address_from_dbus_path("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"),
        Some("AA:BB:CC:DD:EE:FF".to_string())
    );
    assert_eq!(
        address_from_dbus_path("/org/bluez/hci0/dev_aa_bb_cc_dd_ee_ff/service0010/char0020"),
        Some("AA:BB:CC:DD:EE:FF".to_string())
    );
    assert_eq!(
        address_from_dbus_path("/org/bluez/hci0/dev_AA_BB_CC_DD_EE/service0010"),
        None
    );
    assert_eq!(address_from_dbus_path("/org/bluez/hci0"), None);
    assert_eq!(address_from_dbus_path(""), None);
    assert_eq!(address_from_dbus_path("/dev_GG_BB_CC_DD_EE_FF"), None);
    assert_eq!(
        address_from_dbus_path("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"),
        Some("AA:BB:CC:DD:EE:FF".to_string())
    );
    assert_eq!(
        characteristic_interface_name(),
        "org.bluez.GattCharacteristic1"
    );
}

#[test]
fn linux_hidraw_report_splitting_preserves_tail() {
    assert_eq!(REPORT_BYTES, 3);
    let (pending, reports) = take_reports(&[], &[1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(reports, vec![vec![1, 2, 3], vec![4, 5, 6]]);
    assert_eq!(pending, vec![7]);
    let (pending, reports) = take_reports(&pending, &[8, 9]);
    assert_eq!(reports, vec![vec![7, 8, 9]]);
    assert!(pending.is_empty());
    let (pending, reports) = take_reports(&[], &[1, 2]);
    assert!(reports.is_empty());
    assert_eq!(pending, vec![1, 2]);
}

#[test]
fn linux_sysfs_identity_accepts_only_this_model() {
    let normal =
        "HID_ID=0005:000018D1:00009450\nHID_UNIQ=aa-bb-cc-dd-ee-ff\nHID_NAME=Chromecast Remote\n";
    let device = identity_from("hidraw0", normal).expect("device");
    assert_eq!(device.address, "AA:BB:CC:DD:EE:FF");
    assert_eq!(device.name, "Chromecast Remote");
    assert_eq!(device.path, "/dev/hidraw0");
    let placeholder =
        "HID_ID=0005:00000000:00000000\nHID_UNIQ=aabbccddeeff\nHID_NAME=Chromecast Remote\n";
    assert!(identity_from("hidraw1", placeholder).is_some());
    let stranger =
        "HID_ID=0005:00000000:00000000\nHID_UNIQ=aabbccddeeff\nHID_NAME=Other Keyboard\n";
    assert!(identity_from("hidraw2", stranger).is_none());
    let other_model =
        "HID_ID=0005:00001234:00005678\nHID_UNIQ=aabbccddeeff\nHID_NAME=Chromecast Remote\n";
    assert!(identity_from("hidraw3", other_model).is_none());
    assert!(identity_from("hidraw4", "HID_UNIQ=bad\n").is_none());
    assert_eq!(HID_ID, "0005:000018D1:00009450");
    assert!(KEYS_RULE.contains("18d1") && KEYS_RULE.contains("TAG+=\"uaccess\""));
    assert!(KEYS_COMMAND.contains("70-g9n9n-remote.rules"));
    assert!(UINPUT_UDEV_COMMAND.contains("99-dsh-speech-ime-remote.rules"));
}

#[test]
fn linux_action_tables_and_codes() {
    for code in [
        "F13",
        "F24",
        "Numpad0",
        "NumpadEnter",
        "Insert",
        "PrintScreen",
        "Pause",
        "ContextMenu",
    ] {
        assert!(LINUX_KEY_CODES.contains_key(code), "missing {code}");
    }
    assert_eq!(parse_linux_codes("Ctrl+Alt+Space"), Some(vec![29, 56, 57]));
    let chord = parse_chord("Shift+Tab").expect("chord");
    assert_eq!(linux_key_codes(&chord).expect("codes"), vec![42, 15]);
    assert!(parse_chord("PrintScreen").is_none());
    assert!(!LINUX_X11_KEYSYMS.contains_key("MediaPlayPause"));
    assert_eq!(LINUX_X11_KEYSYMS.get("F13"), Some(&65482));
}

#[test]
fn windows_report_decoder_and_candidate_filtering() {
    assert_eq!(
        report_for_decoder(&[0x05, 0, 0, 0, 0, 0, 0, 0]),
        vec![0x01, 0x05, 0x00]
    );
    assert_eq!(
        report_for_decoder(&[0x05, 0, 0, 0, 0, 0, 0, 1]),
        vec![0x05, 0, 0, 0, 0, 0, 0, 1]
    );
    assert_eq!(report_for_decoder(&[0x05]), vec![0x01, 0x05, 0x00]);
    assert_eq!(report_for_decoder(&[0x05, 0x06]), vec![0x01, 0x05, 0x06]);
    assert_eq!(
        report_for_decoder(&[0x05, 0x06, 0x07]),
        vec![0x05, 0x06, 0x07]
    );

    let text = [
        "not json",
        "{\"event\":\"candidate\",\"address\":\"aa-bb-cc-dd-ee-ff\",\"path\":\"p1\",\"name\":\"Chromecast Remote\",\"usagePage\":12,\"usage\":1,\"inputLength\":3}",
        "{\"event\":\"other\"}",
        "{\"event\":\"candidate\",\"address\":\"aabbccddeeff\"}",
    ]
    .join("\n");
    let candidates = parse_windows_candidate_lines(&text);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].address, "aa-bb-cc-dd-ee-ff");
    let candidate = |address: &str, page: f64, usage: f64, length: f64| WindowsCandidate {
        address: address.to_string(),
        path: format!("path-{address}"),
        name: String::new(),
        usage_page: page,
        usage,
        input_length: length,
    };
    let remotes = remotes_from_candidates(&[
        candidate("aa-bb-cc-dd-ee-ff", 12.0, 1.0, 3.0),
        candidate("AABBCCDDEEFF", 12.0, 1.0, 3.0),
        candidate("11-22-33-44-55-66", 1.0, 1.0, 3.0),
        candidate("22-33-44-55-66-77", 12.0, 1.0, 0.0),
        candidate("bad", 12.0, 1.0, 3.0),
    ]);
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].address, "AA:BB:CC:DD:EE:FF");
    assert_eq!(remotes[0].name, "Chromecast Remote");
    assert_eq!(remotes[0].path, "path-aa-bb-cc-dd-ee-ff");
}

#[test]
fn windows_etw_registry_parsing() {
    let query = "HKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Services\\BthPort\\Parameters\n    EtwLogSensitiveData    REG_DWORD    0x1\n    MaxEtwBytes    REG_DWORD    0x400\n    EtwDropLargeEvents    REG_DWORD    0x0\n";
    assert_eq!(dword_from_reg_query(query, "EtwLogSensitiveData"), Some(1));
    assert_eq!(dword_from_reg_query(query, "MaxEtwBytes"), Some(1024));
    assert_eq!(dword_from_reg_query(query, "EtwDropLargeEvents"), Some(0));
    assert_eq!(dword_from_reg_query(query, "Missing"), None);
    assert!(etw_settings_ok(query));
    assert!(!etw_settings_ok("EtwLogSensitiveData REG_DWORD 0x0"));
    assert!(!etw_settings_ok(
        "EtwLogSensitiveData REG_DWORD 0x1\nMaxEtwBytes REG_DWORD 0x3ff\nEtwDropLargeEvents REG_DWORD 0x0"
    ));
    assert!(ETW_COMMAND.contains("EtwLogSensitiveData"));
}

#[test]
fn windows_key_args_and_helper_resolution() {
    assert_eq!(
        choose_key_args(Some("26.2/A0"), "AA:BB:CC:DD:EE:FF", Some(5)),
        Ok(vec![
            "AA:BB:CC:DD:EE:FF".to_string(),
            "etw".to_string(),
            "5".to_string()
        ])
    );
    assert!(choose_key_args(Some("26.2"), "AA:BB:CC:DD:EE:FF", None).is_err());
    assert_eq!(
        choose_key_args(Some("26.5"), "AA:BB:CC:DD:EE:FF", None),
        Ok(vec!["AA:BB:CC:DD:EE:FF".to_string(), "hid".to_string()])
    );
    assert!(choose_key_args(None, "AA:BB:CC:DD:EE:FF", None).is_err());

    let temp = TempDir::new("winhelper");
    let helper = temp.path.join("native").join("g9n9n-helper.exe");
    std::fs::create_dir_all(helper.parent().expect("parent")).expect("mkdir");
    std::fs::write(&helper, b"fake").expect("write helper");
    let env = HashMap::new();
    assert_eq!(
        windows_remote_helper_path_in(&env, Some(&temp.path)),
        Some(helper.clone())
    );
    let missing_override = HashMap::from([(
        "DSH_SPEECH_REMOTE_HELPER".to_string(),
        "/definitely/missing/helper.exe".to_string(),
    )]);
    assert_eq!(
        windows_remote_helper_path_in(&missing_override, Some(&temp.path)),
        None
    );
    assert!(windows_remote_helper_problem(&missing_override)
        .unwrap_or_default()
        .contains("DSH_SPEECH_REMOTE_HELPER"));
    let env_override = HashMap::from([(
        "G9N9N_HELPER_PATH".to_string(),
        helper.to_string_lossy().to_string(),
    )]);
    assert_eq!(
        windows_remote_helper_path_in(&env_override, Some(&temp.path)),
        Some(helper)
    );
}

#[tokio::test]
async fn windows_binding_store_generations_and_timeouts() {
    let bindings = Arc::new(AddressBindings::new());
    let first = bindings.begin("AA:BB:CC:DD:EE:FF");
    let waiting = {
        let bindings = bindings.clone();
        tokio::spawn(async move { bindings.wait("AA:BB:CC:DD:EE:FF", 500).await })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    bindings.publish("AA:BB:CC:DD:EE:FF", 42, first);
    assert_eq!(waiting.await.expect("join"), Some(42));
    let second = bindings.begin("AA:BB:CC:DD:EE:FF");
    bindings.publish("AA:BB:CC:DD:EE:FF", 99, first);
    assert_eq!(bindings.wait("AA:BB:CC:DD:EE:FF", 20).await, None);
    bindings.publish("AA:BB:CC:DD:EE:FF", 7, second);
    assert_eq!(bindings.wait("AA:BB:CC:DD:EE:FF", 20).await, Some(7));
    bindings.forget("AA:BB:CC:DD:EE:FF", second);
    assert_eq!(bindings.wait("AA:BB:CC:DD:EE:FF", 20).await, None);
}

#[test]
fn windows_action_codes_and_powershell_encoding() {
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode(b"Man"), "TWFu");
    let chord = parse_chord("Ctrl+Shift+Space").expect("chord");
    assert_eq!(
        windows_virtual_key_codes(&chord).expect("codes"),
        vec![0xa2, 0xa0, 0x20]
    );
    for code in [
        "F13",
        "F24",
        "Numpad0",
        "NumpadEnter",
        "Insert",
        "PrintScreen",
        "Pause",
        "ContextMenu",
    ] {
        assert!(WINDOWS_VK_CODES.contains_key(code), "missing {code}");
    }
    let args = powershell_launch_args("https://example.com/a&b|c'd");
    assert!(args.contains(&"-EncodedCommand".to_string()));
    assert!(!args.iter().any(|arg| arg.contains("cmd.exe")));
    assert!(!args.iter().any(|arg| arg.contains("/c start")));
    let encoded = args.last().expect("encoded command");
    assert!(!encoded.is_empty());
    assert!(!encoded.contains("&"));
}

#[test]
fn darwin_log_parsing_and_attribution() {
    let dispatch_line = json!({
        "subsystem": "com.apple.bluetooth",
        "eventMessage": "Dispatching notification for device \"12345678-1234-1234-1234-1234567890AB\"",
        "timestamp": "2026-12-04T10:00:00.000Z"
    })
    .to_string();
    let parsed = parse_log_line(&dispatch_line).expect("dispatch");
    match parsed {
        LogLine::Dispatch { peripheral, at } => {
            assert_eq!(peripheral, "12345678-1234-1234-1234-1234567890AB");
            assert!(at > 0.0);
        }
        other => panic!("unexpected {other:?}"),
    }
    let gatt_line = json!({
        "subsystem": "com.apple.bluetooth",
        "eventMessage": "Dispatching GATT indication for device ABCDEF01-1234-1234-1234-1234567890AB",
        "timestamp": "2026-12-04T10:00:00.000Z"
    })
    .to_string();
    assert!(matches!(
        parse_log_line(&gatt_line),
        Some(LogLine::Dispatch { .. })
    ));
    let report_line = json!({
        "subsystem": "com.apple.bluetooth",
        "eventMessage": "Updated input report for ID #1: {length = 2, bytes = 0x4100}",
        "timestamp": "2026-12-04T10:00:00.050Z"
    })
    .to_string();
    match parse_log_line(&report_line).expect("report") {
        LogLine::Report {
            report_id,
            bytes,
            at,
        } => {
            assert_eq!(report_id, 1);
            assert_eq!(bytes, vec![0x41, 0x00]);
            assert!(at > 0.0);
        }
        other => panic!("unexpected {other:?}"),
    }
    let redacted_line = json!({
        "subsystem": "com.apple.bluetooth",
        "eventMessage": "Updated input report for ID #2: <private>",
        "timestamp": "2026-12-04T10:00:00.060Z"
    })
    .to_string();
    assert!(matches!(
        parse_log_line(&redacted_line),
        Some(LogLine::Redacted { report_id: 2, .. })
    ));
    let truncated_line = json!({
        "subsystem": "com.apple.bluetooth",
        "eventMessage": "Updated input report for ID #1: {length = 4, bytes = 0x4100}",
        "timestamp": "2026-12-04T10:00:00.050Z"
    })
    .to_string();
    assert!(parse_log_line(&truncated_line).is_none());
    let wrong_subsystem = json!({
        "subsystem": "com.apple.other",
        "eventMessage": "Updated input report for ID #1: {length = 2, bytes = 0x4100}",
        "timestamp": "2026-12-04T10:00:00.050Z"
    })
    .to_string();
    assert!(parse_log_line(&wrong_subsystem).is_none());
    assert!(is_remote_key_report(1, &[0x05]));
    assert!(is_remote_key_report(1, &[0x05, 0x00]));
    assert!(!is_remote_key_report(1, &[0x05, 0x00, 0x00]));
    assert!(is_remote_key_report(2, &[0x41, 0x00]));
    assert!(!is_remote_key_report(2, &[0x41]));
    assert!(!is_remote_key_report(3, &[0x41, 0x00]));

    let mut attributor = LogAttributor::new();
    assert!(attributor
        .accept(LogLine::Dispatch {
            peripheral: "A".to_string(),
            at: 1_000.0
        })
        .is_none());
    let attributed = attributor
        .accept(LogLine::Report {
            report_id: 1,
            bytes: vec![0x41, 0x00],
            at: 1_050.0,
        })
        .expect("attributed");
    assert_eq!(attributed.peripheral, "A");
    assert_eq!(attributed.bytes, vec![0x41, 0x00]);
    assert!(attributor
        .accept(LogLine::Report {
            report_id: 1,
            bytes: vec![0x41, 0x00],
            at: 2_000.0,
        })
        .is_none());
    let mut ambiguous = LogAttributor::new();
    ambiguous.accept(LogLine::Dispatch {
        peripheral: "A".to_string(),
        at: 1_000.0,
    });
    ambiguous.accept(LogLine::Dispatch {
        peripheral: "B".to_string(),
        at: 1_010.0,
    });
    assert!(ambiguous
        .accept(LogLine::Report {
            report_id: 1,
            bytes: vec![0x41, 0x00],
            at: 1_020.0,
        })
        .is_none());
    let mut outside = LogAttributor::new();
    outside.accept(LogLine::Dispatch {
        peripheral: "A".to_string(),
        at: 1_000.0,
    });
    assert!(outside
        .accept(LogLine::Report {
            report_id: 1,
            bytes: vec![0x41, 0x00],
            at: 1_101.0,
        })
        .is_none());
}

#[test]
fn darwin_discovery_matches_only_verified_devices() {
    let ioreg = r#"
+-o IOHIDDevice@1
    "DeviceAddress" = "aa-bb-cc-dd-ee-ff"
    "VendorID" = 6353
    "ProductID" = 37968
    "kBTFirmwareRevisionKey" = "26.2"
    "Other" = 1
+-o IOHIDDevice@2
    "DeviceAddress" = "11-22-33-44-55-66"
    "VendorID" = 1
    "ProductID" = 2
"#;
    let nodes = hid_nodes_from(ioreg);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].address, "AA:BB:CC:DD:EE:FF");
    assert_eq!(nodes[0].vendor_id, 6353);
    assert_eq!(nodes[0].product_id, 37968);
    assert_eq!(nodes[0].firmware.as_deref(), Some("26.2"));
    let node = |address: &str, firmware: Option<&str>| HidNode {
        address: address.to_string(),
        vendor_id: 6353,
        product_id: 37968,
        firmware: firmware.map(str::to_string),
    };
    let normal = json!({
        "SPBluetoothDataType": [{
            "device_connected": [{
                "Chromecast Remote": {
                    "device_address": "aa-bb-cc-dd-ee-ff",
                    "device_vendorID": "0x18d1",
                    "device_productID": "0x9450"
                }
            }, {
                "Duplicate Remote": {
                    "device_address": "AA:BB:CC:DD:EE:FF",
                    "device_vendorID": "0x18d1",
                    "device_productID": "0x9450"
                }
            }]
        }]
    });
    let remotes = remotes_from(&normal, &[]);
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].address, "AA:BB:CC:DD:EE:FF");
    assert_eq!(remotes[0].name, "Chromecast Remote");
    assert_eq!(remotes[0].path, "AA:BB:CC:DD:EE:FF");
    assert!(!needs_hid(&normal));

    let missing_ids = json!({
        "SPBluetoothDataType": [{
            "device_connected": [{
                "Chromecast Remote": {
                    "device_address": "aa-bb-cc-dd-ee-ff"
                }
            }]
        }]
    });
    assert!(needs_hid(&missing_ids));
    assert!(
        remotes_from(&missing_ids, &[]).is_empty(),
        "offline discovery must not fall back without a verified HID node"
    );
    assert!(remotes_from(&missing_ids, &[node("AA:BB:CC:DD:EE:FF", Some("26.2"))]).len() == 1);
    assert!(remotes_from(&missing_ids, &[node("AA:BB:CC:DD:EE:FF", Some("99.9"))]).is_empty());
    assert!(remotes_from(&missing_ids, &[node("AA:BB:CC:DD:EE:FF", None)]).is_empty());
    let wrong_vendor = remotes_from(&missing_ids, &[node("AA:BB:CC:DD:EE:FF", Some("26.2"))]);
    assert_eq!(wrong_vendor[0].firmware.as_deref(), Some("26.2"));

    let found = remotes_from(&normal, &[]);
    let chosen = futures_lite_block_on(resolve_address(Some("aabbccddeeff"), Some(&found)));
    assert_eq!(chosen.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
    let missing = futures_lite_block_on(resolve_address(Some("11:22:33:44:55:66"), Some(&found)));
    assert_eq!(missing, None);
}

fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

#[test]
fn darwin_media_profile_and_helper_checks() {
    assert!(measured(Some(MEASURED_FIRMWARE), Some(MEASURED_MACOS)));
    assert!(!measured(Some("26.2"), Some(MEASURED_MACOS)));
    assert!(!measured(Some(MEASURED_FIRMWARE), Some("14.0")));
    assert!(rcd_disabled("\"com.apple.rcd\" => disabled"));
    assert!(!rcd_disabled("\"com.apple.rcd\" => enabled"));
    let report = json!({
        "SPBluetoothDataType": [{
            "device_connected": [{
                "Remote": {
                    "device_vendorID": "0x18d1",
                    "device_productID": "0x9450",
                    "device_firmwareVersion": "26.5"
                }
            }]
        }]
    });
    assert_eq!(firmware_from(&report).as_deref(), Some("26.5"));
    assert!(mentions_bluetooth_logging(
        "com.apple.bluetooth Enable-Private-Data = 1"
    ));
    assert!(!mentions_bluetooth_logging("Enable-Private-Data = 1"));
    assert!(!mentions_bluetooth_logging("com.apple.bluetooth"));

    let temp = TempDir::new("darwinhelper");
    let empty_env = HashMap::new();
    let missing = helper_problem_in(&empty_env, Some(&temp.path));
    assert!(missing.unwrap_or_default().contains("not built"));
    let helper = helper_path_in(&empty_env, Some(&temp.path));
    assert_eq!(
        helper,
        temp.path.join("build").join("darwin").join("g9n9n-helper")
    );
    std::fs::create_dir_all(helper.parent().expect("parent")).expect("mkdir");
    std::fs::write(&helper, b"#!/bin/sh\n").expect("write");
    let not_executable = helper_problem_in(&empty_env, Some(&temp.path));
    assert!(not_executable
        .unwrap_or_default()
        .contains("not executable"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(helper_problem_in(&empty_env, Some(&temp.path)).is_none());
    }
    let env = HashMap::from([(
        "DSH_SPEECH_IME_MACOS_HELPER".to_string(),
        helper.to_string_lossy().to_string(),
    )]);
    assert_eq!(macos_helper_path(&env), Some(helper));
    assert_eq!(macos_helper_path(&empty_env), None);
}

#[test]
fn darwin_key_filter_and_chord_mapping() {
    assert!(accepts_native_report(
        "AA:BB:CC:DD:EE:FF",
        "12345678-1234-1234-1234-1234567890AB",
        Some("aabbccddeeff"),
        Some("12345678-1234-1234-1234-1234567890ab")
    ));
    assert!(!accepts_native_report(
        "AA:BB:CC:DD:EE:FF",
        "12345678-1234-1234-1234-1234567890AB",
        Some("11:22:33:44:55:66"),
        Some("12345678-1234-1234-1234-1234567890AB")
    ));
    assert!(!accepts_native_report(
        "AA:BB:CC:DD:EE:FF",
        "12345678-1234-1234-1234-1234567890AB",
        Some("AA:BB:CC:DD:EE:FF"),
        None
    ));
    assert!(!accepts_native_report(
        "AA:BB:CC:DD:EE:FF",
        "12345678-1234-1234-1234-1234567890AB",
        Some("AA:BB:CC:DD:EE:FF"),
        Some("other")
    ));
    let chord = parse_chord("Ctrl+Shift+Space").expect("chord");
    assert_eq!(
        macos_key_mapping(&chord),
        Ok(MacOsKeyMapping::Key {
            key_code: 49,
            flags: 0x0002_0000 | 0x0004_0000
        })
    );
    let media = parse_chord("MediaPlayPause").expect("chord");
    assert_eq!(
        macos_key_mapping(&media),
        Ok(MacOsKeyMapping::Media {
            name: "MediaPlayPause".to_string()
        })
    );
    let modified_media = parse_chord("Ctrl+MediaPlayPause").expect("chord");
    assert!(macos_key_mapping(&modified_media).is_err());
    assert!(!MACOS_KEY_CODES.contains_key("AltLeft"));
    assert_eq!(MACOS_KEY_CODES.get("Insert"), Some(&114));
}

#[test]
fn link_line_protocol_keeps_partial_tails() {
    let parsed = parse_chunk("{\"event\":\"ready\"}\n{\"event\":\"fra");
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(parsed.messages[0].event, "ready");
    assert_eq!(parsed.rest, "{\"event\":\"fra");
    let parsed = parse_chunk("{\"event\":\"a\"}\nnot-json\n{\"event\":\"b\",\"handle\":3}\n");
    assert_eq!(parsed.messages.len(), 2);
    assert_eq!(parsed.messages[1].event, "b");
    assert_eq!(parsed.messages[1].handle, Some(3));
    assert!(parsed.rest.is_empty());
}

#[tokio::test]
async fn child_transport_handshake_message_and_stop() {
    let received = Arc::new(std::sync::Mutex::new(Vec::<HelperMessage>::new()));
    let target = received.clone();
    let script = "printf '{\"event\":\"ready\"}\\n'; while IFS= read -r line; do printf '{\"event\":\"log\",\"reason\":\"%s\"}\\n' \"$line\"; done";
    let transport = start_child_transport(ChildTransportOptions {
        command: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        label: "test helper".to_string(),
        ready_timeout_ms: 5_000,
        on_message: Some(Arc::new(move |message| lock(&target).push(message))),
        on_end: None,
        quit_command: Some("quit".to_string()),
    })
    .await
    .expect("child transport");
    assert!(transport.send("ping"));
    wait_for(
        || {
            lock(&received)
                .iter()
                .any(|message| message.reason.as_deref() == Some("ping"))
                .then_some(())
        },
        "child reply",
    )
    .await;
    transport.stop();
    let ended = tokio::time::timeout(Duration::from_secs(3), transport.ended()).await;
    assert!(ended.is_ok(), "child transport must end after stop");
}

#[test]
fn path_type_is_used() {
    let _ = Path::new(".");
}
