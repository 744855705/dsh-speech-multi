//! Decoding windows for one recording, aligned with `src/chunking.ts`.

use serde::{Deserialize, Serialize};

use crate::error::AudioError;

/// A half-open sample range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// Per-model window policy.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkingPolicy {
    pub block_seconds: f64,
    pub min_block_seconds: f64,
    pub hard_cap_seconds: f64,
}

/// Analysis window used to look for a quiet cut, 100 ms at 16 kHz.
pub const CUT_WINDOW_SAMPLES: usize = 1600;

/// Inputs for one block plan.
pub struct PlanInput<'a> {
    pub total_samples: usize,
    pub sample_rate: usize,
    /// Speech regions from the voice-activity detector, ascending and non-overlapping.
    pub segments: &'a [Span],
    pub policy: &'a ChunkingPolicy,
    /// Finds a low-energy cut between two sample offsets; defaults to the built-in scan.
    pub find_cut: Option<&'a dyn Fn(usize, usize) -> usize>,
}

/// Split a recording into decoding windows.
///
/// A recording that fits the target window is never cut. Otherwise speech segments are packed in
/// order until the next one would overflow, and an over-long segment is cut at the injected
/// quietest 100 ms window.
pub fn plan_blocks(input: &PlanInput<'_>) -> Vec<Span> {
    let cap = (input.policy.block_seconds * input.sample_rate as f64)
        .floor()
        .max(0.0) as usize;
    let total = input.total_samples;
    if total == 0 {
        return Vec::new();
    }
    if total <= cap {
        return vec![Span {
            start: 0,
            end: total,
        }];
    }
    let whole = [Span {
        start: 0,
        end: total,
    }];
    let segments: &[Span] = if input.segments.is_empty() {
        &whole
    } else {
        input.segments
    };
    let mut pieces: Vec<Span> = Vec::new();
    for segment in segments {
        let start = segment.start.min(total);
        let end = segment.end.max(start).min(total);
        let mut cursor = start;
        while end.saturating_sub(cursor) > cap {
            let floor = cursor + ((cap as f64) * 0.8).floor() as usize;
            let proposed = match input.find_cut {
                Some(find_cut) => find_cut(floor, cursor + cap),
                None => floor,
            };
            let boundary = (cursor + cap).min((cursor + 1).max(proposed));
            pieces.push(Span {
                start: cursor,
                end: boundary,
            });
            if boundary <= cursor {
                break;
            }
            cursor = boundary;
        }
        if end > cursor {
            pieces.push(Span { start: cursor, end });
        }
    }
    let packed = pack(&pieces, cap);
    merge_tail(
        packed,
        cap,
        (input.policy.min_block_seconds * input.sample_rate as f64)
            .floor()
            .max(0.0) as usize,
    )
}

fn pack(pieces: &[Span], cap: usize) -> Vec<Span> {
    let mut blocks: Vec<Span> = Vec::new();
    for piece in pieces {
        let Some(last) = blocks.last_mut() else {
            blocks.push(*piece);
            continue;
        };
        if piece.end.saturating_sub(last.start) <= cap {
            last.end = piece.end;
            continue;
        }
        blocks.push(*piece);
    }
    blocks
}

fn merge_tail(mut blocks: Vec<Span>, cap: usize, min_samples: usize) -> Vec<Span> {
    if blocks.len() < 2 {
        return blocks;
    }
    let tail = blocks[blocks.len() - 1];
    let previous = blocks[blocks.len() - 2];
    let tail_length = tail.end.saturating_sub(tail.start);
    if tail_length >= min_samples {
        return blocks;
    }
    if previous
        .end
        .saturating_sub(previous.start)
        .saturating_add(tail_length)
        > cap
    {
        return blocks;
    }
    blocks.truncate(blocks.len() - 2);
    blocks.push(Span {
        start: previous.start,
        end: tail.end,
    });
    blocks
}

/// Find the quietest analysis window inside a range and return the offset just past it.
///
/// Bounds are clamped to the recording like the baseline JavaScript numbers; negative inputs are
/// accepted rather than rejected so the same fixture vectors can be replayed verbatim.
pub fn quietest_cut(samples: &[f32], from: i64, to: i64) -> usize {
    quietest_cut_with_window(samples, from, to, CUT_WINDOW_SAMPLES)
}

/// [`quietest_cut`] with an explicit analysis window width.
pub fn quietest_cut_with_window(samples: &[f32], from: i64, to: i64, window: usize) -> usize {
    let len = samples.len() as i64;
    let start = from.clamp(0, len);
    let limit = (start + 1).max(to.min(len));
    let step = i64::try_from(window).unwrap_or(i64::MAX).max(1);
    let mut best = limit;
    let mut lowest = f64::INFINITY;
    let mut cursor = start;
    while cursor < limit {
        let stop = (cursor + step).min(len);
        let width = (stop - cursor).max(1);
        let mut energy = 0.0f64;
        let mut index = cursor;
        while index < stop {
            let value = f64::from(samples[index as usize]);
            energy += value * value;
            index += 1;
        }
        let rms = (energy / width as f64).sqrt();
        if rms < lowest {
            lowest = rms;
            best = stop;
        }
        cursor += step;
    }
    (start + 1).max(best).min(limit) as usize
}

/// Reject a plan that would hand a family a window it cannot survive.
pub fn assert_within_hard_cap(
    blocks: &[Span],
    sample_rate: usize,
    policy: &ChunkingPolicy,
    model_id: &str,
) -> Result<(), AudioError> {
    let cap = policy.hard_cap_seconds * sample_rate as f64;
    for block in blocks {
        let length = block.end.saturating_sub(block.start);
        let seconds = length as f64 / sample_rate as f64;
        if length as f64 > cap {
            return Err(AudioError::HardCap(format!(
                "{model_id} window of {seconds:.1}s exceeds its {}s hard cap",
                policy.hard_cap_seconds
            )));
        }
    }
    Ok(())
}
