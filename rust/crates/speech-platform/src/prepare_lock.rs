//! Preparation locks: one download or compile per shared resource.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use speech_protocol::{CancellationToken, LockOwner};

use crate::lock::{
    acquire_file_lock, lock_owner_alive, read_lock_file, AcquireLockOptions, FileLock, LockError,
    StalePolicy, WaitCallback,
};
use crate::platform::PlatformProfile;

/// Errors from preparation lock operations.
#[derive(Debug, thiserror::Error)]
pub enum PrepareLockError {
    #[error("speech-multi invalid preparation lock name: {0}")]
    InvalidName(String),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Validate a lock-resource name so it cannot escape the lock directory.
pub fn check_prepare_lock_name(name: &str) -> Result<String, PrepareLockError> {
    let invalid = || PrepareLockError::InvalidName(name.to_string());
    if name.is_empty() || name.contains("..") {
        return Err(invalid());
    }
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return Err(invalid());
    };
    if !first.is_ascii_alphanumeric()
        || !characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
    {
        return Err(invalid());
    }
    Ok(name.to_string())
}

/// Directory holding preparation locks for one data root.
#[must_use]
pub fn prepare_lock_directory(data_root: &Path) -> PathBuf {
    data_root.join("locks")
}

/// Path of one preparation lock.
pub fn prepare_lock_path(data_root: &Path, name: &str) -> Result<PathBuf, PrepareLockError> {
    Ok(prepare_lock_directory(data_root).join(format!("{}.lock", check_prepare_lock_name(name)?)))
}

/// Options for acquiring a preparation lock.
#[derive(Clone, Default)]
pub struct PrepareLockOptions {
    /// Human-readable purpose shown to clients while waiting.
    pub purpose: Option<String>,
    /// Extra lock metadata such as the provider or archive being prepared.
    pub fields: BTreeMap<String, Value>,
    /// Abort waiting.
    pub cancellation: Option<CancellationToken>,
    /// Called repeatedly while another live preparer owns the lock.
    pub on_waiting: Option<PrepareWaitCallback>,
    /// Poll interval; mostly for tests.
    pub poll_ms: Option<u64>,
}

/// Callback invoked when another live preparer owns the lock.
pub type PrepareWaitCallback = Arc<dyn Fn(Option<&LockOwner>, &Path) + Send + Sync>;

/// Acquire a preparation lock, waiting while another live preparer holds it.
pub async fn acquire_prepare_lock(
    data_root: &Path,
    name: &str,
    options: PrepareLockOptions,
) -> Result<FileLock, PrepareLockError> {
    let path = prepare_lock_path(data_root, name)?;
    tokio::fs::create_dir_all(prepare_lock_directory(data_root)).await?;
    let on_wait = options.on_waiting.map(|callback| {
        let path = path.clone();
        let wrapper: WaitCallback = Arc::new(move |owner| callback(owner, &path));
        wrapper
    });
    let purpose = options.purpose.unwrap_or_else(|| name.to_string());
    let lock_options = AcquireLockOptions {
        purpose: Some(purpose),
        fields: options.fields,
        wait_ms: Some(u64::MAX),
        poll_ms: Some(options.poll_ms.unwrap_or(200)),
        stale: StalePolicy::Error,
        cancellation: options.cancellation,
        on_wait,
        ..AcquireLockOptions::default()
    };
    Ok(acquire_file_lock(&path, lock_options).await?)
}

/// One preparation lock, as reported to a client.
#[derive(Debug, Clone, PartialEq)]
pub struct PrepareLockView {
    pub name: String,
    pub path: PathBuf,
    pub owner: Option<LockOwner>,
    pub stale: bool,
    pub purpose: Option<String>,
}

/// List every preparation lock, including stale ones, sorted by name.
pub async fn list_prepare_locks(
    data_root: &Path,
) -> Result<Vec<PrepareLockView>, PrepareLockError> {
    let directory = prepare_lock_directory(data_root);
    let mut entries: Vec<String> = match tokio::fs::read_dir(&directory).await {
        Ok(mut reader) => {
            let mut names = Vec::new();
            while let Some(entry) = reader.next_entry().await? {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".lock") {
                    names.push(name);
                }
            }
            names
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    entries.sort();
    let platform = PlatformProfile::detect().id();
    let mut views = Vec::new();
    for file in entries {
        let name = file.strip_suffix(".lock").unwrap_or(&file).to_string();
        let path = directory.join(&file);
        let read = read_lock_file(&path).await;
        if read.missing {
            continue;
        }
        let owner = read.owner;
        let alive = owner
            .as_ref()
            .is_some_and(|entry| lock_owner_alive(entry, platform));
        let stale = owner.is_none() || read.invalid || !alive;
        let purpose = owner.as_ref().and_then(|entry| entry.purpose.clone());
        views.push(PrepareLockView {
            name,
            path,
            owner,
            stale,
            purpose,
        });
    }
    views.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(views)
}

/// Remove a preparation lock on the user's explicit instruction.
pub async fn clear_prepare_lock(data_root: &Path, name: &str) -> Result<bool, PrepareLockError> {
    let path = prepare_lock_path(data_root, name)?;
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
