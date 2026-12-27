//! Dynamic sherpa-onnx C API wrapper with safe RAII handles and decode planning.
//!
//! `unsafe` is confined to the FFI modules where every pointer is created, used and released by
//! the RAII guards in `recognizer.rs` with `// SAFETY:` comments; the crate-level allowance keeps
//! the workspace `unsafe_code = warn` lint from rejecting the required FFI binding itself.
#![allow(unsafe_code)]

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");
/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod config;
pub mod decode;
pub mod error;
pub mod ffi;
pub mod loader;
pub mod recognizer;
pub mod strategy;

pub use config::{EngineSpec, FamilyOptions, FunAsrNanoPaths, ModelPaths, TransducerPaths};
pub use decode::{decode_recording, plan_recording, DecodeRequest, DecodeResult, StreamRecognizer};
pub use error::SherpaError;
pub use loader::{
    resolve_companion_onnxruntime, resolve_sherpa_library, SherpaApi, REQUIRED_SYMBOLS,
};
pub use recognizer::{OfflineRecognizer, OfflineResult, OfflineStream};
pub use strategy::{strategy_for, strategy_for_id, Family, FamilyStrategy};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-sherpa");
        assert!(!CRATE_VERSION.is_empty());
    }
}
