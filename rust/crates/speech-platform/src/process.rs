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

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Build one standard-library command that never opens a console window on Windows.
#[must_use]
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        let mut command = command;
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        command
    }
}

/// Build one Tokio command that never opens a console window on Windows.
#[must_use]
pub fn hidden_tokio_command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let command = tokio::process::Command::new(program);
    #[cfg(windows)]
    {
        let mut command = command;
        use std::os::windows::process::CommandExt as _;
        command.as_std_mut().creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        command
    }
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
fn process_is_zombie(pid: u32) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(end) = stat.rfind(')') else {
            return false;
        };
        let mut fields = stat[end + 1..].split_whitespace();
        fields.next().is_some_and(|state| state.starts_with('Z'))
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        let args = [
            String::from("-p"),
            pid.to_string(),
            String::from("-o"),
            String::from("stat="),
        ];
        let Some(stdout) = probe("ps", &args, None) else {
            return false;
        };
        stdout.trim_start().starts_with('Z')
    }
}

/// Whether a pid is alive on this host.
#[cfg(unix)]
#[allow(unsafe_code)]
#[must_use]
pub fn process_alive(pid: u32) -> bool {
    let Ok(pid_value) = i32::try_from(pid) else {
        return false;
    };
    if pid_value <= 0 {
        return false;
    }
    // SAFETY: signal 0 only performs the existence/permission check and delivers nothing.
    let result = unsafe { libc::kill(pid_value, 0) };
    if result == 0 {
        return !process_is_zombie(pid);
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
#[cfg(windows)]
const ERROR_ACCESS_DENIED: u32 = 5;
#[cfg(windows)]
const STILL_ACTIVE: u32 = 259;

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_api {
    use std::ffi::c_void;

    pub const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    pub const PROCESS_TERMINATE: u32 = 0x0001;
    pub const SYNCHRONIZE: u32 = 0x0010_0000;
    pub const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    pub const PROCESS_COMMAND_LINE_INFORMATION_CLASS: u32 = 60;

    #[repr(C)]
    pub struct ProcessEntry32W {
        pub dw_size: u32,
        pub cnt_usage: u32,
        pub th32_process_id: u32,
        pub th32_default_heap_id: usize,
        pub th32_module_id: u32,
        pub cnt_threads: u32,
        pub th32_parent_process_id: u32,
        pub pc_pri_class_base: i32,
        pub dw_flags: u32,
        pub sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct UnicodeString {
        pub length: u16,
        pub maximum_length: u16,
        pub buffer: *mut u16,
    }

    #[link(name = "ntdll")]
    extern "system" {
        pub fn NtQueryInformationProcess(
            process: *mut c_void,
            info_class: u32,
            info: *mut c_void,
            info_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    extern "system" {
        pub fn OpenProcess(
            desired_access: u32,
            inherit_handle: i32,
            process_id: u32,
        ) -> *mut c_void;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
        pub fn GetExitCodeProcess(handle: *mut c_void, exit_code: *mut u32) -> i32;
        pub fn TerminateProcess(handle: *mut c_void, exit_code: u32) -> i32;
        pub fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> *mut c_void;
        pub fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        pub fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        pub fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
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
        let mut exit_code = 0u32;
        let queried = windows_api::GetExitCodeProcess(handle, &mut exit_code) != 0;
        windows_api::CloseHandle(handle);
        queried && exit_code == STILL_ACTIVE
    }
}

/// Whether a pid is alive on this host.
#[cfg(not(any(unix, windows)))]
#[must_use]
pub fn process_alive(pid: u32) -> bool {
    pid > 0
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_command_line(pid: u32) -> Option<String> {
    // SAFETY: the process handle is local and closed on every path; the text is copied out.
    unsafe {
        let handle = windows_api::OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let result = read_windows_command_line(handle);
        windows_api::CloseHandle(handle);
        result
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn read_windows_command_line(handle: *mut std::ffi::c_void) -> Option<String> {
    // SAFETY: the kernel sizes the buffer and fills it within the length passed here.
    unsafe {
        let mut size = 0u32;
        let status = windows_api::NtQueryInformationProcess(
            handle,
            windows_api::PROCESS_COMMAND_LINE_INFORMATION_CLASS,
            std::ptr::null_mut(),
            0,
            &mut size,
        );
        if status != windows_api::STATUS_INFO_LENGTH_MISMATCH || size == 0 {
            return None;
        }
        // UNICODE_STRING.Buffer is a pointer, so the buffer must be pointer-aligned.
        let mut buffer: Vec<u64> = vec![0u64; (size as usize).div_ceil(8)];
        let status = windows_api::NtQueryInformationProcess(
            handle,
            windows_api::PROCESS_COMMAND_LINE_INFORMATION_CLASS,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        );
        if status < 0 {
            return None;
        }
        let unicode = *buffer.as_ptr().cast::<windows_api::UnicodeString>();
        if unicode.buffer.is_null() || unicode.length == 0 {
            return None;
        }
        let length = usize::from(unicode.length) / 2;
        let slice = std::slice::from_raw_parts(unicode.buffer, length);
        let trimmed = String::from_utf16_lossy(slice).trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_snapshot() -> Option<Vec<windows_api::ProcessEntry32W>> {
    // SAFETY: the snapshot handle is closed before returning and each entry is overwritten.
    unsafe {
        let snapshot = windows_api::CreateToolhelp32Snapshot(windows_api::TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() {
            return None;
        }
        let mut entries = Vec::new();
        let mut entry: windows_api::ProcessEntry32W = std::mem::zeroed();
        entry.dw_size = std::mem::size_of::<windows_api::ProcessEntry32W>() as u32;
        let mut more = windows_api::Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            entries.push(entry);
            entry = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<windows_api::ProcessEntry32W>() as u32;
            more = windows_api::Process32NextW(snapshot, &mut entry) != 0;
        }
        windows_api::CloseHandle(snapshot);
        Some(entries)
    }
}

#[cfg(windows)]
fn windows_entry_name(entry: &windows_api::ProcessEntry32W) -> String {
    let end = entry
        .sz_exe_file
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(entry.sz_exe_file.len());
    String::from_utf16_lossy(&entry.sz_exe_file[..end])
}

#[cfg(windows)]
fn windows_descendants(root: u32) -> Vec<u32> {
    let Some(entries) = windows_snapshot() else {
        return Vec::new();
    };
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    for entry in entries {
        children
            .entry(entry.th32_parent_process_id)
            .or_default()
            .push(entry.th32_process_id);
    }
    let mut descendants = Vec::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(root);
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        if let Some(list) = children.get(&parent) {
            for child in list {
                if seen.insert(*child) {
                    descendants.push(*child);
                    frontier.push(*child);
                }
            }
        }
    }
    descendants
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_terminate(pid: u32) -> bool {
    // SAFETY: the process handle is closed on every path and only TerminateProcess is used.
    unsafe {
        let handle = windows_api::OpenProcess(
            windows_api::PROCESS_TERMINATE | windows_api::SYNCHRONIZE,
            0,
            pid,
        );
        if handle.is_null() {
            return !process_alive(pid);
        }
        let terminated = windows_api::TerminateProcess(handle, 1) != 0;
        windows_api::WaitForSingleObject(handle, 200);
        windows_api::CloseHandle(handle);
        terminated || !process_alive(pid)
    }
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
    let mut process = hidden_command(command);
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
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // /proc is authoritative on Linux; avoiding a ps fallback keeps dead or zombie
            // pids from spawning extra processes while a lock is held.
            return None;
        }
    }
    if platform == PlatformId::Windows {
        #[cfg(windows)]
        {
            return windows_command_line(pid);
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
            let wanted = if name.to_ascii_lowercase().ends_with(".exe") {
                name.to_string()
            } else {
                format!("{name}.exe")
            };
            let Some(entries) = windows_snapshot() else {
                return Vec::new();
            };
            let mut found = Vec::new();
            for entry in entries {
                if !windows_entry_name(&entry).eq_ignore_ascii_case(&wanted) {
                    continue;
                }
                let pid = entry.th32_process_id;
                if let Some(command_line) = windows_command_line(pid) {
                    found.push(ProcessEntry { pid, command_line });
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

#[cfg(unix)]
#[allow(unsafe_code)]
fn process_group_of(pid: u32) -> Option<u32> {
    let pid = i32::try_from(pid).ok()?;
    // SAFETY: getpgid only queries the process group of the given pid.
    let group = unsafe { libc::getpgid(pid) };
    u32::try_from(group).ok()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_children_map() -> std::collections::HashMap<u32, Vec<u32>> {
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return children;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(end) = stat.rfind(')') else {
            continue;
        };
        let mut fields = stat[end + 1..].split_whitespace();
        let _state = fields.next();
        let Some(ppid) = fields
            .next()
            .and_then(|text| text.parse::<u32>().ok())
        else {
            continue;
        };
        children.entry(ppid).or_default().push(pid);
    }
    children
}

#[cfg(unix)]
fn collect_descendants(pid: u32) -> Vec<u32> {
    let mut descendants = Vec::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(pid);
    let mut frontier = vec![pid];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let children = linux_children_map();
        while let Some(parent) = frontier.pop() {
            if let Some(list) = children.get(&parent) {
                for child in list {
                    if seen.insert(*child) {
                        descendants.push(*child);
                        frontier.push(*child);
                    }
                }
            }
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        while let Some(parent) = frontier.pop() {
            let args = [String::from("-P"), parent.to_string()];
            let Some(stdout) = probe("pgrep", &args, None) else {
                continue;
            };
            for line in stdout.lines() {
                let Ok(child) = line.trim().parse::<u32>() else {
                    continue;
                };
                if seen.insert(child) {
                    descendants.push(child);
                    frontier.push(child);
                }
            }
        }
    }
    descendants
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn signal_tree(root: u32, descendants: &[u32], signal: i32, include_group: bool) {
    if include_group {
        if let Ok(group) = i32::try_from(root) {
            // SAFETY: killpg delivers the signal only to the process group led by root.
            unsafe {
                libc::killpg(group, signal);
            }
        }
    }
    for pid in descendants.iter().rev() {
        send_signal(*pid, signal);
    }
    send_signal(root, signal);
}

#[cfg(unix)]
fn tree_alive(root: u32, descendants: &[u32]) -> bool {
    process_alive(root) || descendants.iter().any(|pid| process_alive(*pid))
}

/// Stop a process, politely first and forcefully if it will not go.
pub async fn terminate_tree(pid: u32, grace_ms: u64) -> bool {
    #[cfg(unix)]
    {
        let descendants = collect_descendants(pid);
        if descendants.is_empty() && !process_alive(pid) {
            return true;
        }
        let group_leader = process_group_of(pid) == Some(pid);
        signal_tree(pid, &descendants, libc::SIGTERM, group_leader);
        let deadline = Instant::now() + Duration::from_millis(grace_ms);
        loop {
            if !tree_alive(pid, &descendants) {
                return true;
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        signal_tree(pid, &descendants, libc::SIGKILL, group_leader);
        let kill_deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if !tree_alive(pid, &descendants) {
                return true;
            }
            if Instant::now() >= kill_deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    #[cfg(windows)]
    {
        if !process_alive(pid) {
            return true;
        }
        let descendants = windows_descendants(pid);
        let all_gone = |root: u32, descendants: &[u32]| -> bool {
            !process_alive(root) && descendants.iter().all(|child| !process_alive(*child))
        };
        for child in descendants.iter().rev() {
            let _ = windows_terminate(*child);
        }
        let _ = windows_terminate(pid);
        let deadline = Instant::now() + Duration::from_millis(grace_ms);
        while Instant::now() < deadline {
            if all_gone(pid, &descendants) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for child in descendants.iter().rev() {
            let _ = windows_terminate(*child);
        }
        let _ = windows_terminate(pid);
        let kill_deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if all_gone(pid, &descendants) {
                return true;
            }
            if Instant::now() >= kill_deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        if !process_alive(pid) {
            return true;
        }
        let deadline = Instant::now() + Duration::from_millis(grace_ms);
        while Instant::now() < deadline {
            if !process_alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        !process_alive(pid)
    }
}

/// Keeps a Windows Job Object alive so the child process dies with its parent.
#[derive(Debug)]
pub struct ParentDeathGuard {
    #[cfg(windows)]
    handle: *mut std::ffi::c_void,
}

#[cfg(windows)]
#[allow(unsafe_code)]
unsafe impl Send for ParentDeathGuard {}

#[cfg(windows)]
#[allow(unsafe_code)]
unsafe impl Sync for ParentDeathGuard {}

#[allow(unsafe_code)]
impl Drop for ParentDeathGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            if !self.handle.is_null() {
                // SAFETY: the handle is owned by this guard and closed exactly once.
                unsafe {
                    windows_api::CloseHandle(self.handle);
                }
            }
        }
    }
}

#[cfg(windows)]
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
#[cfg(windows)]
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;

#[cfg(windows)]
#[repr(C)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[cfg(windows)]
#[repr(C)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[cfg(windows)]
#[repr(C)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod job_api {
    use std::ffi::c_void;

    extern "system" {
        pub fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        pub fn SetInformationJobObject(
            job: *mut c_void,
            info_class: u32,
            info: *const c_void,
            info_length: u32,
        ) -> i32;
        pub fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }
}

/// Give a child command its own process group and tie its life to the parent where supported.
#[allow(unsafe_code)]
pub fn configure_child_for_parent_death(command: &mut tokio::process::Command) {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: getpid is always safe to call.
        let parent_pid = unsafe { libc::getpid() };
        // SAFETY: the pre-exec closure only performs async-signal-safe syscalls.
        unsafe {
            command.pre_exec(move || {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // SAFETY: the pre-exec closure only performs async-signal-safe syscalls.
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

/// Attach a spawned child to a kill-on-close Windows Job Object.
#[allow(unsafe_code)]
pub fn attach_child_to_parent_death(
    child: &tokio::process::Child,
) -> Option<ParentDeathGuard> {
    #[cfg(windows)]
    {
        let process_handle = child.raw_handle()?;
        // SAFETY: every handle created here is closed on the error paths and owned by the guard.
        unsafe {
            let job = job_api::CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JobObjectExtendedLimitInformation = std::mem::zeroed();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let info_length = std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32;
            let configured = job_api::SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast(),
                info_length,
            );
            if configured == 0 {
                windows_api::CloseHandle(job);
                return None;
            }
            if job_api::AssignProcessToJobObject(job, process_handle) == 0 {
                windows_api::CloseHandle(job);
                return None;
            }
            Some(ParentDeathGuard { handle: job })
        }
    }
    #[cfg(not(windows))]
    {
        let _ = child;
        None
    }
}

/// Maximum time to wait for a child process to exit after its tree has been terminated.
pub const CHILD_EXIT_WAIT_MS: u64 = 2_000;

/// Wait for a terminated child to exit, returning an error when the exit wait exceeds `exit_wait_ms`.
pub async fn wait_for_exit<W, T>(
    wait: W,
    terminate: T,
    exit_wait_ms: u64,
    label: &str,
) -> Result<(), String>
where
    W: std::future::Future<Output = ()>,
    T: std::future::Future<Output = bool>,
{
    tokio::pin!(wait);
    tokio::pin!(terminate);
    let exited = tokio::select! {
        () = &mut wait => true,
        _ = &mut terminate => false,
    };
    if exited {
        return Ok(());
    }
    match tokio::time::timeout(Duration::from_millis(exit_wait_ms), &mut wait).await {
        Ok(()) => Ok(()),
        Err(_) => Err(format!(
            "{label} did not exit within {exit_wait_ms} ms after termination"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future;
    use std::time::Instant;

    #[tokio::test]
    async fn terminate_child_wait_is_bounded() {
        let started = Instant::now();
        let never = future::pending::<()>();
        let terminate = async { true };
        let result = wait_for_exit(never, terminate, CHILD_EXIT_WAIT_MS, "test child").await;
        assert!(result.is_err(), "a child that never exits must time out");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "exit wait must be bounded"
        );
    }
}
