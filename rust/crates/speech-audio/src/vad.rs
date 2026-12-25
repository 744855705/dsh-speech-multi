//! Energy-based speech detection aligned with `src/vad.ts`.

use serde::{Deserialize, Serialize};

use crate::chunking::Span;

/// Analysis frame, 20 ms at 16 kHz.
pub const FRAME_SAMPLES: usize = 320;
/// Regions shorter than this are treated as clicks.
pub const MIN_SPEECH_SECONDS: f64 = 0.2;
/// Silence shorter than this does not end a region.
pub const MIN_GAP_SECONDS: f64 = 0.5;
/// Fraction of the loud-to-quiet range treated as the speech threshold.
pub const THRESHOLD_RATIO: f64 = 0.18;
/// Never treat anything below this RMS as speech, whatever the percentiles say.
pub const ABSOLUTE_FLOOR: f64 = 0.004;

/// Detection tuning; `None` falls back to the module defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VadOptions {
    pub min_speech_seconds: Option<f64>,
    pub min_gap_seconds: Option<f64>,
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let raw = ((sorted.len() - 1) as f64 * fraction).round();
    let index = (raw.max(0.0) as usize).min(sorted.len() - 1);
    sorted[index]
}

/// Split a recording into speech regions.
pub fn detect_speech(samples: &[f32], sample_rate: usize, options: &VadOptions) -> Vec<Span> {
    let frame = ((sample_rate as f64) * 0.02).round().max(1.0) as usize;
    let frames = samples.len() / frame;
    if frames == 0 {
        return Vec::new();
    }
    let mut energy = vec![0.0f64; frames];
    for (index, slot) in energy.iter_mut().enumerate() {
        let start = index * frame;
        let total: f64 = samples[start..start + frame]
            .iter()
            .map(|value| {
                let value = f64::from(*value);
                value * value
            })
            .sum();
        *slot = (total / frame as f64).sqrt();
    }
    let mut sorted = energy.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let quiet = percentile(&sorted, 0.1);
    let loud = percentile(&sorted, 0.9);
    let threshold = ABSOLUTE_FLOOR.max(quiet + (loud - quiet) * THRESHOLD_RATIO);
    let min_speech_frames = ((options.min_speech_seconds.unwrap_or(MIN_SPEECH_SECONDS) / 0.02)
        .round() as isize)
        .max(1) as usize;
    let gap_frames = ((options.min_gap_seconds.unwrap_or(MIN_GAP_SECONDS) / 0.02).round() as isize)
        .max(1) as usize;
    let mut regions: Vec<Span> = Vec::new();
    let mut start: isize = -1;
    let mut silence = 0usize;
    for (index, value) in energy.iter().enumerate() {
        let voiced = *value >= threshold;
        if voiced {
            if start < 0 {
                start = index as isize;
            }
            silence = 0;
            continue;
        }
        if start < 0 {
            continue;
        }
        silence += 1;
        if silence < gap_frames {
            continue;
        }
        push_region(
            &mut regions,
            start as usize,
            index + 1 - silence,
            frame,
            min_speech_frames,
        );
        start = -1;
        silence = 0;
    }
    if start >= 0 {
        push_region(
            &mut regions,
            start as usize,
            frames,
            frame,
            min_speech_frames,
        );
    }
    regions
}

fn push_region(
    regions: &mut Vec<Span>,
    start_frame: usize,
    end_frame: usize,
    frame: usize,
    min_frames: usize,
) {
    if end_frame < start_frame || end_frame - start_frame < min_frames {
        return;
    }
    regions.push(Span {
        start: start_frame * frame,
        end: end_frame * frame,
    });
}
