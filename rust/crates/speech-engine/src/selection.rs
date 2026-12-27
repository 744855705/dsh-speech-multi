//! Client selections and the switch/pre-check sequence.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use speech_platform::{
    acquire_file_lock, current_hostname, process_alive, AcquireLockOptions, StalePolicy,
};
use speech_protocol::state_file::write_json_atomic;

/// A client that currently holds a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionEntry {
    pub client_id: String,
    pub role: String,
    pub provider_id: String,
    pub pid: u32,
    pub host: String,
    pub started_at: u64,
    #[serde(default)]
    pub expected_gpu_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SelectionFile {
    version: u32,
    entries: Vec<SelectionEntry>,
}

/// What one switch operation produced.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchOutcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_provider_id: Option<String>,
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

/// Absolute path of the client selections file.
#[must_use]
pub fn selection_file_path(data_root: &Path) -> std::path::PathBuf {
    data_root.join("gpu").join("selections.json")
}

fn selection_lock_path(data_root: &Path) -> std::path::PathBuf {
    data_root.join("gpu").join("selections.lock")
}

fn live_entries(entries: Vec<SelectionEntry>) -> Vec<SelectionEntry> {
    let host = current_hostname();
    entries
        .into_iter()
        .filter(|entry| entry.host == host && process_alive(entry.pid))
        .collect()
}

async fn read_entries(data_root: &Path) -> Vec<SelectionEntry> {
    let Ok(text) = tokio::fs::read_to_string(selection_file_path(data_root)).await else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<SelectionFile>(&text) else {
        return Vec::new();
    };
    if file.version != 1 {
        return Vec::new();
    }
    file.entries
        .into_iter()
        .filter(|entry| {
            !entry.client_id.is_empty()
                && !entry.provider_id.is_empty()
                && (entry.role == "plugin" || entry.role == "ime")
                && entry.pid > 0
        })
        .collect()
}

async fn with_selection_lock<T, F, Fut>(data_root: &Path, run: F) -> Result<T, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    if let Some(parent) = selection_file_path(data_root).parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| error.to_string())?;
    }
    let lock = acquire_file_lock(
        &selection_lock_path(data_root),
        AcquireLockOptions {
            purpose: Some(String::from("gpu-selections")),
            wait_ms: Some(15_000),
            poll_ms: Some(20),
            stale: StalePolicy::Clear,
            ..AcquireLockOptions::default()
        },
    )
    .await
    .map_err(|error| error.to_string())?;
    let result = run().await;
    lock.release().await;
    result
}

/// Every live client selection.
pub async fn read_selections(data_root: &Path) -> Result<Vec<SelectionEntry>, String> {
    Ok(live_entries(read_entries(data_root).await))
}

/// Clients currently holding one provider.
pub async fn selection_holders(
    data_root: &Path,
    provider_id: &str,
) -> Result<Vec<SelectionEntry>, String> {
    Ok(read_selections(data_root)
        .await?
        .into_iter()
        .filter(|entry| entry.provider_id == provider_id)
        .collect())
}

/// Record a client's selection and return its previous one.
pub async fn set_selection(
    data_root: &Path,
    client_id: &str,
    role: &str,
    provider_id: &str,
    expected_gpu_bytes: u64,
) -> Result<Option<SelectionEntry>, String> {
    set_selection_with_pid(
        data_root,
        client_id,
        role,
        provider_id,
        expected_gpu_bytes,
        None,
    )
    .await
}

/// Record a client's selection with the process whose hold the entry represents.
///
/// The CLI passes the calling plugin or IME process id so the hold stays live after the short
/// CLI invocation exits; `None` falls back to this process id for in-process callers.
pub async fn set_selection_with_pid(
    data_root: &Path,
    client_id: &str,
    role: &str,
    provider_id: &str,
    expected_gpu_bytes: u64,
    caller_pid: Option<u32>,
) -> Result<Option<SelectionEntry>, String> {
    with_selection_lock(data_root, || async {
        let entries = live_entries(read_entries(data_root).await);
        let previous = entries
            .iter()
            .find(|entry| entry.client_id == client_id)
            .cloned();
        let kept: Vec<SelectionEntry> = entries
            .into_iter()
            .filter(|entry| entry.client_id != client_id)
            .collect();
        let next = SelectionEntry {
            client_id: client_id.to_string(),
            role: role.to_string(),
            provider_id: provider_id.to_string(),
            pid: caller_pid.unwrap_or_else(std::process::id),
            host: current_hostname(),
            started_at: now_millis(),
            expected_gpu_bytes,
        };
        let mut all = kept;
        all.push(next);
        write_json_atomic(
            &selection_file_path(data_root),
            &SelectionFile {
                version: 1,
                entries: all,
            },
        )
        .await
        .map_err(|error| error.to_string())?;
        Ok(previous)
    })
    .await
}

