//! Error type shared by the audio DSP, health and VAD modules.

use thiserror::Error;

/// Failures surfaced by `speech-audio`.
#[derive(Debug, Error)]
pub enum AudioError {
    /// WAV decoding rejected the input; message mirrors the baseline `wav.ts` errors.
    #[error("{0}")]
    Wave(String),
    /// `vad.mvn` could not be parsed.
    #[error("{0}")]
    Mvn(String),
    /// A neural detector or its model files failed.
    #[error("{0}")]
    Detector(String),
    /// A decoding window exceeded the model's hard cap.
    #[error("{0}")]
    HardCap(String),
    /// The ONNX Runtime shared library could not be located.
    #[error("onnxruntime dynamic library not found: {0}")]
    OrtLibraryMissing(String),
    /// Loading ONNX Runtime through `ort` failed.
    #[error("failed to load onnxruntime from {path}: {reason}")]
    OrtLoad { path: String, reason: String },
    /// ONNX Runtime reported an error while building or running a session.
    #[error("onnxruntime error: {0}")]
    Ort(String),
    /// Reading a model or metadata file failed.
    #[error("failed to read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// Parsing a JSON metadata file failed.
    #[error("failed to parse {path}: {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}
