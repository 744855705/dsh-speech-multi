//! One press's audio, from the announcement to the capture.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::adpcm::{AdpcmDecoder, FrameAccumulator};
use crate::atvv::ControlEvent;
use crate::wav::encode_wav;

const MIN_STOP_GRACE_MS: u64 = 300;

/// Time source for the stop grace window, injectable for tests.
pub type VoiceClock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Why an episode ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeEnd {
    Remote,
    Superseded,
    Ended,
}

/// One finished utterance.
#[derive(Debug, Clone, PartialEq)]
pub struct FinishedEpisode {
    pub id: u64,
    pub wav: Vec<u8>,
    pub seconds: f64,
    pub reason: EpisodeEnd,
}

/// What the state machine reports.
pub trait EpisodeSink {
    fn on_start(&mut self, id: u64);
    fn on_capture(&mut self, episode: FinishedEpisode);
    fn on_empty(&mut self, id: u64);
}

struct OpenEpisode {
    id: u64,
    session: Option<u8>,
    chunks: Vec<Vec<i16>>,
    samples: usize,
}

/// Turn a firmware's frames into numbered episodes.
pub struct VoiceEpisodes<S: EpisodeSink> {
    sink: S,
    frame_size: Option<usize>,
    sample_rate: u32,
    stop_delay_ms: u64,
    last_remote_stop: Option<Instant>,
    clock: VoiceClock,
    decoder: AdpcmDecoder,
    frames: FrameAccumulator,
    episode: Option<OpenEpisode>,
    next_id: u64,
}

impl<S: EpisodeSink> VoiceEpisodes<S> {
    pub fn new(sink: S) -> Self {
        Self::with_clock(sink, Arc::new(Instant::now))
    }

    pub fn with_clock(sink: S, clock: VoiceClock) -> Self {
        Self {
            sink,
            frame_size: None,
            sample_rate: 16_000,
            stop_delay_ms: 0,
            last_remote_stop: None,
            clock,
            decoder: AdpcmDecoder::new(),
            frames: FrameAccumulator::default(),
            episode: None,
            next_id: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.episode.is_some()
    }

    pub fn set_capabilities(&mut self, frame_size: Option<usize>, sample_rate: u32) {
        self.frame_size = frame_size;
        self.sample_rate = sample_rate;
    }

    pub fn set_stop_delay_ms(&mut self, stop_delay_ms: u64) {
        self.stop_delay_ms = stop_delay_ms;
    }

    fn stop_grace(&self) -> Duration {
        let grace = self.stop_delay_ms.saturating_add(100).max(MIN_STOP_GRACE_MS);
        Duration::from_millis(grace)
    }

    fn within_stop_grace(&self) -> bool {
        let Some(stopped_at) = self.last_remote_stop else {
            return false;
        };
        let elapsed = (self.clock)().saturating_duration_since(stopped_at);
        elapsed < self.stop_grace()
    }

    pub fn accept(&mut self, event: ControlEvent) {
        match event {
            ControlEvent::AudioStart { session_id } => self.press(session_id),
            ControlEvent::AudioStop { session_id } => self.release(session_id),
            ControlEvent::Sync {
                predictor,
                step_index,
            } => self.decoder.reset(predictor as i32, step_index as i32),
            ControlEvent::Unknown { .. } => {}
        }
    }

    pub fn audio(&mut self, data: &[u8]) {
        if self.episode.is_none() {
            if self.within_stop_grace() {
                return;
            }
            self.start_episode(None);
        }
        let Some(frame_size) = self.frame_size else {
            return;
        };
        let frames = self.frames.append(data, frame_size);
        if frames.is_empty() {
            return;
        }
        if let Some(episode) = self.episode.as_mut() {
            for frame in frames {
                let pcm = self.decoder.decode(&frame);
                episode.samples += pcm.len();
                episode.chunks.push(pcm);
            }
        }
    }

    /// The link is gone: hand over what arrived.
    pub fn link_ended(&mut self) {
        self.close(EpisodeEnd::Ended);
        self.last_remote_stop = None;
    }

    /// Forget everything without reporting it.
    pub fn reset(&mut self) {
        self.episode = None;
        self.last_remote_stop = None;
        self.decoder = AdpcmDecoder::new();
        self.frames.reset();
    }

    fn press(&mut self, session: Option<u8>) {
        if let Some(current) = self.episode.as_mut() {
            if current.session.is_none() {
                current.session = session;
                return;
            }
            if session.is_some() && session == current.session {
                return;
            }
            self.close(EpisodeEnd::Superseded);
        }
        self.start_episode(session);
    }

    fn release(&mut self, session: Option<u8>) {
        if let Some(session) = session {
            let Some(current) = self.episode.as_ref() else {
                return;
            };
            if current.session.is_some() && current.session != Some(session) {
                return;
            }
            self.close(EpisodeEnd::Remote);
            return;
        }
        self.close(EpisodeEnd::Remote);
    }

    fn start_episode(&mut self, session: Option<u8>) {
        self.next_id += 1;
        let id = self.next_id;
        self.last_remote_stop = None;
        self.episode = Some(OpenEpisode {
            id,
            session,
            chunks: Vec::new(),
            samples: 0,
        });
        self.decoder = AdpcmDecoder::new();
        self.frames.reset();
        self.sink.on_start(id);
    }

    fn close(&mut self, reason: EpisodeEnd) {
        let Some(episode) = self.episode.take() else {
            return;
        };
        if reason == EpisodeEnd::Remote {
            self.last_remote_stop = Some((self.clock)());
        }
        let count = episode.samples;
        let mut merged = Vec::with_capacity(count);
        for chunk in &episode.chunks {
            merged.extend_from_slice(chunk);
        }
        self.frames.reset();
        if count == 0 {
            self.sink.on_empty(episode.id);
            return;
        }
        let wav = encode_wav(&merged, self.sample_rate);
        self.sink.on_capture(FinishedEpisode {
            id: episode.id,
            wav,
            seconds: count as f64 / self.sample_rate as f64,
            reason,
        });
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }
}
