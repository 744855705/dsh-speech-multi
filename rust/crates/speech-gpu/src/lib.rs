//! GPU detection, llama.cpp v1.2.0 source builds and the dual-protocol resident server.

pub mod build;
pub mod detect;
pub mod files;
pub mod host;
pub mod ledger;
pub mod provider;
pub mod server;
pub mod spec;

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub use build::{
    backend_flags, discard_other_versions, ensure_llama_binary, find_runtime_sync, llama_version,
    resolve_runtime, runtime_candidates, runtime_paths, source_directory, BuildInput, RuntimeKind,
    LLAMA_SOURCE_ARCHIVE,
};
pub use detect::{
    amd_gpu_targets, cuda_architecture, detect_gpu, detect_gpu_cached, pick_device,
    reset_detection_cache, DeviceClass, DeviceKind, GpuDevice, RawDevice,
};
pub use files::{
    failure_path, gpu_model_root, installed_gpu_files, record_failure, resolve_gpu_files,
    GpuFilePaths, ResolveGpuFilesInput,
};
pub use host::{host_profile_for, library_environment_for, platform_config};
pub use ledger::{
    cleanup_orphans_for_provider, precheck_vram, precheck_vram_for_pid, read_servers,
    read_vram_reservations, release_provider_vram, release_vram_id, reserve_vram,
    update_provider_servers, vram_reservation_of, InsufficientVram, PrecheckResult, Reservation,
    VramEntry, VramError,
};
pub use provider::{GpuProvider, GpuProviderOptions, ProviderError, Transcript};
pub use server::{
    audio_prompt, base64_decode, base64_encode, free_port, parse_transcript, transcribe_arguments,
    transcribe_with_llama, wait_server_ready, LlamaServer, ServerOptions,
};
pub use spec::{
    context_for, find_gpu_model, runnable_gpu_models, supports, unsupported_reason,
    DeviceCapabilities, GpuInferenceProtocol, GpuModelSpec, GpuQuant, COHERE_LANGUAGES,
    CONTEXT_LONG, CONTEXT_SHORT, GPU_MODELS, SHORT_RECORDING_SECONDS,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-gpu");
        assert!(!CRATE_VERSION.is_empty());
    }
}
