//! What Windows needs before its keys can be read.

use crate::access_flow::presence_of;
use crate::actions::Environment;
use crate::platform::win32::devices::discover;
use crate::platform::win32::helper_process::{
    read_windows_firmware, windows_remote_helper_problem,
};
use crate::platform::{needs, AccessState, AccessStatus, AccessStep};

/// The one-time elevated command the settings page offers for copying.
pub const ETW_COMMAND: &str = "$ErrorActionPreference = 'Stop'\n$p = 'HKLM:\\SYSTEM\\CurrentControlSet\\Services\\BthPort\\Parameters'\nSet-ItemProperty -Path $p -Name EtwLogSensitiveData -Value 1 -Type DWord\nSet-ItemProperty -Path $p -Name MaxEtwBytes -Value 1024 -Type DWord\nSet-ItemProperty -Path $p -Name EtwDropLargeEvents -Value 0 -Type DWord\nGet-PnpDevice -Class Bluetooth -PresentOnly | Where-Object { $_.InstanceId -match '^(USB|PCI)' } | ForEach-Object { pnputil.exe /restart-device \"$($_.InstanceId)\" }";

/// Read one DWORD value from `reg query` output.
pub fn dword_from_reg_query(text: &str, name: &str) -> Option<u64> {
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }
        if !tokens[0].eq_ignore_ascii_case(name) || !tokens[1].eq_ignore_ascii_case("REG_DWORD") {
            continue;
        }
        let value = tokens[2].trim();
        let hex = value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))?;
        return u64::from_str_radix(hex, 16).ok();
    }
    None
}

/// Whether the three measured ETW values hold.
pub fn etw_settings_ok(text: &str) -> bool {
    dword_from_reg_query(text, "EtwLogSensitiveData") == Some(1)
        && dword_from_reg_query(text, "MaxEtwBytes").unwrap_or(0) >= 1024
        && dword_from_reg_query(text, "EtwDropLargeEvents") == Some(0)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn read_etw_dword(name: &str) -> Option<u32> {
    use std::ffi::c_void;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            key: *mut c_void,
            sub_key: *const u16,
            options: u32,
            desired_access: u32,
            result: *mut *mut c_void,
        ) -> i32;
        fn RegQueryValueExW(
            key: *mut c_void,
            value_name: *const u16,
            reserved: *mut u32,
            value_type: *mut u32,
            data: *mut u8,
            data_size: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: *mut c_void) -> i32;
    }

    const KEY_QUERY_VALUE: u32 = 0x0001;
    const REG_DWORD: u32 = 4;

    let wide = |text: &str| -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    };
    let sub_key = wide("SYSTEM\\CurrentControlSet\\Services\\BthPort\\Parameters");
    let value_name = wide(name);
    // SAFETY: all strings are null-terminated and the registry handle is closed before returning.
    unsafe {
        let hkey_local_machine = 0x8000_0002usize as *mut c_void;
        let mut key: *mut c_void = std::ptr::null_mut();
        if RegOpenKeyExW(
            hkey_local_machine,
            sub_key.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        ) != 0
        {
            return None;
        }
        let mut value_type = 0u32;
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegQueryValueExW(
            key,
            value_name.as_ptr(),
            std::ptr::null_mut(),
            &mut value_type,
            (&mut data as *mut u32).cast::<u8>(),
            &mut size,
        );
        RegCloseKey(key);
        if status == 0 && value_type == REG_DWORD && size == 4 {
            Some(data)
        } else {
            None
        }
    }
}

/// Ask the registry whether BthPort will include the HID payload in ETW.
#[cfg(windows)]
pub async fn etw_configured() -> bool {
    read_etw_dword("EtwLogSensitiveData") == Some(1)
        && read_etw_dword("MaxEtwBytes").unwrap_or(0) >= 1024
        && read_etw_dword("EtwDropLargeEvents") == Some(0)
}

/// Ask the registry whether BthPort will include the HID payload in ETW.
#[cfg(not(windows))]
pub async fn etw_configured() -> bool {
    false
}

/// Report the permission state the settings page renders.
pub async fn probe_access(address: Option<&str>, environment: &Environment) -> AccessState {
    if let Some(problem) = windows_remote_helper_problem(environment) {
        return needs(
            problem,
            vec![AccessStep {
                label: "Run the Windows package build (or set DSH_SPEECH_REMOTE_HELPER), then press “Check again”.".to_string(),
                command: None,
                file: None,
            }],
        );
    }
    let remotes = discover(environment).await;
    let presence = presence_of(&remotes, address);
    let remote = match presence {
        crate::access_flow::Presence::Chosen { remote } => remote,
        other => {
            return match other {
                crate::access_flow::Presence::None { state }
                | crate::access_flow::Presence::Missing { state }
                | crate::access_flow::Presence::Ambiguous { state } => state,
                crate::access_flow::Presence::Chosen { .. } => AccessState {
                    state: AccessStatus::Unknown,
                    detail: None,
                    steps: None,
                },
            };
        }
    };
    let firmware = read_windows_firmware(&remote.address, environment).await;
    if let Some(firmware) = firmware {
        if !firmware.starts_with("26.2") {
            return crate::platform::ready();
        }
    }
    if !etw_configured().await {
        return needs(
            "Windows withholds the 26.2/A0 remote’s key reports from HID user mode. Enable BthPort ETW once to read them.",
            vec![AccessStep {
                label: "Run this once in an elevated PowerShell (it enables the BthPort ETW payload and restarts the Bluetooth adapter; restart Windows if asked), then press “Check again”.".to_string(),
                command: Some(ETW_COMMAND.to_string()),
                file: None,
            }],
        );
    }
    crate::platform::ready()
}
