//! Kaldi-compatible log-mel frontend shared by both VAD detectors.
//!
//! Mirrors `src/vad/fbank.ts`: 16 kHz int16-scaled samples, 25 ms Povey window, 10 ms shift,
//! 512-point radix-2 FFT and 80 mel bins from 20 Hz to Nyquist.

/// Samples per second the models expect.
pub const FEATURE_SAMPLE_RATE: usize = 16_000;
/// Mel bins per frame.
pub const FEATURE_DIM: usize = 80;
const FRAME_LENGTH: usize = 400;
const FRAME_SHIFT: usize = 160;
const FFT_SIZE: usize = 512;
const BINS: usize = FFT_SIZE / 2 + 1;
const LOW_FREQ: f64 = 20.0;
const LOG_FLOOR: f64 = 1e-10;
const INT16_SCALE: f64 = 32_768.0;

/// Log-mel features of one recording.
#[derive(Debug, Clone, PartialEq)]
pub struct LogMel {
    /// `frames * FEATURE_DIM` values, frame-major.
    pub data: Vec<f32>,
    /// Number of frames.
    pub frames: usize,
}

#[allow(clippy::needless_range_loop)]
fn fft(real: &mut [f64], imag: &mut [f64]) {
    let n = real.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            real.swap(i, j);
            imag.swap(i, j);
        }
    }
    let mut length = 2usize;
    while length <= n {
        let angle = -2.0 * std::f64::consts::PI / length as f64;
        let half = length >> 1;
        let w_real = angle.cos();
        let w_imag = angle.sin();
        let mut start = 0usize;
        while start < n {
            let mut cur_real = 1.0f64;
            let mut cur_imag = 0.0f64;
            for k in 0..half {
                let a = start + k;
                let b = a + half;
                let t_real = real[b] * cur_real - imag[b] * cur_imag;
                let t_imag = real[b] * cur_imag + imag[b] * cur_real;
                real[b] = real[a] - t_real;
                imag[b] = imag[a] - t_imag;
                real[a] += t_real;
                imag[a] += t_imag;
                let next_real = cur_real * w_real - cur_imag * w_imag;
                cur_imag = cur_real * w_imag + cur_imag * w_real;
                cur_real = next_real;
            }
            start += length;
        }
        length <<= 1;
    }
}

#[allow(clippy::needless_range_loop)]
fn mel_filters(sample_rate: f64) -> Vec<f64> {
    let hz_to_mel = |hz: f64| 1127.0 * (1.0 + hz / 700.0).ln();
    let mel_to_hz = |mel: f64| 700.0 * ((mel / 1127.0).exp() - 1.0);
    let low_mel = hz_to_mel(LOW_FREQ);
    let high_mel = hz_to_mel(sample_rate / 2.0);
    let mut points = vec![0.0f64; FEATURE_DIM + 2];
    for (i, point) in points.iter_mut().enumerate() {
        *point = mel_to_hz(low_mel + (high_mel - low_mel) * i as f64 / (FEATURE_DIM + 1) as f64);
    }
    let mut matrix = vec![0.0f64; FEATURE_DIM * BINS];
    let frequencies: Vec<f64> = (0..BINS)
        .map(|bin| bin as f64 * sample_rate / FFT_SIZE as f64)
        .collect();
    for i in 0..FEATURE_DIM {
        let left = points[i];
        let centre = points[i + 1];
        let right = points[i + 2];
        for (bin, frequency) in frequencies.iter().enumerate() {
            let rising = (frequency - left) / (centre - left);
            let falling = (right - frequency) / (right - centre);
            matrix[i * BINS + bin] = rising.min(falling).max(0.0);
        }
    }
    matrix
}

fn povey_window() -> Vec<f64> {
    (0..FRAME_LENGTH)
        .map(|i| {
            let raised = 0.5
                - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (FRAME_LENGTH - 1) as f64).cos();
            raised.powf(0.85)
        })
        .collect()
}

