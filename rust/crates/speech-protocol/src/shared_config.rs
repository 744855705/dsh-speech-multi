//! Machine-level configuration shared by the plugin, the engine and the IME.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::platform::PlatformId;
use crate::state_file::{write_json_atomic, write_json_atomic_sync};

/// Version written into the shared file.
pub const SHARED_CONFIG_VERSION: u32 = 1;

/// Release that serves the archives listed in runtime/assets.json.
pub const DEFAULT_RELEASE_BASE_URL: &str =
    "https://github.com/744855705/dsh-speech-multi/releases/download/models-v1";

/// Models registered by default when the configuration does not narrow them.
pub const DEFAULT_MODELS: [&str; 2] = ["multi-xasr", "multi-funasr"];

/// Fields the plugin owns and never writes into the shared file.
const PLUGIN_ONLY_KEYS: [&str; 6] = [
    "enabledModels",
    "lockFile",
    "hotwords",
    "hotwordsEnabled",
    "hotwordsModels",
    "schemaVersion",
];

/// What the setup knows about the machine when deriving defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFacts {
    pub cpus: u32,
    pub total_mem_bytes: u64,
}

/// Memory tier, or automatic selection from total memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceTier {
    Auto,
    Light,
    Standard,
    Large,
}

/// GPU device class preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuDeviceClass {
    Auto,
    Discrete,
    Integrated,
}

/// GPU backend selected for a source build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuBackend {
    #[serde(rename = "metal")]
    Metal,
    #[serde(rename = "hip")]
    Hip,
    #[serde(rename = "cuda")]
    Cuda,
    #[serde(rename = "vulkan")]
    Vulkan,
    #[serde(rename = "opencl")]
    OpenCl,
}

/// Fields that belong to the machine rather than to one client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedConfig {
    pub data_root: String,
    pub release_base_url: String,
    pub device_tier: DeviceTier,
    pub threads: u32,
    pub vad_threshold: f64,
    pub min_silence_seconds: f64,
    pub min_speech_seconds: f64,
    pub max_speech_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_recording_seconds: Option<u64>,
    pub max_audio_bytes: u64,
    pub prepare_timeout_ms: u64,
    pub inference_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    pub max_pending: u32,
    pub grace_ms: u64,
    pub max_log_bytes: u64,
    pub max_response_bytes: u64,
    pub progress_interval_ms: u64,
    pub download_segments: u32,
    pub build_jobs: u32,
    pub gpu_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_local_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_binary: Option<String>,
    pub keep_alive_seconds: u64,
    pub gpu_device_class: GpuDeviceClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_runtime_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_toolchain_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_vram_override_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_backend: Option<GpuBackend>,
    pub mimo_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimo_binary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimo_local_root: Option<String>,
}

/// Plugin-side fields that never enter config.json.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginConfig {
    #[serde(flatten)]
    pub shared: SharedConfig,
    pub enabled_models: Vec<String>,
    pub lock_file: String,
    pub hotwords: Vec<String>,
    pub hotwords_enabled: bool,
    pub hotwords_models: Vec<String>,
}

/// Overrides a direct provider call may apply on top of the shared configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginFieldOverrides {
    pub hotwords: Option<Vec<String>>,
    pub hotwords_enabled: Option<bool>,
    pub hotwords_models: Option<Vec<String>>,
}

/// Raised when the shared file exists but cannot be trusted.
#[derive(Debug, thiserror::Error)]
pub enum SharedConfigError {
    #[error("speech-multi cannot read {path}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("speech-multi {path} is not valid JSON")]
    InvalidJson {
        path: String,
        source: serde_json::Error,
    },
    #[error("speech-multi {path} is not a JSON object")]
    NotObject { path: String },
    #[error("speech-multi {path} has unsupported schemaVersion {version}")]
    SchemaVersion { path: String, version: String },
    #[error("speech-multi invalid shared configuration: {0}")]
    Invalid(String),
}

/// Expand a leading tilde against the operating-system home.
fn expand_home(value: &str, home: &Path) -> PathBuf {
    if value == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return home.join(rest);
    }
    PathBuf::from(value)
}

fn home_directory() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolve the harness home shared by every profile: DSH_HOME, otherwise ~/.dsh.
#[must_use]
pub fn default_harness_home() -> PathBuf {
    if let Some(value) = std::env::var_os("DSH_HOME") {
        let text = value.to_string_lossy();
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return expand_home(trimmed, &home_directory());
        }
    }
    home_directory().join(".dsh")
}

/// Cache root shared by every profile, independent of the profile directory.
#[must_use]
pub fn default_data_root() -> PathBuf {
    default_harness_home().join("speech-to-text").join("multi")
}

/// Lock file outside the profile, so a profile refresh cannot remove it.
#[must_use]
pub fn default_lock_file() -> PathBuf {
    default_harness_home().join("speech-multi-lock.json")
}

/// Compiler processes to use by default: one per two gigabytes, capped by core count.
#[must_use]
pub fn default_build_jobs(cores: u32, memory_bytes: u64) -> u32 {
    let by_memory = memory_bytes / (2 * 1024 * 1024 * 1024);
    let jobs = by_memory.min(u64::from(cores)).max(1);
    u32::try_from(jobs).unwrap_or(u32::MAX)
}

