//! Canonical 16-bit mono PCM WAV encoder/decoder.

const BYTES_PER_SAMPLE: usize = 2;

/// Encode samples as a canonical WAV file.
pub fn encode_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = samples.len() * BYTES_PER_SAMPLE;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * BYTES_PER_SAMPLE as u32).to_le_bytes());
    out.extend_from_slice(&(BYTES_PER_SAMPLE as u16).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Read a canonical WAV back.
pub fn decode_wav(file: &[u8]) -> Option<(Vec<i16>, u32)> {
    if file.len() < 44 {
        return None;
    }
    if &file[0..4] != b"RIFF" || &file[8..12] != b"WAVE" || &file[36..40] != b"data" {
        return None;
    }
    let read_u32 = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = file.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    };
    let sample_rate = read_u32(24)?;
    let data_bytes = read_u32(40)? as usize;
    let count = data_bytes / BYTES_PER_SAMPLE;
    if 44 + count * BYTES_PER_SAMPLE > file.len() {
        return None;
    }
    let mut samples = Vec::with_capacity(count);
    for index in 0..count {
        let at = 44 + index * BYTES_PER_SAMPLE;
        let bytes: [u8; 2] = file.get(at..at + 2)?.try_into().ok()?;
        samples.push(i16::from_le_bytes(bytes));
    }
    Some((samples, sample_rate))
}
