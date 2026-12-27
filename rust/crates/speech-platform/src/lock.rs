//! Small cross-process lock files whose owner carries pid, host and a command marker.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use speech_protocol::state_file::random_hex;
use speech_protocol::{parse_lock_record, CancellationToken, LockOwner, LockRead, PlatformId};

use crate::platform::PlatformProfile;
use crate::process::{
    current_command_marker, current_hostname, process_alive, process_command_line,
};

/// Raised when a lock is held by someone else or is stale while stale is an error.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct LockHeldError {
    pub path: PathBuf,
    pub owner: Option<LockOwner>,
    pub stale: bool,
    pub message: String,
}

fn owner_pid_text(owner: Option<&LockOwner>) -> String {
    owner
        .map(|entry| entry.pid.to_string())
        .unwrap_or_else(|| String::from("unknown"))
}

impl LockHeldError {
    /// A lock held by a live owner.
    #[must_use]
    pub fn held(path: &Path, owner: Option<&LockOwner>) -> Self {
        Self {
            path: path.to_path_buf(),
            owner: owner.cloned(),
            stale: false,
            message: format!(
                "speech-multi lock {} is held by pid {}",
                path.display(),
                owner_pid_text(owner)
            ),
        }
    }

    /// A lock whose owner is gone.
    #[must_use]
    pub fn stale(path: &Path, owner: Option<&LockOwner>) -> Self {
        Self {
            path: path.to_path_buf(),
            owner: owner.cloned(),
            stale: true,
            message: format!(
                "speech-multi lock {} is stale (owner pid {})",
                path.display(),
                owner_pid_text(owner)
            ),
        }
    }

    /// A lock file that is unreadable or incomplete.
    #[must_use]
    pub fn unreadable(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            owner: None,
            stale: true,
            message: format!(
                "speech-multi lock {} is unreadable or incomplete",
                path.display()
            ),
        }
    }
}

/// Errors from lock acquisition and waiting.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error(transparent)]
    Held(Box<LockHeldError>),
    #[error("speech-multi lock wait cancelled")]
    Cancelled,
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<LockHeldError> for LockError {
    fn from(error: LockHeldError) -> Self {
        Self::Held(Box::new(error))
    }
}

/// Callback invoked when a live owner is observed while waiting.
pub type WaitCallback = Arc<dyn Fn(Option<&LockOwner>) + Send + Sync>;

/// What to do with a stale lock while acquiring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StalePolicy {
    #[default]
    Clear,
    Error,
}

/// Options for acquiring a lock.
#[derive(Clone, Default)]
pub struct AcquireLockOptions {
    /// Human-readable purpose stored in the lock file.
    pub purpose: Option<String>,
    /// Extra JSON-safe facts stored beside the owner.
    pub fields: BTreeMap<String, Value>,
    /// Total time to wait for a live owner; None makes a single attempt.
    pub wait_ms: Option<u64>,
    /// Poll interval while waiting.
    pub poll_ms: Option<u64>,
    /// Whether a stale lock is cleared or reported.
    pub stale: StalePolicy,
    /// Abort waiting.
    pub cancellation: Option<CancellationToken>,
    /// Called whenever a live owner is observed while waiting.
    pub on_wait: Option<WaitCallback>,
    /// Fixed token written into the lock (tests and deterministic callers).
    pub token: Option<String>,
    /// Fixed command marker written into the lock (tests).
    pub command_marker: Option<String>,
    /// Fixed pid recorded as owner (tests).
    pub pid: Option<u32>,
    /// Fixed start timestamp in milliseconds (tests).
    pub started_at: Option<u64>,
}

/// A lock this process owns.
#[derive(Clone)]
pub struct FileLock {
    pub path: PathBuf,
    pub owner: LockOwner,
    inner: Arc<FileLockInner>,
}

#[derive(Debug)]
struct FileLockInner {
    path: PathBuf,
    owner: LockOwner,
    handle: Mutex<Option<std::fs::File>>,
}

