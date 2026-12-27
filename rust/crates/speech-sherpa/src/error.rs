//! Error type for the dynamic sherpa-onnx wrapper.

use thiserror::Error;

/// Failures surfaced by `speech-sherpa`.
#[derive(Debug, Error)]
pub enum SherpaError {
    /// The sherpa-onnx C API shared library could not be located.
    #[error("sherpa-onnx dynamic library not found: {0}")]
    LibraryMissing(String),
    /// Loading a shared library or resolving a symbol failed.
    #[error("failed to load {path}: {reason}")]
    Load { path: String, reason: String },
    /// A symbol required by the wrapper was not exported by the library.
    #[error("missing sherpa-onnx symbol: {0}")]
    MissingSymbol(String),
    /// sherpa-onnx returned NULL while creating an object.
    #[error("sherpa-onnx returned a null handle while creating {0}")]
    NullHandle(String),
    /// sherpa-onnx reported an invalid model/configuration or returned malformed text.
    #[error("sherpa-onnx error: {0}")]
    Model(String),
    /// A Rust string contained an interior NUL byte.
    #[error("string contains an interior NUL byte: {0}")]
    Nul(#[from] std::ffi::NulError),
    /// Reading an auxiliary file failed.
    #[error("failed to read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// Audio planning failed in `speech-audio`.
    #[error(transparent)]
    Audio(#[from] speech_audio::AudioError),
}
