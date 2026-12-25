//! CrispASR source builds, resident servers and the MiMo / X-ASR providers.

pub mod build;
pub mod provider;
pub mod server;
pub mod spec;

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub use build::{
    discard_old_crisp_work, ensure_crisp_binary, is_usable_crisp_binary, mimo_build_directory,
    mimo_runtime_directory, mimo_source_directory, mimo_work_directory,
    supports_crisp_source_build, CrispBuildInput, CRISPASR_VERSION, MIMO_SOURCE_ARCHIVES,
};
pub use provider::{
    CrispProviderError, CrispTranscript, MimoProvider, MimoProviderOptions, StateEmitter,
    XasrProvider, XasrProviderOptions,
};
pub use server::{CrispServer, CrispServerOptions};
pub use spec::{
    mimo_binary_path, mimo_language, mimo_model_root, mimo_paths, mimo_server_arguments,
    runnable_mimo_models, runnable_xasr_gpu_models, xasr_binary_path, xasr_language,
    xasr_model_root, xasr_paths, xasr_server_arguments, MimoModelSpec, MimoPaths, MimoQuant,
    XasrDevice, XasrModelSpec, XasrPaths, XasrQuant, MIMO_LANGUAGES, MIMO_MODELS, XASR_LANGUAGES,
    XASR_MODELS,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-crisp");
        assert!(!CRATE_VERSION.is_empty());
    }
}