impl std::fmt::Debug for FileLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FileLock")
            .field("path", &self.path)
            .field("owner", &self.owner)
            .finish()
    }
}

impl PartialEq for FileLock {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.owner == other.owner
    }
}

impl FileLock {
    fn from_sidecar(path: &Path, owner: LockOwner, sidecar: std::fs::File) -> Self {
        Self {
            path: path.to_path_buf(),
            owner: owner.clone(),
            inner: Arc::new(FileLockInner {
                path: path.to_path_buf(),
                owner,
                handle: Mutex::new(Some(sidecar)),
            }),
        }
    }

    /// Lock file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Owner record written into the lock file.
    #[must_use]
    pub fn owner(&self) -> &LockOwner {
        &self.owner
    }

    /// Release the sidecar OS lock and remove the JSON file when it still names this token.
    pub async fn release(&self) {
        let Some(handle) = self.inner.handle.lock().ok().and_then(|mut guard| guard.take())
        else {
            return;
        };
        let current = read_lock_file(&self.path).await;
        if current.owner.as_ref().map(|entry| entry.token.as_str())
            == Some(self.owner.token.as_str())
        {
            let _ = tokio::fs::remove_file(&self.path).await;
        }
        drop(handle);
    }
}

impl Drop for FileLockInner {
    fn drop(&mut self) {
        let Some(handle) = self.handle.lock().ok().and_then(|mut guard| guard.take()) else {
            return;
        };
        if let Ok(text) = std::fs::read_to_string(&self.path) {
            let current = parse_lock_record(&text);
            if current.owner.as_ref().map(|entry| entry.token.as_str())
                == Some(self.owner.token.as_str())
            {
                let _ = std::fs::remove_file(&self.path);
            }
        }
        drop(handle);
    }
}

/// Read a lock file without modifying it.
pub async fn read_lock_file(path: &Path) -> LockRead {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => parse_lock_record(&text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => LockRead {
            missing: true,
            owner: None,
            invalid: false,
        },
        Err(_) => LockRead {
            missing: false,
            owner: None,
            invalid: true,
        },
    }
}

fn read_lock_file_sync(path: &Path) -> LockRead {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_lock_record(&text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => LockRead {
            missing: true,
            owner: None,
            invalid: false,
        },
        Err(_) => LockRead {
            missing: false,
            owner: None,
            invalid: true,
        },
    }
}

/// Whether an owner is still alive on this machine.
#[must_use]
pub fn lock_owner_alive(owner: &LockOwner, platform: PlatformId) -> bool {
    if owner.host != current_hostname() {
        return false;
    }
    if !process_alive(owner.pid) {
        return false;
    }
    if let Some(command) = &owner.command {
        if !command.is_empty() {
            let Some(line) = process_command_line(owner.pid, platform) else {
                return false;
            };
            if !line.contains(command.as_str()) {
                return false;
            }
        }
    }
    true
}

fn sidecar_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".oslock");
    PathBuf::from(name)
}

