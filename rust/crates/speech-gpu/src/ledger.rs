//! Cross-process VRAM reservations and the resident-server ledger.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use speech_platform::{
    acquire_file_lock, current_hostname, current_platform_id, is_file_lock_held, lock_owner_alive,
    process_alive, read_lock_file, AcquireLockOptions, PlatformId, PlatformProfile, StalePolicy,
};
use speech_protocol::state_file::{random_hex, write_json_atomic};
use speech_protocol::{engine_endpoint, parse_server_records, ServerRecord};

/// One provider's held GPU memory bound to one server instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VramEntry {
    pub id: String,
    pub provider_id: String,
    pub bytes: u64,
    pub pid: u32,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LedgerFile {
    version: u32,
    entries: Vec<VramEntry>,
}

/// Raised when a provider's measured footprint does not fit beside live reservations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsufficientVram {
    pub provider_id: String,
    pub needed_bytes: u64,
    pub available_bytes: i64,
    pub holders: Vec<VramEntry>,
}

impl fmt::Display for InsufficientVram {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let who = if self.holders.is_empty() {
            String::from("no other resident provider")
        } else {
            self.holders
                .iter()
                .map(|entry| {
                    format!(
                        "{} (pid {}, {:.1} GB)",
                        entry.provider_id,
                        entry.pid,
                        entry.bytes as f64 / 1e9
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        write!(
            formatter,
            "speech-multi insufficient GPU memory for {}: needs {:.1} GB, {:.1} GB available; held by {who}",
            self.provider_id,
            self.needed_bytes as f64 / 1e9,
            self.available_bytes.max(0) as f64 / 1e9
        )
    }
}

impl std::error::Error for InsufficientVram {}

/// Errors from VRAM ledger operations.
#[derive(Debug, thiserror::Error)]
pub enum VramError {
    #[error("{0}")]
    Insufficient(#[from] InsufficientVram),
    #[error("speech-multi GPU ledger lock failed: {0}")]
    Lock(String),
    #[error("speech-multi GPU ledger: {0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl VramError {
    /// Wire error code understood by clients.
    #[must_use]
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Insufficient(_) => Some("insufficient-vram"),
            _ => None,
        }
    }
}

/// One reservation plus its exact release handle.
#[derive(Debug, Clone)]
pub struct Reservation {
    pub entry: VramEntry,
    pub reused: bool,
}

/// Read-only admission pre-check result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecheckResult {
    pub fits: bool,
    pub needed_bytes: u64,
    pub available_bytes: i64,
    pub holders: Vec<VramEntry>,
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

/// Absolute path of the reservation ledger.
#[must_use]
pub fn vram_ledger_path(data_root: &Path) -> PathBuf {
    data_root.join("gpu").join("vram-ledger.json")
}

fn vram_lock_path(data_root: &Path) -> PathBuf {
    data_root.join("gpu").join("vram-ledger.lock")
}

async fn lock_path(path: &Path, purpose: &str) -> Result<speech_platform::FileLock, VramError> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    acquire_file_lock(
        path,
        AcquireLockOptions {
            purpose: Some(purpose.to_string()),
            wait_ms: Some(15_000),
            poll_ms: Some(20),
            stale: StalePolicy::Clear,
            ..AcquireLockOptions::default()
        },
    )
    .await
    .map_err(|error| VramError::Lock(error.to_string()))
}

async fn read_entries(data_root: &Path) -> Vec<VramEntry> {
    let Ok(text) = tokio::fs::read_to_string(vram_ledger_path(data_root)).await else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<LedgerFile>(&text) else {
        return Vec::new();
    };
    if file.version != 1 {
        return Vec::new();
    }
    file.entries
        .into_iter()
        .filter(|entry| {
            !entry.id.is_empty()
                && !entry.provider_id.is_empty()
                && entry.bytes > 0
                && entry.pid > 0
        })
        .collect()
}

fn live_entries(entries: Vec<VramEntry>) -> Vec<VramEntry> {
    entries
        .into_iter()
        .filter(|entry| process_alive(entry.pid))
        .collect()
}

async fn write_entries(data_root: &Path, entries: &[VramEntry]) -> Result<(), VramError> {
    let file = LedgerFile {
        version: 1,
        entries: entries.to_vec(),
    };
    let mut text = serde_json::to_string_pretty(&file)
        .map_err(|error| VramError::Invalid(error.to_string()))?;
    text.push('\n');
    let path = vram_ledger_path(data_root);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let temporary = path.with_file_name(format!(
        ".vram-ledger-{}.{}.tmp",
        std::process::id(),
        random_hex(4)?
    ));
    tokio::fs::write(&temporary, text).await?;
    if let Err(error) = tokio::fs::rename(&temporary, &path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error.into());
    }
    Ok(())
}

/// Read the currently live reservations.
pub async fn read_vram_reservations(data_root: &Path) -> Vec<VramEntry> {
    live_entries(read_entries(data_root).await)
}

