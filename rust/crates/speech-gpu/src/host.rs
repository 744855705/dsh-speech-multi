//! Host platform profile derived from the shared machine configuration.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use speech_platform::{
    host_profile, library_environment_for as platform_library_environment, with_supplied_runtime,
    PlatformConfig, PlatformProfile,
};
use speech_protocol::SharedConfig;

/// Platform configuration with an Android-supplied runtime folded in.
#[must_use]
pub fn platform_config(config: &SharedConfig) -> PlatformConfig {
    let base = PlatformConfig {
        gpu_runtime_dir: config.gpu_runtime_dir.as_ref().map(PathBuf::from),
        gpu_toolchain_root: config.gpu_toolchain_root.as_ref().map(PathBuf::from),
    };
    let environment: BTreeMap<String, String> = std::env::vars().collect();
    with_supplied_runtime(base, &environment)
}

/// Platform profile governing this host.
#[must_use]
pub fn host_profile_for(config: &SharedConfig) -> PlatformProfile {
    host_profile(Some(&platform_config(config)))
}

/// Library search path entries for one runtime binary.
#[must_use]
pub fn library_environment_for(config: &SharedConfig, binary: &Path) -> BTreeMap<String, String> {
    let profile = host_profile_for(config);
    platform_library_environment(&profile, binary, Some(&platform_config(config)))
}