/// Release a client's selection.
pub async fn release_selection(
    data_root: &Path,
    client_id: &str,
) -> Result<Option<SelectionEntry>, String> {
    with_selection_lock(data_root, || async {
        let entries = live_entries(read_entries(data_root).await);
        let previous = entries
            .iter()
            .find(|entry| entry.client_id == client_id)
            .cloned();
        let Some(previous) = previous else {
            return Ok(None);
        };
        let kept: Vec<SelectionEntry> = entries
            .into_iter()
            .filter(|entry| entry.client_id != client_id)
            .collect();
        write_json_atomic(
            &selection_file_path(data_root),
            &SelectionFile {
                version: 1,
                entries: kept,
            },
        )
        .await
        .map_err(|error| error.to_string())?;
        Ok(Some(previous))
    })
    .await
}

async fn unload_best_effort(data_root: &Path, provider_id: &str) {
    let _ = crate::client::unload_existing_provider(data_root, provider_id).await;
}

/// Switch one client to a provider, releasing its old hold and checking VRAM.
pub async fn switch_selection(
    data_root: &Path,
    client_id: &str,
    role: &str,
    provider_id: &str,
    expected_gpu_bytes: u64,
    gpu: Option<(u64, u64)>,
) -> Result<SwitchOutcome, String> {
    switch_selection_with_pid(
        data_root,
        client_id,
        role,
        provider_id,
        expected_gpu_bytes,
        gpu,
        None,
    )
    .await
}

/// Switch one client to a provider, recording `caller_pid` as the hold's owner process.
pub async fn switch_selection_with_pid(
    data_root: &Path,
    client_id: &str,
    role: &str,
    provider_id: &str,
    expected_gpu_bytes: u64,
    gpu: Option<(u64, u64)>,
    caller_pid: Option<u32>,
) -> Result<SwitchOutcome, String> {
    let previous = set_selection_with_pid(
        data_root,
        client_id,
        role,
        provider_id,
        expected_gpu_bytes,
        caller_pid,
    )
    .await?;
    let previous_provider_id = previous.as_ref().map(|entry| entry.provider_id.clone());
    if let Some(previous) = &previous {
        if previous.provider_id != provider_id
            && selection_holders(data_root, &previous.provider_id)
                .await?
                .is_empty()
        {
            unload_best_effort(data_root, &previous.provider_id).await;
        }
    }
    let Some((needed, capacity)) = gpu else {
        return Ok(SwitchOutcome {
            ok: true,
            error: None,
            code: None,
            previous_provider_id,
        });
    };
    if needed == 0 {
        return Ok(SwitchOutcome {
            ok: true,
            error: None,
            code: None,
            previous_provider_id,
        });
    }
    let mut result = speech_gpu::precheck_vram(data_root, provider_id, needed, capacity).await;
    if !result.fits {
        let held: HashSet<String> = read_selections(data_root)
            .await?
            .into_iter()
            .map(|entry| entry.provider_id)
            .collect();
        for entry in speech_gpu::read_vram_reservations(data_root).await {
            if entry.provider_id == provider_id {
                // A foreign instance of the requested provider may still own VRAM; never
                // unload ourselves, but prune it when its owner process is already gone.
                crate::gpu_ledger::prune_dead_reservation(data_root, &entry.provider_id, entry.pid)
                    .await;
                continue;
            }
            if crate::gpu_ledger::prune_dead_reservation(data_root, &entry.provider_id, entry.pid)
                .await
            {
                continue;
            }
            if held.contains(&entry.provider_id) {
                continue;
            }
            unload_best_effort(data_root, &entry.provider_id).await;
        }
        result = speech_gpu::precheck_vram(data_root, provider_id, needed, capacity).await;
    }
    if result.fits {
        return Ok(SwitchOutcome {
            ok: true,
            error: None,
            code: None,
            previous_provider_id,
        });
    }
    let error = speech_gpu::InsufficientVram {
        provider_id: provider_id.to_string(),
        needed_bytes: result.needed_bytes,
        available_bytes: result.available_bytes,
        holders: result.holders,
    }
    .to_string();
    Ok(SwitchOutcome {
        ok: false,
        error: Some(error),
        code: Some(String::from("insufficient-vram")),
        previous_provider_id,
    })
}

/// Release a client's selection and unload the provider when nobody holds it.
pub async fn release_client_selection(data_root: &Path, client_id: &str) -> Result<(), String> {
    let Some(previous) = release_selection(data_root, client_id).await? else {
        return Ok(());
    };
    if selection_holders(data_root, &previous.provider_id)
        .await?
        .is_empty()
    {
        unload_best_effort(data_root, &previous.provider_id).await;
    }
    Ok(())
}
