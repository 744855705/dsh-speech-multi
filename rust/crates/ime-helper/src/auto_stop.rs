//! Optional trailing-silence auto-stop for the IME.
//!
//! The recorder appends PCM to its WAV while recording. This small detector looks at complete
//! 20 ms frames of that growing stream and asks the session to stop once speech has been heard and
//! a quiet tail follows. It is deliberately conservative: silence before any speech never stops,
//! and an absolute floor keeps a silent room from ending a recording immediately.

/// Detector tuning.
#[derive(Debug, Clone, Copy, Default)]
pub struct AutoStopOptions {
    /// Recording rate; the recorder always negotiates 16 kHz.
    pub sample_rate: Option<u32>,
    /// Quiet time required after speech.
    pub min_silence_seconds: Option<f64>,
    /// RMS below this is treated as silence (PCM16 normalized to [-1, 1]).
    pub threshold: Option<f64>,
}

/// Frame-by-frame silence detector.
#[derive(Debug, Clone)]
pub struct SilenceAutoStop {
    frame_bytes: usize,
    min_silence_frames: usize,
    threshold: f64,
    pending: Vec<u8>,
    speech_seen: bool,
    silence_frames: usize,
}

impl SilenceAutoStop {
    /// Build a detector with the baseline defaults (16 kHz, 1.2 s quiet time, 0.004 RMS).
    #[must_use]
    pub fn new(options: AutoStopOptions) -> Self {
        let sample_rate = options.sample_rate.unwrap_or(16_000);
        let frame_seconds: f64 = 0.02;
        let frame_samples = (f64::from(sample_rate) * frame_seconds).round();
        let frame_bytes = if frame_samples.is_finite() && frame_samples > 0.0 {
            frame_samples as usize * 2
        } else {
            640
        };
        let min_silence_frames = (options.min_silence_seconds.unwrap_or(1.2) / frame_seconds)
            .round()
            .max(1.0) as usize;
        Self {
            frame_bytes: frame_bytes.max(2),
            min_silence_frames,
            threshold: options.threshold.unwrap_or(0.004),
            pending: Vec::new(),
            speech_seen: false,
            silence_frames: 0,
        }
    }

    /// Feed PCM16 little-endian mono bytes; partial frames are buffered.
    pub fn push(&mut self, pcm: &[u8]) -> bool {
        self.pending.extend_from_slice(pcm);
        while self.pending.len() >= self.frame_bytes {
            let mut sum = 0.0f64;
            let mut index = 0usize;
            while index + 1 < self.frame_bytes {
                let value = f64::from(i16::from_le_bytes([
                    self.pending[index],
                    self.pending[index + 1],
                ])) / 32_768.0;
                sum += value * value;
                index += 2;
            }
            self.pending.drain(0..self.frame_bytes);
            let samples = (self.frame_bytes / 2).max(1) as f64;
            let rms = (sum / samples).sqrt();
            if rms >= self.threshold {
                self.speech_seen = true;
                self.silence_frames = 0;
            } else if self.speech_seen {
                self.silence_frames += 1;
                if self.silence_frames >= self.min_silence_frames {
                    return true;
                }
            }
        }
        false
    }

    /// Whether at least one voiced frame was seen.
    #[must_use]
    pub fn heard_speech(&self) -> bool {
        self.speech_seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(frames: usize, amplitude: f64) -> Vec<u8> {
        let value = (amplitude * 32_767.0).round() as i16;
        let mut bytes = Vec::with_capacity(frames * 320 * 2);
        for _ in 0..frames * 320 {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn does_not_stop_on_silence_alone_and_stops_after_speech_then_quiet() {
        let mut detector = SilenceAutoStop::new(AutoStopOptions {
            min_silence_seconds: Some(0.1),
            threshold: Some(0.01),
            ..AutoStopOptions::default()
        });
        assert!(!detector.push(&pcm(20, 0.0)));
        assert!(!detector.heard_speech());
        assert!(!detector.push(&pcm(2, 0.2)));
        assert!(detector.heard_speech());
        assert!(detector.push(&pcm(10, 0.0)));
    }

    #[test]
    fn buffers_partial_frames_across_pushes() {
        let mut detector = SilenceAutoStop::new(AutoStopOptions {
            min_silence_seconds: Some(0.02),
            threshold: Some(0.01),
            ..AutoStopOptions::default()
        });
        let speech = pcm(1, 0.2);
        assert!(!detector.push(&speech[..10]));
        assert!(!detector.push(&speech[10..]));
        assert!(detector.heard_speech());
        let silence = pcm(1, 0.0);
        assert!(!detector.push(&silence[..5]));
        assert!(detector.push(&silence[5..]));
    }
}
