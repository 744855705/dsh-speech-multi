//! Recognizer construction options mirroring `src/models/family.ts` and the two family strategies.

use std::path::PathBuf;

/// Resolved on-disk location for one prepared model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPaths {
    /// Directory the archive expanded to; contains the family's expected files.
    pub root: PathBuf,
}

impl ModelPaths {
    /// Build paths rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

/// Values that change what the strategy emits.
#[derive(Debug, Clone, PartialEq)]
pub struct FamilyOptions {
    /// CPU intra-operation threads.
    pub threads: i32,
    /// Recording length; kept for parity with the TypeScript strategy contract.
    pub audio_seconds: f64,
    /// Merged hotwords; families that cannot use them ignore this.
    pub hotwords: Vec<String>,
}

/// Zipformer transducer paths (X-ASR).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransducerPaths {
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: PathBuf,
}

/// Fun-ASR-Nano encoder/LLM paths plus the optional prompt hotwords.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunAsrNanoPaths {
    pub encoder_adaptor: PathBuf,
    pub llm: PathBuf,
    pub embedding: PathBuf,
    pub tokenizer: PathBuf,
    pub hotwords: Option<String>,
}

/// Recognizer construction options handed to the sherpa-onnx C API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSpec {
    /// Token table path; sherpa validates its existence for every family.
    pub tokens: PathBuf,
    /// CPU intra-operation threads.
    pub num_threads: i32,
    /// Execution provider, always `"cpu"` for this plugin.
    pub provider: String,
    /// Debug flag (0 in production).
    pub debug: i32,
    /// Optional modeling unit (`cjkchar` when X-ASR biasing is active).
    pub modeling_unit: Option<String>,
    /// Decoding method; `None` lets sherpa-onnx apply its default (`greedy_search`).
    pub decoding_method: Option<String>,
    /// Beam size; `None` lets sherpa-onnx apply its default (4).
    pub max_active_paths: Option<i32>,
    /// X-ASR transducer configuration.
    pub transducer: Option<TransducerPaths>,
    /// Fun-ASR-Nano configuration.
    pub funasr_nano: Option<FunAsrNanoPaths>,
}