/// Keepalive interval appropriate for this machine (only Intel Mac Metal needs it).
#[must_use]
pub fn default_keep_alive_seconds(platform: PlatformId, architecture: &str) -> u64 {
    if platform == PlatformId::Darwin && architecture == "x64" {
        3
    } else {
        0
    }
}

/// Default configuration for a standalone engine or IME install.
#[must_use]
pub fn default_shared_config(data_root: &str, host_facts: &HostFacts) -> SharedConfig {
    SharedConfig {
        data_root: data_root.to_string(),
        release_base_url: DEFAULT_RELEASE_BASE_URL.to_string(),
        device_tier: DeviceTier::Auto,
        threads: 8,
        vad_threshold: 0.5,
        min_silence_seconds: 0.8,
        min_speech_seconds: 0.1,
        max_speech_seconds: 29.45,
        max_recording_seconds: None,
        max_audio_bytes: 16 * 1024 * 1024,
        prepare_timeout_ms: 3_600_000,
        inference_timeout_ms: 600_000,
        idle_timeout_ms: 7_200_000,
        max_pending: 2,
        grace_ms: 1000,
        max_log_bytes: 64 * 1024,
        max_response_bytes: 256 * 1024,
        progress_interval_ms: 150,
        download_segments: 8,
        build_jobs: default_build_jobs(host_facts.cpus, host_facts.total_mem_bytes),
        gpu_enabled: true,
        gpu_local_root: None,
        gpu_binary: None,
        keep_alive_seconds: 0,
        gpu_device_class: GpuDeviceClass::Auto,
        gpu_runtime_dir: None,
        gpu_toolchain_root: None,
        gpu_vram_override_bytes: None,
        gpu_backend: None,
        mimo_enabled: true,
        mimo_binary: None,
        mimo_local_root: None,
    }
}

/// Default configuration with a platform-derived keepalive interval.
#[must_use]
pub fn default_shared_config_for(
    data_root: &str,
    host_facts: &HostFacts,
    platform: PlatformId,
    architecture: &str,
) -> SharedConfig {
    let mut shared = default_shared_config(data_root, host_facts);
    shared.keep_alive_seconds = default_keep_alive_seconds(platform, architecture);
    shared
}

impl SharedConfig {
    /// Pick the shared subset out of a plugin configuration.
    #[must_use]
    pub fn from_plugin(plugin: &PluginConfig) -> Self {
        plugin.shared.clone()
    }

    /// Fill plugin-only fields so provider modules can use the full configuration type.
    #[must_use]
    pub fn to_plugin_config(&self, overrides: Option<&PluginFieldOverrides>) -> PluginConfig {
        PluginConfig {
            shared: self.clone(),
            enabled_models: DEFAULT_MODELS.iter().map(|id| (*id).to_string()).collect(),
            lock_file: default_lock_file().to_string_lossy().into_owned(),
            hotwords: overrides
                .and_then(|item| item.hotwords.clone())
                .unwrap_or_default(),
            hotwords_enabled: overrides
                .and_then(|item| item.hotwords_enabled)
                .unwrap_or(true),
            hotwords_models: overrides
                .and_then(|item| item.hotwords_models.clone())
                .unwrap_or_else(|| vec![String::from("funasr")]),
        }
    }