/// Reserve GPU memory for one provider server instance.
pub async fn reserve_vram(
    data_root: &Path,
    provider_id: &str,
    bytes: u64,
    capacity_bytes: u64,
    instance_id: &str,
) -> Result<Reservation, VramError> {
    if bytes == 0 || capacity_bytes == 0 {
        return Err(VramError::Invalid(String::from(
            "GPU reservation bytes and capacity must be positive",
        )));
    }
    let lock = lock_path(&vram_lock_path(data_root), "gpu-vram-ledger").await?;
    let result = async {
        let entries = live_entries(read_entries(data_root).await);
        let pid = std::process::id();
        if let Some(existing) = entries.iter().find(|entry| {
            entry.provider_id == provider_id
                && entry.pid == pid
                && entry.instance_id.as_deref() == Some(instance_id)
        }) {
            let pruned: Vec<VramEntry> = entries
                .iter()
                .filter(|entry| entry.pid != 0)
                .cloned()
                .collect();
            if pruned.iter().any(|entry| entry.id == existing.id) {
                write_entries(data_root, &pruned).await?;
            }
            return Ok(Reservation {
                entry: existing.clone(),
                reused: true,
            });
        }
        let others: Vec<VramEntry> = entries
            .into_iter()
            .filter(|entry| !(entry.provider_id == provider_id && entry.pid == pid))
            .collect();
        let used: u64 = others.iter().map(|entry| entry.bytes).sum();
        let available = i64::try_from(capacity_bytes).unwrap_or(i64::MAX)
            - i64::try_from(used).unwrap_or(i64::MAX);
        if i64::try_from(bytes).unwrap_or(i64::MAX) > available {
            return Err(VramError::Insufficient(InsufficientVram {
                provider_id: provider_id.to_string(),
                needed_bytes: bytes,
                available_bytes: available,
                holders: others,
            }));
        }
        let entry = VramEntry {
            id: format!("vram-{}", random_hex(12)?),
            provider_id: provider_id.to_string(),
            bytes,
            pid,
            started_at: now_millis(),
            instance_id: Some(instance_id.to_string()),
        };
        let mut next = others;
        next.push(entry.clone());
        write_entries(data_root, &next).await?;
        Ok(Reservation {
            entry,
            reused: false,
        })
    }
    .await;
    lock.release().await;
    result
}

/// Drop any reservation owned by one provider/process.
pub async fn release_provider_vram(data_root: &Path, provider_id: &str, pid: Option<u32>) {
    let Ok(lock) = lock_path(&vram_lock_path(data_root), "gpu-vram-ledger").await else {
        return;
    };
    let result = async {
        let entries = read_entries(data_root).await;
        let own_pid = pid.unwrap_or_else(std::process::id);
        let kept: Vec<VramEntry> = entries
            .into_iter()
            .filter(|entry| !(entry.provider_id == provider_id && entry.pid == own_pid))
            .collect();
        write_entries(data_root, &live_entries(kept)).await
    }
    .await;
    let _ = result;
    lock.release().await;
}

/// Release exactly one reservation by id.
pub async fn release_vram_id(data_root: &Path, id: &str) {
    let Ok(lock) = lock_path(&vram_lock_path(data_root), "gpu-vram-ledger").await else {
        return;
    };
    let result = async {
        let entries = read_entries(data_root).await;
        let kept: Vec<VramEntry> = entries.into_iter().filter(|entry| entry.id != id).collect();
        write_entries(data_root, &live_entries(kept)).await
    }
    .await;
    let _ = result;
    lock.release().await;
}

/// Read-only admission pre-check.
pub async fn precheck_vram(
    data_root: &Path,
    provider_id: &str,
    needed_bytes: u64,
    capacity_bytes: u64,
) -> PrecheckResult {
    precheck_vram_for_pid(data_root, provider_id, None, needed_bytes, capacity_bytes).await
}

/// Read-only admission pre-check for one caller engine pid.
pub async fn precheck_vram_for_pid(
    data_root: &Path,
    provider_id: &str,
    caller_pid: Option<u32>,
    needed_bytes: u64,
    capacity_bytes: u64,
) -> PrecheckResult {
    let entries = read_vram_reservations(data_root).await;
    let holders: Vec<VramEntry> = entries
        .into_iter()
        .filter(|entry| match caller_pid {
            Some(pid) => !(entry.provider_id == provider_id && entry.pid == pid),
            None => entry.provider_id != provider_id,
        })
        .collect();
    let used: u64 = holders.iter().map(|entry| entry.bytes).sum();
    let available =
        i64::try_from(capacity_bytes).unwrap_or(i64::MAX) - i64::try_from(used).unwrap_or(i64::MAX);
    PrecheckResult {
        fits: i64::try_from(needed_bytes).unwrap_or(i64::MAX) <= available,
        needed_bytes,
        available_bytes: available,
        holders,
    }
}

/// Read one provider's live reservation.
pub async fn vram_reservation_of(data_root: &Path, provider_id: &str) -> Option<VramEntry> {
    read_vram_reservations(data_root)
        .await
        .into_iter()
        .find(|entry| entry.provider_id == provider_id)
}