/// Compute log-mel frames from samples in `[-1, 1]`.
#[allow(clippy::needless_range_loop)]
pub fn log_mel(samples: &[f32], sample_rate: usize) -> LogMel {
    let frames = if samples.len() < FRAME_LENGTH {
        0
    } else {
        1 + (samples.len() - FRAME_LENGTH) / FRAME_SHIFT
    };
    let mut data = vec![0.0f32; frames * FEATURE_DIM];
    if frames == 0 {
        return LogMel { data, frames };
    }
    let matrix = mel_filters(sample_rate as f64);
    let window = povey_window();
    let mut real = vec![0.0f64; FFT_SIZE];
    let mut imag = vec![0.0f64; FFT_SIZE];
    let mut power = vec![0.0f64; BINS];
    let mut emphasised = vec![0.0f64; samples.len()];
    emphasised[0] = f64::from(samples[0]) * INT16_SCALE;
    for i in 1..samples.len() {
        emphasised[i] =
            f64::from(samples[i]) * INT16_SCALE - 0.97 * (f64::from(samples[i - 1]) * INT16_SCALE);
    }
    for frame in 0..frames {
        let start = frame * FRAME_SHIFT;
        let mut mean = 0.0f64;
        for i in 0..FRAME_LENGTH {
            mean += emphasised[start + i];
        }
        mean /= FRAME_LENGTH as f64;
        for i in 0..FRAME_LENGTH {
            real[i] = (emphasised[start + i] - mean) * window[i];
            imag[i] = 0.0;
        }
        for i in FRAME_LENGTH..FFT_SIZE {
            real[i] = 0.0;
            imag[i] = 0.0;
        }
        fft(&mut real, &mut imag);
        for bin in 0..BINS {
            power[bin] = real[bin] * real[bin] + imag[bin] * imag[bin];
        }
        for mel in 0..FEATURE_DIM {
            let row = mel * BINS;
            let mut energy = 0.0f64;
            for bin in 0..BINS {
                energy += power[bin] * matrix[row + bin];
            }
            data[frame * FEATURE_DIM + mel] = energy.max(LOG_FLOOR).ln() as f32;
        }
    }
    LogMel { data, frames }
}

/// Normalise with a mean/inverse-deviation pair, in place.
pub fn apply_mean_scale(data: &mut [f32], means: &[f32], scales: &[f32]) {
    for offset in (0..data.len()).step_by(FEATURE_DIM) {
        for i in 0..FEATURE_DIM.min(data.len() - offset) {
            data[offset + i] =
                ((f64::from(data[offset + i]) - f64::from(means[i])) * f64::from(scales[i])) as f32;
        }
    }
}

/// Normalise by shift and scale, the form FunASR's `vad.mvn` uses.
pub fn apply_shift_scale(data: &mut [f32], shift: &[f32], scales: &[f32]) {
    let dim = shift.len().min(scales.len());
    if dim == 0 {
        return;
    }
    for offset in (0..data.len()).step_by(dim) {
        for i in 0..dim.min(data.len() - offset) {
            data[offset + i] =
                ((f64::from(data[offset + i]) + f64::from(shift[i])) * f64::from(scales[i])) as f32;
        }
    }
}

/// Stack `lfr_m` consecutive frames into one, repeating the first frame at the front.
#[allow(clippy::needless_range_loop)]
pub fn lfr(data: &[f32], frames: usize, lfr_m: usize) -> Vec<f32> {
    if lfr_m == 0 || frames == 0 {
        return Vec::new();
    }
    let pad = (lfr_m - 1) / 2;
    let mut out = vec![0.0f32; frames * FEATURE_DIM * lfr_m];
    for frame in 0..frames {
        let base = frame * FEATURE_DIM * lfr_m;
        for slot in 0..lfr_m {
            let source = frame as isize + slot as isize - pad as isize;
            let clamped = if source < 0 {
                0usize
            } else {
                (source as usize).min(frames - 1)
            };
            let from = clamped * FEATURE_DIM;
            if from + FEATURE_DIM <= data.len() {
                let to = base + slot * FEATURE_DIM;
                out[to..to + FEATURE_DIM].copy_from_slice(&data[from..from + FEATURE_DIM]);
            }
        }
    }
    out
}
