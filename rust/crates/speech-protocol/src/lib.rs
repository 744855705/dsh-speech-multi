//! Shared protocol types, persisted state models and platform identifiers.

pub mod assets;
pub mod cancel;
pub mod ledger;
pub mod platform;
pub mod protocol;
pub mod shared_config;
pub mod state_file;
pub mod ui_spec;

pub use assets::{is_hex64, AssetManifest, AssetManifestError, AssetPart, AssetRecord};
pub use cancel::CancellationToken;
pub use ledger::{
    gpu_state_directory, parse_lock_record, parse_selection_entries, parse_server_records,
    parse_vram_ledger, selection_file_path, servers_ledger_path, vram_ledger_path, LockOwner,
    LockRead, PrepareLockRecord, SelectionEntry, SelectionRole, SelectionsState, ServerRecord,
    ServersLedger, VramLedger, VramReservationEntry,
};
pub use platform::{ParsePlatformError, PlatformId};
pub use protocol::{
    decode_messages, encode_message, engine_endpoint, DecodedMessages, EngineClientRole,
    EngineEndpoint, EngineError, EngineEvent, EngineRequest, EngineResponse, HelloResult,
    StatusResult, TranscribeResult, ENGINE_PROTOCOL_VERSION,
};
pub use shared_config::{
    default_build_jobs, default_data_root, default_harness_home, default_keep_alive_seconds,
    default_lock_file, default_shared_config, default_shared_config_for, parse_shared_config,
    plugin_only_keys, process_environment, read_shared_config, shared_config_path,
    write_shared_config, write_shared_config_sync, DeviceTier, GpuBackend, GpuDeviceClass,
    HostFacts, PluginConfig, PluginFieldOverrides, SharedConfig, SharedConfigError, DEFAULT_MODELS,
    DEFAULT_RELEASE_BASE_URL, SHARED_CONFIG_VERSION,
};
pub use state_file::{random_hex, read_json_state, write_json_atomic, write_json_atomic_sync};
pub use ui_spec::{
    parse_ime_ui_spec, FloatingMicSpec, FloatingMicState, ImeUiSpec, MenuSpec, StatusHudSpec,
    StatusHudState, UiBadge,
};

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-protocol");
        assert!(!CRATE_VERSION.is_empty());
    }
}
