//! Native audio DSP, health checks, chunk planning, hotwords and ONNX Runtime VAD.
//!
//! The crate mirrors the baseline TypeScript audio modules with 100% behavioural parity:
//! WAV codec, block planning, transcript health, the 401-term hotword vocabulary, the
//! Kaldi-compatible log-mel/LFR frontend, energy VAD and `ort` `load-dynamic` FSMN/FireRed VAD.

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");
/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod chunking;
pub mod detect;
pub mod error;
pub mod fbank;
pub mod health;
pub mod hotwords;
pub mod ort_runtime;
pub mod vad;
pub mod wav;

pub use chunking::{
    assert_within_hard_cap, plan_blocks, quietest_cut, quietest_cut_with_window, ChunkingPolicy,
    PlanInput, Span, CUT_WINDOW_SAMPLES,
};
pub use detect::{
    detect_regions, parse_mvn, spans_from_flags, DetectionOptions, FireRedVad, FsmnVad, Mvn,
};
pub use error::AudioError;
pub use fbank::{
    apply_mean_scale, apply_shift_scale, lfr, log_mel, LogMel, FEATURE_DIM, FEATURE_SAMPLE_RATE,
};
pub use health::{
    check_transcript, content_length, sanitize, trim_short_trailing_marks, HealthCheck,
    HealthInput, HealthResult,
};
pub use hotwords::{
    merge_hotwords, phrases_for, prompt_for, DEFAULT_HOTWORDS, HOTWORD_CONFIG_LIMIT,
    HOTWORD_CPU_PROMPT_TERMS,
};
pub use vad::{detect_speech, VadOptions};
pub use wav::{decode_wave, encode_wave, WaveData};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-audio");
        assert!(!CRATE_VERSION.is_empty());
    }
}