fn open_sidecar(path: &Path, create: bool) -> io::Result<Option<std::fs::File>> {
    let sidecar = sidecar_path(path);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    if create {
        options.create(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    match options.open(&sidecar) {
        Ok(file) => Ok(Some(file)),
        Err(error) if !create && error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[allow(unsafe_code)]
fn try_exclusive_lock(file: &std::fs::File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd as _;
        // SAFETY: flock operates on the valid descriptor owned by the lock handle.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error
            .raw_os_error()
            .is_some_and(|code| code == libc::EWOULDBLOCK || code == libc::EAGAIN)
        {
            return Ok(false);
        }
        Err(error)
    }
    #[cfg(windows)]
    {
        windows_lock::try_lock_exclusive(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Ok(true)
    }
}

#[cfg(windows)]
mod windows_lock {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle as _;

    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    const ERROR_LOCK_VIOLATION: i32 = 33;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut c_void,
    }

    extern "system" {
        fn LockFileEx(
            handle: *mut c_void,
            flags: u32,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
    }

    fn zeroed_overlapped() -> Overlapped {
        Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            event: std::ptr::null_mut(),
        }
    }

    #[allow(unsafe_code)]
    pub fn try_lock_exclusive(file: &std::fs::File) -> io::Result<bool> {
        let mut overlapped = zeroed_overlapped();
        // SAFETY: the handle is valid and overlapped outlives the call.
        let result = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if result != 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
            return Ok(false);
        }
        Err(error)
    }
}

/// Report whether the OS sidecar lock for `path` is currently held by a live process.
#[must_use]
pub fn is_file_lock_held(path: &Path) -> bool {
    let file = match open_sidecar(path, false) {
        Ok(Some(file)) => file,
        Ok(None) => return false,
        Err(_) => return true,
    };
    match try_exclusive_lock(&file) {
        Ok(true) => false,
        Ok(false) => true,
        Err(_) => true,
    }
}

async fn sleep_or_cancel(
    poll_ms: u64,
    cancellation: Option<&CancellationToken>,
) -> Result<(), LockError> {
    if let Some(token) = cancellation {
        if token.is_cancelled() {
            return Err(LockError::Cancelled);
        }
        tokio::select! {
            () = token.cancelled() => Err(LockError::Cancelled),
            () = tokio::time::sleep(Duration::from_millis(poll_ms)) => Ok(()),
        }
    } else {
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        Ok(())
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

fn build_lock_owner(options: &AcquireLockOptions) -> Result<LockOwner, LockError> {
    const RESERVED: [&str; 6] = ["pid", "host", "startedAt", "token", "command", "purpose"];
    let mut extra = BTreeMap::new();
    for (key, value) in &options.fields {
        if !RESERVED.contains(&key.as_str()) {
            extra.insert(key.clone(), value.clone());
        }
    }
    let token = match &options.token {
        Some(token) => token.clone(),
        None => random_hex(16)?,
    };
    Ok(LockOwner {
        pid: options.pid.unwrap_or_else(std::process::id),
        host: current_hostname(),
        started_at: options.started_at.unwrap_or_else(now_millis),
        token,
        command: options
            .command_marker
            .clone()
            .or_else(current_command_marker),
        purpose: options.purpose.clone(),
        extra,
    })
}

async fn create_lock_file_with_owner(path: &Path, owner: &LockOwner) -> io::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let text = serde_json::to_string(owner).map_err(io::Error::other)?;
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(path).await?;
    let write_result: io::Result<()> = async {
        file.write_all(text.as_bytes()).await?;
        file.flush().await?;
        Ok(())
    }
    .await;
    if let Err(error) = write_result {
        drop(file);
        let _ = tokio::fs::remove_file(path).await;
        return Err(error);
    }
    Ok(())
}

/// Remove a stale lock only when its owner token or command marker matches.
pub async fn reclaim_stale_lock(path: &Path, expected_token_or_marker: &str) -> io::Result<bool> {
    let Some(file) = open_sidecar(path, true)? else {
        return Ok(false);
    };
    if !try_exclusive_lock(&file)? {
        return Ok(false);
    }
    let current = read_lock_file_sync(path);
    let matches = current.owner.as_ref().is_some_and(|owner| {
        owner.token == expected_token_or_marker
            || owner.command.as_deref() == Some(expected_token_or_marker)
    });
    if !matches {
        return Ok(false);
    }
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Acquire a lock file, waiting for a live owner when asked.
pub async fn acquire_file_lock(
    path: &Path,
    options: AcquireLockOptions,
) -> Result<FileLock, LockError> {
    let poll_ms = options.poll_ms.unwrap_or(25).max(1);
    let started = Instant::now();
    let mut invalid_since: Option<Instant> = None;
    let platform = PlatformProfile::detect().id();
    loop {
        if options
            .cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(LockError::Cancelled);
        }
        let sidecar = match open_sidecar(path, true) {
            Ok(Some(file)) => file,
            Ok(None) => {
                return Err(LockError::Io(io::Error::other(
                    "sidecar lock file could not be opened",
                )))
            }
            Err(error) => return Err(LockError::Io(error)),
        };
        let acquired = try_exclusive_lock(&sidecar).map_err(LockError::Io)?;
        if !acquired {
            // A live local process holds the OS lock; metadata must never make it stale.
            let read = read_lock_file(path).await;
            let owner = read.owner;
            if let Some(callback) = &options.on_wait {
                callback(owner.as_ref());
            }
            let wait_over = match options.wait_ms {
                Some(limit) => started.elapsed() >= Duration::from_millis(limit),
                None => true,
            };
            if wait_over {
                return Err(LockHeldError::held(path, owner.as_ref()).into());
            }
            drop(sidecar);
            sleep_or_cancel(poll_ms, options.cancellation.as_ref()).await?;
            continue;
        }
        let read = read_lock_file(path).await;
        let empty = if read.invalid {
            match tokio::fs::read(path).await {
                Ok(bytes) => bytes.iter().all(|byte| byte.is_ascii_whitespace()),
                Err(_) => false,
            }
        } else {
            false
        };
        if read.missing || empty {
            let owner = build_lock_owner(&options)?;
            if !read.missing {
                let _ = tokio::fs::remove_file(path).await;
            }
            match create_lock_file_with_owner(path, &owner).await {
                Ok(()) => return Ok(FileLock::from_sidecar(path, owner, sidecar)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    drop(sidecar);
                    sleep_or_cancel(poll_ms, options.cancellation.as_ref()).await?;
                    continue;
                }
                Err(error) => return Err(LockError::Io(error)),
            }
        }
        if read.invalid || read.owner.is_none() {
            let now = Instant::now();
            let since = *invalid_since.get_or_insert(now);
            if now.duration_since(since) >= Duration::from_millis(1000) {
                if options.stale == StalePolicy::Error {
                    return Err(LockHeldError::unreadable(path).into());
                }
                let owner = build_lock_owner(&options)?;
                let _ = tokio::fs::remove_file(path).await;
                match create_lock_file_with_owner(path, &owner).await {
                    Ok(()) => return Ok(FileLock::from_sidecar(path, owner, sidecar)),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        invalid_since = None;
                        drop(sidecar);
                        sleep_or_cancel(poll_ms, options.cancellation.as_ref()).await?;
                        continue;
                    }
                    Err(error) => return Err(LockError::Io(error)),
                }
            }
            drop(sidecar);
            sleep_or_cancel(poll_ms, options.cancellation.as_ref()).await?;
            continue;
        }
        invalid_since = None;
        let Some(owner) = read.owner else {
            continue;
        };
        if lock_owner_alive(&owner, platform) {
            // A legacy holder without the sidecar lock still owns this path.
            drop(sidecar);
            if let Some(callback) = &options.on_wait {
                callback(Some(&owner));
            }
            let wait_over = match options.wait_ms {
                Some(limit) => started.elapsed() >= Duration::from_millis(limit),
                None => true,
            };
            if wait_over {
                return Err(LockHeldError::held(path, Some(&owner)).into());
            }
            sleep_or_cancel(poll_ms, options.cancellation.as_ref()).await?;
            continue;
        }
        if options.stale == StalePolicy::Error {
            return Err(LockHeldError::stale(path, Some(&owner)).into());
        }
        let new_owner = build_lock_owner(&options)?;
        let _ = tokio::fs::remove_file(path).await;
        match create_lock_file_with_owner(path, &new_owner).await {
            Ok(()) => return Ok(FileLock::from_sidecar(path, new_owner, sidecar)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                drop(sidecar);
                sleep_or_cancel(poll_ms, options.cancellation.as_ref()).await?;
                continue;
            }
            Err(error) => return Err(LockError::Io(error)),
        }
    }
}