    /// Validate the value ranges the baseline schema enforces.
    pub fn validate(&self) -> Result<(), SharedConfigError> {
        let mut problems: Vec<String> = Vec::new();
        if self.threads == 0 {
            problems.push(String::from("threads must be at least 1"));
        }
        if !(0.0..=1.0).contains(&self.vad_threshold) {
            problems.push(String::from("vadThreshold must be between 0 and 1"));
        }
        if self.min_silence_seconds < 0.01 {
            problems.push(String::from("minSilenceSeconds must be at least 0.01"));
        }
        if self.min_speech_seconds < 0.0 {
            problems.push(String::from("minSpeechSeconds must not be negative"));
        }
        if !(1.0..=120.0).contains(&self.max_speech_seconds) {
            problems.push(String::from("maxSpeechSeconds must be between 1 and 120"));
        }
        if let Some(seconds) = self.max_recording_seconds {
            if seconds < 10 {
                problems.push(String::from("maxRecordingSeconds must be at least 10"));
            }
        }
        if self.max_audio_bytes < 46 {
            problems.push(String::from("maxAudioBytes must be at least 46"));
        }
        if self.max_pending == 0 {
            problems.push(String::from("maxPending must be at least 1"));
        }
        if !(1..=16).contains(&self.download_segments) {
            problems.push(String::from("downloadSegments must be between 1 and 16"));
        }
        if !(1..=64).contains(&self.build_jobs) {
            problems.push(String::from("buildJobs must be between 1 and 64"));
        }
        if self.keep_alive_seconds > 60 {
            problems.push(String::from("keepAliveSeconds must be at most 60"));
        }
        for (name, value) in [
            ("prepareTimeoutMs", self.prepare_timeout_ms),
            ("inferenceTimeoutMs", self.inference_timeout_ms),
            ("graceMs", self.grace_ms),
            ("maxLogBytes", self.max_log_bytes),
            ("maxResponseBytes", self.max_response_bytes),
            ("progressIntervalMs", self.progress_interval_ms),
        ] {
            if value == 0 {
                problems.push(format!("{name} must be at least 1"));
            }
        }
        for (name, value) in [
            ("gpuLocalRoot", &self.gpu_local_root),
            ("gpuBinary", &self.gpu_binary),
            ("gpuRuntimeDir", &self.gpu_runtime_dir),
            ("gpuToolchainRoot", &self.gpu_toolchain_root),
            ("mimoBinary", &self.mimo_binary),
            ("mimoLocalRoot", &self.mimo_local_root),
        ] {
            if let Some(text) = value {
                if text.is_empty() {
                    problems.push(format!("{name} must not be empty"));
                }
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(SharedConfigError::Invalid(problems.join("; ")))
        }
    }
}

impl PluginConfig {
    /// Default plugin configuration for standalone installs.
    #[must_use]
    pub fn defaults(data_root: &str, host_facts: &HostFacts) -> Self {
        default_shared_config(data_root, host_facts).to_plugin_config(None)
    }
}

/// Absolute path of the shared configuration file.
#[must_use]
pub fn shared_config_path(data_root: &Path) -> PathBuf {
    data_root.join("config.json")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SharedConfigFile<'config> {
    schema_version: u32,
    #[serde(flatten)]
    shared: &'config SharedConfig,
}

/// Write the shared configuration file atomically.
pub async fn write_shared_config(data_root: &Path, shared: &SharedConfig) -> std::io::Result<()> {
    let file = SharedConfigFile {
        schema_version: SHARED_CONFIG_VERSION,
        shared,
    };
    write_json_atomic(&shared_config_path(data_root), &file).await
}

/// Synchronous write used at plugin activation.
pub fn write_shared_config_sync(data_root: &Path, shared: &SharedConfig) -> std::io::Result<()> {
    let file = SharedConfigFile {
        schema_version: SHARED_CONFIG_VERSION,
        shared,
    };
    write_json_atomic_sync(&shared_config_path(data_root), &file)
}

/// Parse the shared configuration text, merging defaults and refusing a damaged file.
pub fn parse_shared_config(
    text: &str,
    data_root: &Path,
    host_facts: &HostFacts,
) -> Result<SharedConfig, SharedConfigError> {
    let path = shared_config_path(data_root);
    let path_text = path.to_string_lossy().into_owned();
    let parsed: Value =
        serde_json::from_str(text).map_err(|source| SharedConfigError::InvalidJson {
            path: path_text.clone(),
            source,
        })?;
    let Some(record) = parsed.as_object() else {
        return Err(SharedConfigError::NotObject { path: path_text });
    };
    if record.get("schemaVersion").and_then(Value::as_u64) != Some(u64::from(SHARED_CONFIG_VERSION))
    {
        let version = match record.get("schemaVersion") {
            None => String::from("undefined"),
            Some(Value::Null) => String::from("null"),
            Some(Value::String(value)) => value.clone(),
            Some(value) => value.to_string(),
        };
        return Err(SharedConfigError::SchemaVersion {
            path: path_text,
            version,
        });
    }
    let data_root_text = data_root.to_string_lossy().into_owned();
    let defaults = default_shared_config(&data_root_text, host_facts);
    let mut merged = serde_json::to_value(&defaults)
        .map_err(|error| SharedConfigError::Invalid(error.to_string()))?;
    let Some(target) = merged.as_object_mut() else {
        return Err(SharedConfigError::Invalid(String::from(
            "defaults are not an object",
        )));
    };
    for (key, value) in record {
        if PLUGIN_ONLY_KEYS.contains(&key.as_str()) {
            continue;
        }
        target.insert(key.clone(), value.clone());
    }
    target.insert(String::from("dataRoot"), Value::String(data_root_text));
    let shared: SharedConfig = serde_json::from_value(merged)
        .map_err(|error| SharedConfigError::Invalid(error.to_string()))?;
    shared.validate()?;
    Ok(shared)
}

/// Read the shared configuration; a missing file yields defaults.
pub async fn read_shared_config(
    data_root: &Path,
    host_facts: &HostFacts,
) -> Result<SharedConfig, SharedConfigError> {
    let path = shared_config_path(data_root);
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(default_shared_config(
                &data_root.to_string_lossy(),
                host_facts,
            ));
        }
        Err(source) => {
            return Err(SharedConfigError::Read {
                path: path.to_string_lossy().into_owned(),
                source,
            });
        }
    };
    parse_shared_config(&text, data_root, host_facts)
}

/// The keys excluded from a shared configuration, exposed for tests and diagnostics.
#[must_use]
pub fn plugin_only_keys() -> [&'static str; 6] {
    PLUGIN_ONLY_KEYS
}

/// Convenience helper so callers can build a map from process environment.
#[must_use]
pub fn process_environment() -> BTreeMap<String, String> {
    std::env::vars().collect()
}
