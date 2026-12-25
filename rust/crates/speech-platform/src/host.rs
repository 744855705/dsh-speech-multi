//! Which platform profile governs this host, including PRoot Android detection.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::android::is_android_host;
use crate::platform::{PlatformConfig, PlatformProfile};

/// The runtime directory the App hands over, when it does.
#[must_use]
pub fn runtime_directory_from_environment(
    environment: &BTreeMap<String, String>,
    android: bool,
) -> Option<PathBuf> {
    if !android {
        return None;
    }
    environment
        .get("DSH_GPU_RUNTIME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Fold a runtime supplied by the environment into the configuration.
#[must_use]
pub fn with_supplied_runtime(
    config: PlatformConfig,
    environment: &BTreeMap<String, String>,
) -> PlatformConfig {
    with_supplied_runtime_for_host(config, environment, is_android_host())
}

/// Fold a runtime supplied by the environment, with an explicit Android flag.
#[must_use]
pub fn with_supplied_runtime_for_host(
    config: PlatformConfig,
    environment: &BTreeMap<String, String>,
    android: bool,
) -> PlatformConfig {
    if config.gpu_runtime_dir.is_some() {
        return config;
    }
    let Some(directory) = runtime_directory_from_environment(environment, android) else {
        return config;
    };
    let mut updated = config;
    updated.gpu_runtime_dir = Some(directory);
    updated
}

/// The profile for the host this process is running on.
#[must_use]
pub fn host_profile(config: Option<&PlatformConfig>) -> PlatformProfile {
    PlatformProfile::detect_with_config(config.cloned().unwrap_or_default())
}

/// Library environment that includes a supplied runtime's own libraries.
#[must_use]
pub fn library_environment_for(
    base: &PlatformProfile,
    binary: &Path,
    config: Option<&PlatformConfig>,
) -> BTreeMap<String, String> {
    let mut extra = Vec::new();
    if let Some(runtime) = config.and_then(|item| item.gpu_runtime_dir.as_ref()) {
        extra.push(runtime.join("lib"));
    }
    base.library_environment(binary, &extra)
}
