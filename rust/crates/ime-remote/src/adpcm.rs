//! IMA-ADPCM decoder and the frame accumulator for G9N9N audio notifications.

/// Step sizes indexed by the running step index.
const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Step-index deltas indexed by the low three bits of a nibble.
const INDEX_TABLE: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Running decoder state.
#[derive(Debug, Clone, Default)]
pub struct AdpcmDecoder {
    predictor: i32,
    step_index: i32,
}

impl AdpcmDecoder {
    /// A fresh decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset the state, as the remote's sync frame asks.
    pub fn reset(&mut self, predictor: i32, step_index: i32) {
        self.predictor = predictor.clamp(-32_768, 32_767);
        self.step_index = step_index.clamp(0, 88);
    }

    /// Decode one frame of nibbles, high nibble first.
    pub fn decode(&mut self, data: &[u8]) -> Vec<i16> {
        let mut out = Vec::with_capacity(data.len() * 2);
        for byte in data {
            out.push(self.nibble((byte >> 4) & 0x0f));
            out.push(self.nibble(byte & 0x0f));
        }
        out
    }

    fn nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE
            .get(self.step_index as usize)
            .copied()
            .unwrap_or(0);
        let mut difference = step >> 3;
        if nibble & 1 != 0 {
            difference += step >> 2;
        }
        if nibble & 2 != 0 {
            difference += step >> 1;
        }
        if nibble & 4 != 0 {
            difference += step;
        }
        if nibble & 8 != 0 {
            self.predictor -= difference;
        } else {
            self.predictor += difference;
        }
        self.predictor = self.predictor.clamp(-32_768, 32_767);
        let delta = INDEX_TABLE[(nibble & 7) as usize];
        self.step_index = (self.step_index + delta).clamp(0, 88);
        self.predictor as i16
    }
}

/// Collect encoded bytes into chunks the decoder can consume.
#[derive(Debug, Default)]
pub struct FrameAccumulator {
    pending: Vec<u8>,
}

impl FrameAccumulator {
    /// Feed one notification and return the chunks that can be decoded now.
    pub fn append(&mut self, data: &[u8], frame_size: usize) -> Vec<Vec<u8>> {
        if !(1..=512).contains(&frame_size) {
            return Vec::new();
        }
        self.pending.extend_from_slice(data);
        let mut chunks = Vec::new();
        loop {
            if self.pending.len() < 2 {
                break;
            }
            let even_len = self.pending.len() - (self.pending.len() % 2);
            let take = even_len.min(frame_size * 2);
            if take < 2 {
                break;
            }
            chunks.push(self.pending.drain(..take).collect());
        }
        chunks
    }

    /// Drop any partial frame.
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// How many bytes are waiting for the rest of their frame.
    pub fn pending_bytes(&self) -> usize {
        self.pending.len()
    }
}
