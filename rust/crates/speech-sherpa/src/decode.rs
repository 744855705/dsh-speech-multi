//! One recording through one recognizer, aligned with `src/worker/decode.ts`.

use std::time::Instant;

use speech_audio::chunking::{
    assert_within_hard_cap, plan_blocks, quietest_cut, ChunkingPolicy, PlanInput, Span,
};

use crate::error::SherpaError;

/// The slice of a recognizer `decode_recording` needs.
pub trait StreamRecognizer {
    /// Decoding state for one utterance.
    type Stream;
    /// Create a stream, optionally with per-stream hotwords.
    fn create_stream(&self, hotwords: Option<&str>) -> Result<Self::Stream, SherpaError>;
    /// Feed one complete utterance.
    fn accept_waveform(
        &self,
        stream: &Self::Stream,
        sample_rate: i32,
        samples: &[f32],
    ) -> Result<(), SherpaError>;
    /// Run decoding.
    fn decode(&self, stream: &Self::Stream) -> Result<(), SherpaError>;
    /// Read the decoded text.
    fn result_text(&self, stream: &Self::Stream) -> Result<String, SherpaError>;
}

/// One decode request.
#[derive(Debug, Clone)]
pub struct DecodeRequest<'a> {
    /// Model id used in hard-cap errors.
    pub model_id: &'a str,
    /// Chunking policy for the family.
    pub policy: &'a ChunkingPolicy,
    /// Mono samples in `[-1, 1]`.
    pub samples: &'a [f32],
    /// Samples per second.
    pub sample_rate: usize,
    /// Biasing phrases, only for a family that implements contextual biasing.
    pub hotwords: Option<&'a str>,
    /// Speech regions from whichever detector the caller chose.
    pub segments: &'a [Span],
}

/// Result of one decode.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodeResult {
    pub text: String,
    pub blocks: usize,
    pub audio_seconds: f64,
    /// Speech the detector actually found; silence must not be judged like speech.
    pub speech_seconds: f64,
    pub inference_seconds: f64,
}

/// Plan the windows for a recording without decoding it.
pub fn plan_recording(request: &DecodeRequest<'_>) -> Result<Vec<Span>, SherpaError> {
    let find_cut = |from: usize, to: usize| quietest_cut(request.samples, from as i64, to as i64);
    let blocks = plan_blocks(&PlanInput {
        total_samples: request.samples.len(),
        sample_rate: request.sample_rate,
        segments: request.segments,
        policy: request.policy,
        find_cut: Some(&find_cut),
    });
    assert_within_hard_cap(
        &blocks,
        request.sample_rate,
        request.policy,
        request.model_id,
    )?;
    Ok(blocks)
}

/// Decode a recording block by block and join the trimmed transcripts.
pub fn decode_recording<R: StreamRecognizer>(
    recognizer: &R,
    request: &DecodeRequest<'_>,
) -> Result<DecodeResult, SherpaError> {
    let started = Instant::now();
    let blocks = plan_recording(request)?;
    let sample_rate = i32::try_from(request.sample_rate)
        .map_err(|_| SherpaError::Model("sample rate exceeds i32".to_string()))?;
    let mut parts: Vec<String> = Vec::new();
    for block in &blocks {
        let stream = recognizer.create_stream(request.hotwords)?;
        recognizer.accept_waveform(
            &stream,
            sample_rate,
            &request.samples[block.start..block.end],
        )?;
        recognizer.decode(&stream)?;
        let piece = recognizer.result_text(&stream)?.trim().to_string();
        if !piece.is_empty() {
            parts.push(piece);
        }
    }
    let speech_samples = request.segments.iter().fold(0usize, |total, region| {
        total.saturating_add(region.end.saturating_sub(region.start))
    });
    let total = request.samples.len();
    Ok(DecodeResult {
        text: parts.concat(),
        blocks: blocks.len(),
        audio_seconds: total as f64 / request.sample_rate as f64,
        speech_seconds: speech_samples.min(total) as f64 / request.sample_rate as f64,
        inference_seconds: started.elapsed().as_secs_f64(),
    })
}
