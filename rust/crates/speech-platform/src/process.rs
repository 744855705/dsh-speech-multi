//! Process identity and lifecycle helpers shared by locks and the platform profiles.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use speech_protocol::PlatformId;

/// One running process whose command line was observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub command_line: String,
}

/// The local host name written into lock files.
#[cfg(unix)]
#[allow(unsafe_code)]
#[must_use]
pub fn current_hostname() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: buffer is a writable array and gethostname writes at most its length bytes.
    let result =
        unsafe { libc::gethostname(buffer.as_mut_ptr().cast::<libc::c_char>(), buffer.len()) };
    if result == 0 {
        let end = buffer
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(buffer.len());
        return String::from_utf8_lossy(&buffer[..end]).into_owned();
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| String::from("localhost"))
}

/// The local host name written into lock files.
#[cfg(not(unix))]
#[must_use]
pub fn current_hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| String::from("localhost"))
}

/// Whether a pid is alive on this host.
#[cfg(unix)]
#[allow(unsafe_code)]
#[must_use]
pub fn process_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only performs the existence/permission check and delivers nothing.
    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
#[cfg(windows)]
const ERROR_ACCESS_DENIED: u32 = 5;

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_api {
    use std::ffi::c_void;

    extern "system" {
        pub fn OpenProcess(
            desired_access: u32,
            inherit_handle: i32,
            process_id: u32,
        ) -> *mut c_void;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
    }
}

/// Whether a pid is alive on this host.
#[cfg(windows)]
#[allow(unsafe_code)]
#[must_use]
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: OpenProcess only asks the kernel for a query handle and CloseHandle frees it.
    unsafe {
        let handle = windows_api::OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return windows_api::GetLastError() == ERROR_ACCESS_DENIED;
        }
        windows_api::CloseHandle(handle);
        true
    }
}

/// Whether a pid is alive on this host.
#[cfg(not(any(unix, windows)))]
#[must_use]
pub fn process_alive(pid: u32) -> bool {
    pid > 0
}

/// A marker from the current executable name, used to detect a recycled pid.
#[must_use]
pub fn current_command_marker() -> Option<String> {
    if let Ok(current) = std::env::current_exe() {
        if let Some(name) = current.file_name() {
            return Some(name.to_string_lossy().into_owned());
        }
    }
    let first = std::env::args_os().next()?;
    Path::new(&first)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// Run a command and return its standard output, or None on failure.
#[must_use]
pub fn probe(
    command: &str,
    args: &[String],
    environment: Option<&BTreeMap<String, String>>,
) -> Option<String> {
    let mut process = std::process::Command::new(command);
    process.args(args);
    process.stdin(std::process::Stdio::null());
    process.stderr(std::process::Stdio::null());
    if let Some(environment) = environment {
        process.envs(environment);
    }
    let output = process.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(windows)]
fn powershell_cim(
    environment: Option<&BTreeMap<String, String>>,
    arguments: &[String],
) -> Option<String> {
    let mut command = vec![String::from("-NoProfile"), String::from("-NonInteractive")];
    command.extend(arguments.iter().cloned());
    probe("powershell.exe", &command, environment)
}

/// Read the command line of a live process by pid.
#[must_use]
pub fn process_command_line(pid: u32, platform: PlatformId) -> Option<String> {
    if pid == 0 {
        return None;
    }
    if matches!(platform, PlatformId::Linux | PlatformId::Android) {
        let path = format!("/proc/{pid}/cmdline");
        if let Ok(bytes) = std::fs::read(path) {
            let text: String = bytes
                .iter()
                .map(|byte| if *byte == 0 { ' ' } else { char::from(*byte) })
                .collect();
            let trimmed = text.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    if platform == PlatformId::Windows {
        #[cfg(windows)]
        {
            let query = format!(
                "Get-CimInstance Win32_Process -Filter \"ProcessId = {pid}\" | Select-Object -ExpandProperty CommandLine"
            );
            let stdout = powershell_cim(None, &[String::from("-Command"), query])?;
            let trimmed = stdout.trim().to_string();
            return if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        #[cfg(not(windows))]
        {
            let stdout = probe(
                "ps",
                &[
                    String::from("-p"),
                    pid.to_string(),
                    String::from("-o"),
                    String::from("command="),
                ],
                None,
            )?;
            let trimmed = stdout.trim().to_string();
            return if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
    }
    let stdout = probe(
        "ps",
        &[
            String::from("-p"),
            pid.to_string(),
            String::from("-o"),
            String::from("command="),
        ],
        None,
    )?;
    let trimmed = stdout.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// List processes whose command line contains the given name.
#[must_use]
pub fn list_processes(name: &str, platform: PlatformId) -> Vec<ProcessEntry> {
    if platform == PlatformId::Windows {
        #[cfg(windows)]
        {
            let exe_name = if name.to_ascii_lowercase().ends_with(".exe") {
                name.to_string()
            } else {
                format!("{name}.exe")
            };
            let escaped = exe_name.replace('\'', "''");
            let query = format!(
                "Get-CimInstance Win32_Process | Where-Object {{ $_.Name -eq '{escaped}' }} | Select-Object ProcessId,CommandLine | ConvertTo-Json -Compress"
            );
            let Some(stdout) = powershell_cim(None, &[String::from("-Command"), query]) else {
                return Vec::new();
            };
            let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&stdout) else {
                return Vec::new();
            };
            let entries = match parsed {
                serde_json::Value::Array(items) => items,
                other => vec![other],
            };
            let mut found = Vec::new();
            for entry in entries {
                let pid = entry.get("ProcessId").and_then(serde_json::Value::as_u64);
                let command_line = entry.get("CommandLine").and_then(serde_json::Value::as_str);
                if let (Some(pid), Some(command_line)) = (pid, command_line) {
                    if let Ok(pid) = u32::try_from(pid) {
                        found.push(ProcessEntry {
                            pid,
                            command_line: command_line.to_string(),
                        });
                    }
                }
            }
            return found;
        }
        #[cfg(not(windows))]
        {
            return Vec::new();
        }
    }
    let Some(stdout) = probe(
        "ps",
        &[String::from("-eo"), String::from("pid=,command=")],
        None,
    ) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim_start();
        let Some((pid_text, rest)) =
            trimmed.split_once(|character: char| character.is_whitespace())
        else {
            continue;
        };
        let Ok(pid) = pid_text.parse::<u32>() else {
            continue;
        };
        if !rest.contains(name) {
            continue;
        }
        found.push(ProcessEntry {
            pid,
            command_line: rest.trim().to_string(),
        });
    }
    found
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn send_signal(pid: u32, signal: i32) {
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: kill only delivers the requested signal to the given pid.
        unsafe {
            libc::kill(pid, signal);
        }
    }
}

/// Stop a process, politely first and forcefully if it will not go.
pub async fn terminate_tree(pid: u32, grace_ms: u64) -> bool {
    if !process_alive(pid) {
        return true;
    }
    #[cfg(windows)]
    {
        let _ = probe("taskkill", &[String::from("/PID"), pid.to_string()], None);
    }
    #[cfg(unix)]
    {
        send_signal(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_millis(grace_ms);
    while Instant::now() < deadline {
        if !process_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    #[cfg(windows)]
    {
        let _ = probe(
            "taskkill",
            &[
                String::from("/PID"),
                pid.to_string(),
                String::from("/T"),
                String::from("/F"),
            ],
            None,
        );
    }
    #[cfg(unix)]
    {
        send_signal(pid, libc::SIGKILL);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    !process_alive(pid)
}