fn servers_path(data_root: &Path) -> PathBuf {
    data_root.join("gpu").join("servers.json")
}

fn owner_host_matches(owner_host: Option<&str>) -> bool {
    owner_host.is_none_or(|host| host == current_hostname())
}

fn foreign_owner_alive(owner_pid: Option<u32>, owner_host: Option<&str>) -> bool {
    let Some(pid) = owner_pid else {
        return false;
    };
    pid != std::process::id() && process_alive(pid) && owner_host_matches(owner_host)
}

async fn provider_lock_held_by_other_engine(
    data_root: &Path,
    provider_id: &str,
    platform_id: PlatformId,
) -> bool {
    let endpoint = engine_endpoint(data_root, provider_id, platform_id);
    let os_held = is_file_lock_held(&endpoint.lock_path);
    match read_lock_file(&endpoint.lock_path).await.owner {
        Some(owner) if owner.pid == std::process::id() => false,
        Some(owner) if os_held || lock_owner_alive(&owner, platform_id) => true,
        Some(_) => false,
        None => os_held,
    }
}

async fn record_held_by_live_engine(
    record: &ServerRecord,
    data_root: &Path,
    provider_id: &str,
    platform_id: PlatformId,
) -> bool {
    if foreign_owner_alive(record.owner_pid, record.owner_host.as_deref()) {
        return true;
    }
    // A hostname can drift on macOS while the owner and its kernel lock remain alive. Whenever
    // liveness is uncertain, the provider's OS lock is authoritative: without it we cannot prove
    // that this server is an orphan, so preserve it rather than risk killing a live peer's model.
    provider_lock_held_by_other_engine(data_root, provider_id, platform_id).await
}

/// Read the resident-server ledger tolerantly.
pub async fn read_servers(data_root: &Path) -> Vec<ServerRecord> {
    let Ok(text) = tokio::fs::read_to_string(servers_path(data_root)).await else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    parse_server_records(&value)
}

/// Replace one provider's records in the shared server ledger.
pub async fn update_provider_servers(
    data_root: &Path,
    provider_id: &str,
    servers: &[ServerRecord],
) -> Result<(), String> {
    let lock_path_buf = data_root.join("gpu").join("servers.json.lock");
    let lock = lock_path(&lock_path_buf, "gpu-server-ledger")
        .await
        .map_err(|error| error.to_string())?;
    let result = async {
        let current = read_servers(data_root).await;
        let platform_id = current_platform_id();
        let mut next: Vec<ServerRecord> = Vec::new();
        for entry in current {
            let own = entry.provider_id == provider_id
                || entry.provider_id == format!("{provider_id}-warmup");
            if !own || record_held_by_live_engine(&entry, data_root, provider_id, platform_id).await
            {
                next.push(entry);
            }
        }
        next.extend_from_slice(servers);
        let value = serde_json::json!({ "servers": next });
        write_json_atomic(&servers_path(data_root), &value)
            .await
            .map_err(|error| error.to_string())?;
        Ok::<(), String>(())
    }
    .await;
    lock.release().await;
    result
}

/// Whether a recorded process still looks like one of our runtime servers.
#[must_use]
pub fn looks_like_our_server(
    record: &ServerRecord,
    data_root: &Path,
    platform: &PlatformProfile,
) -> bool {
    let Some(line) = platform.command_line(record.pid) else {
        return false;
    };
    let gpu_root = data_root.join("gpu").to_string_lossy().into_owned();
    if line.contains("llama-server")
        && (line.contains(&gpu_root) || (line.contains("--mmproj") && line.contains("--no-webui")))
    {
        return true;
    }
    if !line.contains("crispasr") || !line.contains("--server") {
        return false;
    }
    if record.provider_id.starts_with("multi-mimo-") {
        line.contains("--backend mimo-asr")
    } else {
        record.provider_id.starts_with("multi-xasr-") && line.contains("--backend xasr")
    }
}

/// Stop leftover runtime processes for one provider.
pub async fn cleanup_orphans_for_provider(
    data_root: &Path,
    provider_id: &str,
    platform: &PlatformProfile,
) -> Vec<u32> {
    let records = read_servers(data_root).await;
    let own: Vec<ServerRecord> = records
        .into_iter()
        .filter(|record| {
            record.provider_id == provider_id
                || record.provider_id == format!("{provider_id}-warmup")
        })
        .collect();
    if own.is_empty() {
        return Vec::new();
    }
    let mut stopped = Vec::new();
    let platform_id = platform.id();
    for record in own {
        if record_held_by_live_engine(&record, data_root, provider_id, platform_id).await {
            continue;
        }
        if !looks_like_our_server(&record, data_root, platform) {
            continue;
        }
        if platform.terminate_tree(record.pid, 5_000).await {
            stopped.push(record.pid);
        }
    }
    let _ = update_provider_servers(data_root, provider_id, &[]).await;
    stopped
}
