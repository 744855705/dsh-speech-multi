//! WAV decoding and encoding aligned with `src/runtime/wav.ts` and `encodeWave`.

use crate::error::AudioError;

/// Decoded mono 16 kHz PCM16 recording.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveData {
    /// Samples in `[-1, 1]`.
    pub samples: Vec<f32>,
    /// Samples per second; always 16 000 for accepted files.
    pub sample_rate: u32,
    /// Duration derived from the sample count.
    pub seconds: f64,
}

const MIN_DATA_BYTES: usize = 2;
const EXPECTED_SAMPLE_RATE: u32 = 16_000;

fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_i16_le(bytes: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

/// Decode a WAV buffer into mono samples.
///
/// Rejects non-RIFF/WAVE, non-PCM, non-16 kHz, non-mono, non-16-bit and malformed chunks
/// with the same messages as the baseline TypeScript implementation.
pub fn decode_wave(bytes: &[u8]) -> Result<WaveData, AudioError> {
    if bytes.len() < 44 {
        return Err(AudioError::Wave(
            "speech audio is too short to be a WAV file".to_string(),
        ));
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(AudioError::Wave(
            "speech audio is not a RIFF/WAVE file".to_string(),
        ));
    }
    let mut offset = 12usize;
    let mut sample_rate = 0u32;
    let mut channels = 0u32;
    let mut bits = 0u32;
    let mut data_offset: Option<usize> = None;
    let mut data_length = 0usize;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = read_u32_le(bytes, offset + 4) as usize;
        let body = offset + 8;
        if id == b"fmt " {
            if size < 16 || body + size > bytes.len() {
                return Err(AudioError::Wave(
                    "speech audio has a truncated fmt chunk".to_string(),
                ));
            }
            let format = read_u16_le(bytes, body);
            if format != 1 {
                return Err(AudioError::Wave(format!(
                    "speech audio must be uncompressed PCM, got format {format}"
                )));
            }
            channels = u32::from(read_u16_le(bytes, body + 2));
            sample_rate = read_u32_le(bytes, body + 4);
            bits = u32::from(read_u16_le(bytes, body + 14));
        } else if id == b"data" {
            data_offset = Some(body);
            data_length = size.min(bytes.len() - body);
        }
        offset = body + size + (size % 2);
    }
    if sample_rate == 0 || channels == 0 {
        return Err(AudioError::Wave(
            "speech audio has no fmt chunk".to_string(),
        ));
    }
    if sample_rate != EXPECTED_SAMPLE_RATE {
        return Err(AudioError::Wave(format!(
            "speech audio must be 16 kHz, got {sample_rate} Hz"
        )));
    }
    if channels != 1 {
        return Err(AudioError::Wave(format!(
            "speech audio must be mono, got {channels} channels"
        )));
    }
    if bits != 16 {
        return Err(AudioError::Wave(format!(
            "speech audio must be 16-bit PCM, got {bits}-bit"
        )));
    }
    let Some(data_offset) = data_offset else {
        return Err(AudioError::Wave(
            "speech audio has no data chunk".to_string(),
        ));
    };
    if data_length < MIN_DATA_BYTES {
        return Err(AudioError::Wave(
            "speech audio carries no samples".to_string(),
        ));
    }
    let count = data_length / 2;
    let mut samples = Vec::with_capacity(count);
    for index in 0..count {
        samples.push(f32::from(read_i16_le(bytes, data_offset + index * 2)) / 32768.0);
    }
    Ok(WaveData {
        samples,
        sample_rate,
        seconds: count as f64 / f64::from(sample_rate),
    })
}

/// Encode mono samples in `[-1, 1]` as a 16-bit PCM RIFF/WAVE file.
///
/// Mirrors `encodeWave` in `src/gpu/provider.ts`, including `Math.round`'s half-up rule for
/// negative values and a 32767 peak scale (not 32768).
pub fn encode_wave(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.wrapping_add(data_bytes as u32)).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&sample_rate.wrapping_mul(2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for sample in samples {
        let clamped = if sample.is_nan() {
            0.0
        } else {
            sample.clamp(-1.0, 1.0)
        };
        let scaled = f64::from(clamped) * 32767.0;
        let rounded = (scaled + 0.5).floor() as i16;
        out.extend_from_slice(&rounded.to_le_bytes());
    }
    out
}
