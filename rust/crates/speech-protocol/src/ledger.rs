//! Persisted ledger and lock-record models with tolerant parsing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Directory holding GPU coordination state.
#[must_use]
pub fn gpu_state_directory(data_root: &Path) -> PathBuf {
    data_root.join("gpu")
}

/// Absolute path of the reservation ledger.
#[must_use]
pub fn vram_ledger_path(data_root: &Path) -> PathBuf {
    gpu_state_directory(data_root).join("vram-ledger.json")
}

/// Absolute path of the client selections file.
#[must_use]
pub fn selection_file_path(data_root: &Path) -> PathBuf {
    gpu_state_directory(data_root).join("selections.json")
}

/// Absolute path of the resident-server ledger.
#[must_use]
pub fn servers_ledger_path(data_root: &Path) -> PathBuf {
    gpu_state_directory(data_root).join("servers.json")
}

/// One provider's held GPU memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VramReservationEntry {
    pub id: String,
    pub provider_id: String,
    pub bytes: u64,
    pub pid: u32,
    pub started_at: u64,
}

/// The cross-process GPU memory ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VramLedger {
    pub version: u32,
    pub entries: Vec<VramReservationEntry>,
}

impl VramLedger {
    /// Build a version-1 ledger from the given entries.
    #[must_use]
    pub fn new(entries: Vec<VramReservationEntry>) -> Self {
        Self {
            version: 1,
            entries,
        }
    }

    /// Entries whose recorded process is still alive.
    #[must_use]
    pub fn live_entries(&self, alive: impl Fn(u32) -> bool) -> Vec<VramReservationEntry> {
        self.entries
            .iter()
            .filter(|entry| alive(entry.pid))
            .cloned()
            .collect()
    }
}

fn parse_vram_entry(value: &Value) -> Option<VramReservationEntry> {
    let object = value.as_object()?;
    let id = object.get("id")?.as_str()?;
    let provider_id = object.get("providerId")?.as_str()?;
    let bytes = object.get("bytes")?.as_u64()?;
    if bytes == 0 {
        return None;
    }
    let pid_value = object.get("pid")?.as_u64()?;
    if pid_value == 0 {
        return None;
    }
    let pid = u32::try_from(pid_value).ok()?;
    let started_at = object.get("startedAt").and_then(Value::as_u64).unwrap_or(0);
    Some(VramReservationEntry {
        id: id.to_string(),
        provider_id: provider_id.to_string(),
        bytes,
        pid,
        started_at,
    })
}

/// Parse a vram-ledger document tolerantly, dropping malformed entries.
#[must_use]
pub fn parse_vram_ledger(value: &Value) -> Vec<VramReservationEntry> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    if object.get("version").and_then(Value::as_u64) != Some(1) {
        return Vec::new();
    }
    let Some(entries) = object.get("entries").and_then(Value::as_array) else {
        return Vec::new();
    };
    entries.iter().filter_map(parse_vram_entry).collect()
}

/// Whether a client is the plugin or the IME.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SelectionRole {
    Plugin,
    Ime,
}

/// A client that currently holds a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionEntry {
    pub client_id: String,
    pub role: SelectionRole,
    pub provider_id: String,
    pub pid: u32,
    pub host: String,
    pub started_at: u64,
}

/// The persisted client selections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionsState {
    pub version: u32,
    pub entries: Vec<SelectionEntry>,
}

impl SelectionsState {
    /// Build a version-1 selection state.
    #[must_use]
    pub fn new(entries: Vec<SelectionEntry>) -> Self {
        Self {
            version: 1,
            entries,
        }
    }

    /// Entries that live on this host and whose process is still alive.
    #[must_use]
    pub fn live_entries(&self, host: &str, alive: impl Fn(u32) -> bool) -> Vec<SelectionEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.host == host && alive(entry.pid))
            .cloned()
            .collect()
    }
}

