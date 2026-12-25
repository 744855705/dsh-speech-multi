//! One press's audio, from the announcement to the capture.

use crate::adpcm::{AdpcmDecoder, FrameAccumulator};
use crate::atvv::ControlEvent;
use crate::wav::encode_wav;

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
    decoder: AdpcmDecoder,
    frames: FrameAccumulator,
    episode: Option<OpenEpisode>,
    next_id: u64,
}

impl<S: EpisodeSink> VoiceEpisodes<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            frame_size: None,
            sample_rate: 16_000,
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
    }

    /// Forget everything without reporting it.
    pub fn reset(&mut self) {
        self.episode = None;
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
