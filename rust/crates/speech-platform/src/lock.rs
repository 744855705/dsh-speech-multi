//! Small cross-process lock files whose owner carries pid, host and a command marker.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
#[derive(Debug, Clone, PartialEq)]
pub struct FileLock {
    pub path: PathBuf,
    pub owner: LockOwner,
}

impl FileLock {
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

    /// Release the lock only when the file still names this owner token.
    pub async fn release(&self) {
        let current = read_lock_file(&self.path).await;
        if current.owner.as_ref().map(|entry| entry.token.as_str())
            == Some(self.owner.token.as_str())
        {
            let _ = tokio::fs::remove_file(&self.path).await;
        }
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
            if let Some(line) = process_command_line(owner.pid, platform) {
                if !line.contains(command.as_str()) {
                    return false;
                }
            } else if !process_alive(owner.pid) {
                return false;
            }
        }
    }
    true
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

async fn create_new_lock_file(path: &Path) -> io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    options.open(path).await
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

fn reaper_directory(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".reap");
    PathBuf::from(name)
}

/// Remove a lock file only when it still matches what the caller observed.
async fn clear_stale_lock<F>(path: &Path, mut matches: F) -> io::Result<()>
where
    F: FnMut(&LockRead) -> bool,
{
    let reaper = reaper_directory(path);
    let deadline = Instant::now() + Duration::from_millis(5000);
    loop {
        match tokio::fs::create_dir(&reaper).await {
            Ok(()) => {
                let current = read_lock_file(path).await;
                if matches(&current) {
                    let _ = tokio::fs::remove_file(path).await;
                }
                let _ = tokio::fs::remove_dir(&reaper).await;
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let old = tokio::fs::metadata(&reaper)
                    .await
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_millis(5000));
                if old {
                    let _ = tokio::fs::remove_dir(&reaper).await;
                } else if Instant::now() >= deadline {
                    return Ok(());
                } else {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Remove a stale lock only when its owner token or command marker matches.
pub async fn reclaim_stale_lock(path: &Path, expected_token_or_marker: &str) -> io::Result<bool> {
    let mut removed = false;
    clear_stale_lock(path, |current| {
        let matches = current.owner.as_ref().is_some_and(|owner| {
            owner.token == expected_token_or_marker
                || owner.command.as_deref() == Some(expected_token_or_marker)
        });
        if matches {
            removed = true;
            true
        } else {
            false
        }
    })
    .await?;
    Ok(removed)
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
        match create_new_lock_file(path).await {
            Ok(mut file) => {
                let owner = build_lock_owner(&options)?;
                let text = serde_json::to_string(&owner)
                    .map_err(|error| LockError::Io(io::Error::other(error)))?;
                let write_result: io::Result<()> = async {
                    use tokio::io::AsyncWriteExt as _;
                    file.write_all(text.as_bytes()).await?;
                    file.flush().await?;
                    drop(file);
                    Ok(())
                }
                .await;
                if let Err(error) = write_result {
                    let _ = tokio::fs::remove_file(path).await;
                    return Err(LockError::Io(error));
                }
                return Ok(FileLock {
                    path: path.to_path_buf(),
                    owner,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(LockError::Io(error)),
        }

        let read = read_lock_file(path).await;
        if read.missing {
            continue;
        }
        if read.invalid || read.owner.is_none() {
            let now = Instant::now();
            let since = *invalid_since.get_or_insert(now);
            if now.duration_since(since) >= Duration::from_millis(1000) {
                if options.stale == StalePolicy::Error {
                    return Err(LockHeldError::unreadable(path).into());
                }
                clear_stale_lock(path, |current| current.invalid || current.missing).await?;
                invalid_since = None;
                continue;
            }
            sleep_or_cancel(poll_ms, options.cancellation.as_ref()).await?;
            continue;
        }
        invalid_since = None;
        let Some(owner) = read.owner else {
            continue;
        };
        if !lock_owner_alive(&owner, platform) {
            if options.stale == StalePolicy::Error {
                return Err(LockHeldError::stale(path, Some(&owner)).into());
            }
            let token = owner.token.clone();
            clear_stale_lock(path, |current| {
                current
                    .owner
                    .as_ref()
                    .is_some_and(|entry| entry.token == token)
            })
            .await?;
            continue;
        }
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
    }
}