fn parse_selection_entry(value: &Value) -> Option<SelectionEntry> {
    let object = value.as_object()?;
    let client_id = object.get("clientId")?.as_str()?;
    let provider_id = object.get("providerId")?.as_str()?;
    let role = match object.get("role")?.as_str()? {
        "plugin" => SelectionRole::Plugin,
        "ime" => SelectionRole::Ime,
        _ => return None,
    };
    let pid_value = object.get("pid")?.as_u64()?;
    if pid_value == 0 {
        return None;
    }
    let pid = u32::try_from(pid_value).ok()?;
    let host = object
        .get("host")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let started_at = object.get("startedAt").and_then(Value::as_u64).unwrap_or(0);
    Some(SelectionEntry {
        client_id: client_id.to_string(),
        role,
        provider_id: provider_id.to_string(),
        pid,
        host,
        started_at,
    })
}

/// Parse a selections document tolerantly, dropping malformed entries.
#[must_use]
pub fn parse_selection_entries(value: &Value) -> Vec<SelectionEntry> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    if object.get("version").and_then(Value::as_u64) != Some(1) {
        return Vec::new();
    }
    let Some(entries) = object.get("entries").and_then(Value::as_array) else {
        return Vec::new();
    };
    entries.iter().filter_map(parse_selection_entry).collect()
}

/// One server the plugin started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRecord {
    pub pid: u32,
    pub port: u16,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_host: Option<String>,
}

/// Everything recorded for one data root in gpu/servers.json.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServersLedger {
    pub servers: Vec<ServerRecord>,
}

/// Parse a servers ledger document tolerantly, dropping malformed records.
#[must_use]
pub fn parse_server_records(value: &Value) -> Vec<ServerRecord> {
    let Some(servers) = value.get("servers").and_then(Value::as_array) else {
        return Vec::new();
    };
    servers
        .iter()
        .filter_map(|entry| {
            let object = entry.as_object()?;
            let pid_value = object.get("pid")?.as_u64()?;
            let port_value = object.get("port")?.as_u64()?;
            let pid = u32::try_from(pid_value).ok()?;
            let port = u16::try_from(port_value).ok()?;
            let provider_id = object
                .get("providerId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let owner_pid = object
                .get("ownerPid")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok());
            let owner_token = object
                .get("ownerToken")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let owner_host = object
                .get("ownerHost")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            Some(ServerRecord {
                pid,
                port,
                provider_id,
                owner_pid,
                owner_token,
                owner_host,
            })
        })
        .collect()
}

/// Identity written into a lock file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareLockRecord {
    pub pid: u32,
    pub host: String,
    pub started_at: u64,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Owner identity of a cross-process file lock.
pub type LockOwner = PrepareLockRecord;

/// What a reader found in a lock file.
#[derive(Debug, Clone, PartialEq)]
pub struct LockRead {
    pub missing: bool,
    pub owner: Option<PrepareLockRecord>,
    pub invalid: bool,
}

fn invalid_lock_read() -> LockRead {
    LockRead {
        missing: false,
        owner: None,
        invalid: true,
    }
}

/// Parse a lock file body without modifying anything on disk.
#[must_use]
pub fn parse_lock_record(text: &str) -> LockRead {
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return invalid_lock_read();
    };
    let Some(object) = parsed.as_object() else {
        return invalid_lock_read();
    };
    let Some(pid_value) = object.get("pid").and_then(Value::as_u64) else {
        return invalid_lock_read();
    };
    if pid_value == 0 {
        return invalid_lock_read();
    }
    let Ok(pid) = u32::try_from(pid_value) else {
        return invalid_lock_read();
    };
    let Some(token) = object.get("token").and_then(Value::as_str) else {
        return invalid_lock_read();
    };
    if token.is_empty() {
        return invalid_lock_read();
    }
    let host = object
        .get("host")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let started_at = object.get("startedAt").and_then(Value::as_u64).unwrap_or(0);
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let purpose = object
        .get("purpose")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let mut extra = BTreeMap::new();
    for (key, value) in object {
        if !matches!(
            key.as_str(),
            "pid" | "host" | "startedAt" | "token" | "command" | "purpose"
        ) {
            extra.insert(key.clone(), value.clone());
        }
    }
    LockRead {
        missing: false,
        owner: Some(PrepareLockRecord {
            pid,
            host,
            started_at,
            token: token.to_string(),
            command,
            purpose,
            extra,
        }),
        invalid: false,
    }
}
