//! Shared speech inference engine: catalog, selection, VRAM ledger, IPC backend and client.

pub mod backend;
pub mod backend_log;
pub mod catalog;
pub mod client;
pub mod gpu_ledger;
pub mod local_inspect;
pub mod onnx_provider;
pub mod provider_factory;
pub mod selection;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use speech_protocol::{
    parse_shared_config, read_shared_config, HostFacts, SharedConfig, SharedConfigError,
};

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Emitter invoked whenever a provider state changes.
pub type StateEmitter = Arc<dyn Fn(serde_json::Value) + Send + Sync>;

/// Result of one transcription.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub text: String,
    pub audio_seconds: f64,
    pub inference_seconds: f64,
}

/// Unified provider failure carrying an optional wire error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFailure {
    pub message: String,
    pub code: Option<String>,
}

impl ProviderFailure {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    #[must_use]
    pub fn coded(message: impl Into<String>, code: &str) -> Self {
        Self {
            message: message.into(),
            code: Some(code.to_string()),
        }
    }
}

impl fmt::Display for ProviderFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProviderFailure {}

impl From<String> for ProviderFailure {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for ProviderFailure {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

/// Facts about the machine used for provider visibility.
#[must_use]
pub fn current_host_facts() -> HostFacts {
    let cpus = std::thread::available_parallelism()
        .map(|value| u32::try_from(value.get()).unwrap_or(u32::MAX))
        .unwrap_or(1);
    HostFacts {
        cpus: cpus.max(1),
        total_mem_bytes: total_memory_bytes(),
    }
}

fn total_memory_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    if let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|value| value.parse::<u64>().ok())
                    {
                        return kb.saturating_mul(1024);
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = speech_platform::hidden_command("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
        {
            if let Ok(value) = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u64>()
            {
                if value > 0 {
                    return value;
                }
            }
        }
    }
    0
}

/// Read the shared config, falling back to defaults when missing.
pub async fn load_shared_config(
    data_root: &Path,
    host_facts: &HostFacts,
) -> Result<SharedConfig, SharedConfigError> {
    read_shared_config(data_root, host_facts).await
}

/// Parse a shared config document for tests and reloads.
pub fn parse_shared_config_text(
    text: &str,
    data_root: &Path,
    host_facts: &HostFacts,
) -> Result<SharedConfig, SharedConfigError> {
    parse_shared_config(text, data_root, host_facts)
}

/// The release asset manifest embedded from `runtime/assets.json`.
pub fn embedded_manifest() -> Result<speech_protocol::AssetManifest, String> {
    speech_protocol::AssetManifest::parse(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../runtime/assets.json"
    )))
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-engine");
        assert!(!CRATE_VERSION.is_empty());
    }
}
