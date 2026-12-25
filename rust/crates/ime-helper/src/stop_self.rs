//! Graceful self-stop for `dsh-speech-ime-helper stop-self --app-dir <dir>`.
//!
//! The control pipe shutdown request is sent by the CLI; this module only terminates residual
//! processes whose executable lives under the install directory, matching the full image path
//! prefix and never an image name.
#![allow(unsafe_code)]

use std::path::Path;

/// Normalize an install root for prefix comparison.
#[must_use]
pub fn normalize_root(root: &str) -> String {
    let mut value = root.to_string();
    if cfg!(windows) {
        value = value.replace('/', "\\");
    }
    while value.ends_with('\\') || value.ends_with('/') {
        if value.len() <= 1 {
            break;
        }
        value.pop();
    }
    value
}

/// Whether a process image path lives strictly inside the install root.
#[must_use]
pub fn is_inside_root(path: &str, root: &str) -> bool {
    if root.is_empty() || path.len() <= root.len() {
        return false;
    }
    if root == "/" || root == "\\" {
        return false;
    }
    #[cfg(windows)]
    {
        let prefix = path.get(..root.len()).unwrap_or("");
        if !prefix.eq_ignore_ascii_case(root) {
            return false;
        }
        path.as_bytes().get(root.len()) == Some(&b'\\')
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/')
    }
}

/// Terminate every process whose executable lives under `app_dir`; Ok when clean.
pub fn terminate_processes_under(app_dir: &Path) -> Result<(), String> {
    let root = normalize_root(&app_dir.to_string_lossy());
    if root.is_empty() {
        return Err(String::from("the application directory is empty"));
    }
    #[cfg(windows)]
    {
        windows_cleanup(&root)
    }
    #[cfg(all(unix, target_os = "linux"))]
    {
        unix_cleanup(&root)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = root;
        Ok(())
    }
}

#[cfg(all(unix, target_os = "linux"))]
#[allow(unsafe_code)]
fn send_signal(pid: u32, signal: i32) {
    unsafe {
        libc::kill(pid as i32, signal);
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn process_alive(pid: u32) -> bool {
    #[allow(unsafe_code)]
    let result = unsafe { libc::kill(pid as i32, 0) };
    result == 0
}

#[cfg(all(unix, target_os = "linux"))]
fn wait_dead(pid: u32, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if !process_alive(pid) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    !process_alive(pid)
}

#[cfg(all(unix, target_os = "linux"))]
fn unix_cleanup(root: &str) -> Result<(), String> {
    let own = std::process::id();
    for _pass in 0..40 {
        let mut victims = Vec::new();
        let entries = std::fs::read_dir("/proc")
            .map_err(|error| format!("cannot scan processes: {error}"))?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(text) = name.to_str() else {
                continue;
            };
            let Ok(pid) = text.parse::<u32>() else {
                continue;
            };
            if pid <= 4 || pid == own {
                continue;
            }
            let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
                continue;
            };
            let exe_text = exe.to_string_lossy().into_owned();
            let exe_text = exe_text.strip_suffix(" (deleted)").unwrap_or(&exe_text);
            if is_inside_root(exe_text, root) {
                victims.push(pid);
            }
        }
        if victims.is_empty() {
            return Ok(());
        }
        for pid in victims {
            if process_alive(pid) {
                send_signal(pid, libc::SIGTERM);
                if !wait_dead(pid, 2_000) {
                    send_signal(pid, libc::SIGKILL);
                    wait_dead(pid, 1_000);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    Err(String::from(
        "processes under the application directory are still running",
    ))
}

#[cfg(windows)]
fn windows_cleanup(root: &str) -> Result<(), String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, Sleep, TerminateProcess,
        WaitForSingleObject, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    let self_pid = unsafe { GetCurrentProcessId() };
    for _pass in 0..40 {
        let mut victims: Vec<u32> = Vec::new();
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
            .map_err(|error| format!("cannot snapshot processes: {error}"))?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut has_entry = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
        while has_entry {
            let pid = entry.th32ProcessID;
            if pid > 4 && pid != self_pid {
                if let Ok(process) =
                    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                {
                    let mut buffer = vec![0u16; 32_768];
                    let mut size = buffer.len() as u32;
                    let ok = unsafe {
                        QueryFullProcessImageNameW(
                            process,
                            PROCESS_NAME_WIN32,
                            PWSTR(buffer.as_mut_ptr()),
                            &mut size,
                        )
                    }
                    .is_ok();
                    let _ = unsafe { CloseHandle(process) };
                    if ok {
                        let image = String::from_utf16_lossy(&buffer[..size as usize]);
                        if is_inside_root(&image, root) {
                            victims.push(pid);
                        }
                    }
                }
            }
            has_entry = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
        }
        let _ = unsafe { CloseHandle(snapshot) };
        if victims.is_empty() {
            return Ok(());
        }
        for pid in victims {
            let access = PROCESS_ACCESS_RIGHTS(PROCESS_TERMINATE.0 | 0x0010_0000);
            if let Ok(process) = unsafe { OpenProcess(access, false, pid) } {
                let _ = unsafe { TerminateProcess(process, 1) };
                let _ = unsafe { WaitForSingleObject(process, 2_000) };
                let _ = unsafe { CloseHandle(process) };
            }
        }
        unsafe { Sleep(150) };
    }
    Err(String::from(
        "processes under the application directory are still running",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_full_image_paths_under_the_root() {
        assert!(is_inside_root(
            "/opt/dsh-speech-ime/helper",
            "/opt/dsh-speech-ime"
        ));
        assert!(!is_inside_root(
            "/opt/dsh-speech-ime-other/helper",
            "/opt/dsh-speech-ime"
        ));
        assert!(!is_inside_root(
            "/opt/dsh-speech-ime",
            "/opt/dsh-speech-ime"
        ));
        assert!(!is_inside_root("/usr/bin/node", "/opt/dsh-speech-ime"));
        assert_eq!(
            normalize_root("/opt/dsh-speech-ime///"),
            "/opt/dsh-speech-ime"
        );
        assert!(!is_inside_root("/anything", ""));
    }
}
