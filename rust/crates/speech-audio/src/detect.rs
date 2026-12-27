//! Neural voice-activity detection backed by native ONNX Runtime (`ort`, `load-dynamic`).
//!
//! Ports `src/vad/detect.ts`: FSMN-VAD uses 400-dim LFR frames and four recurrent cache
//! groups (eight cache tensors in the exported graph), while FireRedVAD is stateless on
//! 80-dim frames. Missing or failing detectors fall back FSMN -> FireRed -> energy.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use ort::session::Session;
use ort::value::{DynTensor, Tensor};
use serde::Deserialize;

use crate::chunking::Span;
use crate::error::AudioError;
use crate::fbank::{
    apply_mean_scale, apply_shift_scale, lfr, log_mel, FEATURE_DIM, FEATURE_SAMPLE_RATE,
};
use crate::ort_runtime::ensure_ort_environment;
use crate::vad::{detect_speech, VadOptions};

/// Frame advance of the shared frontend.
pub const FRAME_SECONDS: f64 = 0.01;
/// FSMN recurrent cache width.
pub const FSMN_CACHE_DIM: usize = 19;
/// Frames per inference call; keeps the recurrent state small and the graph happy.
pub const FSMN_CHUNK: usize = 200;
const FSMN_CACHE_SHAPE: [i64; 4] = [1, 128, FSMN_CACHE_DIM as i64, 1];

/// Detection settings carried from the plugin configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectionOptions {
    pub threshold: f32,
    pub min_silence_seconds: f64,
    pub min_speech_seconds: f64,
    pub max_speech_seconds: f64,
    pub threads: i32,
}

/// FunASR `vad.mvn` normalisation vectors.
#[derive(Debug, Clone, PartialEq)]
pub struct Mvn {
    pub shift: Vec<f32>,
    pub scale: Vec<f32>,
}

fn ort_error(error: impl std::fmt::Display) -> AudioError {
    AudioError::Ort(error.to_string())
}

fn read_text(path: &Path) -> Result<String, AudioError> {
    fs::read_to_string(path).map_err(|source| AudioError::Io {
        path: path.display().to_string(),
        source,
    })
}

/// Read FunASR's `vad.mvn`, which stores add-shift and rescale vectors as bracketed lists.
pub fn parse_mvn(text: &str) -> Result<Mvn, AudioError> {
    fn grab(text: &str, tag: &str) -> Result<Vec<f32>, AudioError> {
        let needle = format!("<{tag}>");
        let at = text
            .find(&needle)
            .ok_or_else(|| AudioError::Mvn(format!("vad.mvn is missing <{tag}>")))?;
        let rest = &text[at..];
        let open = rest
            .find('[')
            .ok_or_else(|| AudioError::Mvn(format!("vad.mvn has no values after <{tag}>")))?;
        let after_open = &rest[open + 1..];
        let close = after_open
            .find(']')
            .ok_or_else(|| AudioError::Mvn(format!("vad.mvn has no values after <{tag}>")))?;
        let inside = after_open[..close].trim();
        let mut values = Vec::new();
        for token in inside.split_whitespace() {
            let value = token.parse::<f32>().map_err(|error| {
                AudioError::Mvn(format!("vad.mvn has an invalid number `{token}`: {error}"))
            })?;
            values.push(value);
        }
        Ok(values)
    }
    Ok(Mvn {
        shift: grab(text, "AddShift")?,
        scale: grab(text, "Rescale")?,
    })
}

/// Turn per-frame speech flags into sample spans shared by both detectors.
pub fn spans_from_flags(speech: &[bool], options: &DetectionOptions) -> Vec<Span> {
    let min_silence_frames =
        ((options.min_silence_seconds / FRAME_SECONDS).round() as isize).max(1) as usize;
    let min_speech_frames =
        ((options.min_speech_seconds / FRAME_SECONDS).round() as isize).max(1) as usize;
    let max_frames =
        ((options.max_speech_seconds / FRAME_SECONDS).round() as isize).max(1) as usize;
    let mut regions: Vec<Span> = Vec::new();
    let mut push = |from: usize, to: usize| {
        if to < from || to - from < min_speech_frames {
            return;
        }
        let mut begin = from;
        while to.saturating_sub(begin) > max_frames {
            regions.push(Span {
                start: begin * 160,
                end: (begin + max_frames) * 160,
            });
            begin += max_frames;
        }
        regions.push(Span {
            start: begin * 160,
            end: to * 160,
        });
    };
    let mut start: isize = -1;
    let mut silence = 0usize;
    for (frame, voiced) in speech.iter().enumerate() {
        if *voiced {
            if start < 0 {
                start = frame as isize;
            }
            silence = 0;
        } else if start >= 0 {
            silence += 1;
            if silence >= min_silence_frames {
                push(start as usize, frame + 1 - silence);
                start = -1;
                silence = 0;
            }
        }
    }
    if start >= 0 {
        push(start as usize, speech.len());
    }
    regions
}

/// FSMN-VAD: LFR-stacked frames, eight recurrent caches (four cache groups), speech when the
/// silence score stays below the threshold.
pub struct FsmnVad {
    session: Session,
    mvn: Mvn,
    width: usize,
    output_name: String,
    cache_inputs: Vec<(String, usize, Option<String>)>,
}

impl FsmnVad {
    /// Load `fsmn.onnx` and `vad.mvn` from `model_dir`.
    pub fn load(
        model_dir: &Path,
        library_dir: Option<&Path>,
        threads: i32,
    ) -> Result<Self, AudioError> {
        let environment = ensure_ort_environment(library_dir)?;
        let mvn = parse_mvn(&read_text(&model_dir.join("vad.mvn"))?)?;
        if mvn.shift.is_empty()
            || mvn.shift.len() != mvn.scale.len()
            || mvn.shift.len() % FEATURE_DIM != 0
        {
            return Err(AudioError::Detector(
                "vad.mvn AddShift/Rescale dimensions must match and be a multiple of 80"
                    .to_string(),
            ));
        }
        let model_path = model_dir.join("fsmn.onnx");
        let mut builder = Session::builder(environment).map_err(ort_error)?;
        if threads > 0 {
            builder = builder
                .with_intra_threads(threads as usize)
                .map_err(ort_error)?;
        }
        let session = builder.commit_from_file(&model_path).map_err(ort_error)?;
        let mut cache_inputs = Vec::new();
        let output_names: Vec<String> = session
            .outputs()
            .iter()
            .map(|outlet| outlet.name().to_string())
            .collect();
        for input in session.inputs() {
            let name = input.name();
            if let Some(index) = name
                .strip_prefix("in_cache")
                .and_then(|suffix| suffix.parse::<usize>().ok())
            {
                let output_name = format!("out_cache{index}");
                let matched = output_names
                    .iter()
                    .find(|candidate| *candidate == &output_name)
                    .cloned();
                cache_inputs.push((name.to_string(), index, matched));
            }
        }
        let output_name = output_names
            .first()
            .cloned()
            .ok_or_else(|| AudioError::Detector("fsmn.onnx exposes no outputs".to_string()))?;
        Ok(Self {
            session,
            width: mvn.shift.len(),
            mvn,
            output_name,
            cache_inputs,
        })
    }

    /// Detect speech regions on one recording.
    pub fn detect(
        &mut self,
        samples: &[f32],
        options: &DetectionOptions,
    ) -> Result<Vec<Span>, AudioError> {
        let mel = log_mel(samples, FEATURE_SAMPLE_RATE);
        if mel.frames == 0 {
            return Ok(Vec::new());
        }
        let lfr_m = self.width / FEATURE_DIM;
        let mut stacked = lfr(&mel.data, mel.frames, lfr_m);
        apply_shift_scale(&mut stacked, &self.mvn.shift, &self.mvn.scale);
        let mut caches: Vec<(Vec<i64>, Vec<f32>)> = self
            .cache_inputs
            .iter()
            .map(|_| {
                (
                    FSMN_CACHE_SHAPE.to_vec(),
                    vec![0.0f32; 128 * FSMN_CACHE_DIM],
                )
            })
            .collect();
        let mut silence: Vec<f32> = Vec::with_capacity(mel.frames);
        let mut offset = 0usize;
        while offset < mel.frames {
            let take = FSMN_CHUNK.min(mel.frames - offset);
            let chunk = stacked[offset * self.width..(offset + take) * self.width].to_vec();
            let mut feeds: HashMap<&str, DynTensor> = HashMap::new();
            let speech = Tensor::from_array((vec![1i64, take as i64, self.width as i64], chunk))
                .map_err(ort_error)?;
            feeds.insert("speech", speech.upcast());
            for (slot, (name, _, _)) in self.cache_inputs.iter().enumerate() {
                let (dims, data) = &caches[slot];
                let tensor = Tensor::from_array((dims.clone(), data.clone())).map_err(ort_error)?;
                feeds.insert(name.as_str(), tensor.upcast());
            }
            let outputs = self.session.run(feeds).map_err(ort_error)?;
            let (shape, logits) = outputs[self.output_name.as_str()]
                .try_extract_tensor::<f32>()
                .map_err(ort_error)?;
            let stride = shape.get(2).copied().unwrap_or(1).max(0) as usize;
            for frame in 0..take {
                let index = frame * stride;
                silence.push(logits.get(index).copied().unwrap_or(0.0));
            }
            for (slot, (_, _, output_name)) in self.cache_inputs.iter().enumerate() {
                let Some(output_name) = output_name.as_deref() else {
                    continue;
                };
                let Some(value) = outputs.get(output_name) else {
                    continue;
                };
                let (shape, data) = value.try_extract_tensor::<f32>().map_err(ort_error)?;
                caches[slot] = (shape.to_vec(), data.to_vec());
            }
            offset += take;
        }
        let flags: Vec<bool> = silence
            .iter()
            .map(|value| *value < options.threshold)
            .collect();
        Ok(spans_from_flags(&flags, options))
    }
}

#[derive(Debug, Deserialize)]
struct FireRedCmvn {
    means: Vec<f32>,
    inverse_std_variances: Vec<f32>,
}

/// FireRedVAD: stateless, one pass over the whole utterance, speech when the score is high.
pub struct FireRedVad {
    session: Session,
    means: Vec<f32>,
    scales: Vec<f32>,
    input_name: String,
    output_name: String,
}

impl FireRedVad {
    /// Load `firered.onnx` and `cmvn.json` from `model_dir`.
    pub fn load(
        model_dir: &Path,
        library_dir: Option<&Path>,
        threads: i32,
    ) -> Result<Self, AudioError> {
        let environment = ensure_ort_environment(library_dir)?;
        let cmvn_path = model_dir.join("cmvn.json");
        let cmvn_text = read_text(&cmvn_path)?;
        let cmvn: FireRedCmvn =
            serde_json::from_str(&cmvn_text).map_err(|source| AudioError::Json {
                path: cmvn_path.display().to_string(),
                source,
            })?;
        if cmvn.means.len() != FEATURE_DIM || cmvn.inverse_std_variances.len() != FEATURE_DIM {
            return Err(AudioError::Detector(format!(
                "cmvn.json means/inverse_std_variances must each have {FEATURE_DIM} values"
            )));
        }
        let model_path = model_dir.join("firered.onnx");
        let mut builder = Session::builder(environment).map_err(ort_error)?;
        if threads > 0 {
            builder = builder
                .with_intra_threads(threads as usize)
                .map_err(ort_error)?;
        }
        let session = builder.commit_from_file(&model_path).map_err(ort_error)?;
        let input_name = session
            .inputs()
            .first()
            .map(|outlet| outlet.name().to_string())
            .ok_or_else(|| AudioError::Detector("firered.onnx exposes no inputs".to_string()))?;
        let output_name = session
            .outputs()
            .first()
            .map(|outlet| outlet.name().to_string())
            .ok_or_else(|| AudioError::Detector("firered.onnx exposes no outputs".to_string()))?;
        Ok(Self {
            session,
            means: cmvn.means,
            scales: cmvn.inverse_std_variances,
            input_name,
            output_name,
        })
    }

    /// Detect speech regions on one recording.
    pub fn detect(
        &mut self,
        samples: &[f32],
        options: &DetectionOptions,
    ) -> Result<Vec<Span>, AudioError> {
        let mut mel = log_mel(samples, FEATURE_SAMPLE_RATE);
        if mel.frames == 0 {
            return Ok(Vec::new());
        }
        apply_mean_scale(&mut mel.data, &self.means, &self.scales);
        let frames = mel.frames;
        let mut feeds: HashMap<&str, DynTensor> = HashMap::new();
        let input = Tensor::from_array((vec![1i64, frames as i64, FEATURE_DIM as i64], mel.data))
            .map_err(ort_error)?;
        feeds.insert(self.input_name.as_str(), input.upcast());
        let outputs = self.session.run(feeds).map_err(ort_error)?;
        let (shape, scores) = outputs[self.output_name.as_str()]
            .try_extract_tensor::<f32>()
            .map_err(ort_error)?;
        let stride = shape.get(2).copied().unwrap_or(1).max(0) as usize;
        let mut flags = Vec::with_capacity(frames);
        for frame in 0..frames {
            let score = scores.get(frame * stride).copied().unwrap_or(0.0);
            flags.push(score > options.threshold);
        }
        Ok(spans_from_flags(&flags, options))
    }
}

/// Detect speech regions, preferring FSMN then FireRedVAD then the energy detector.
pub fn detect_regions(
    samples: &[f32],
    sample_rate: usize,
    vad_directory: Option<&Path>,
    library_dir: Option<&Path>,
    options: &DetectionOptions,
) -> Vec<Span> {
    let energy = || {
        detect_speech(
            samples,
            sample_rate,
            &VadOptions {
                min_speech_seconds: Some(options.min_speech_seconds),
                min_gap_seconds: None,
            },
        )
    };
    let Some(directory) = vad_directory else {
        return energy();
    };
    if sample_rate != FEATURE_SAMPLE_RATE {
        return energy();
    }
    if let Some(regions) = fsmn_regions(samples, directory, library_dir, options) {
        return regions;
    }
    if let Some(regions) = firered_regions(samples, directory, library_dir, options) {
        return regions;
    }
    energy()
}

fn fsmn_regions(
    samples: &[f32],
    directory: &Path,
    library_dir: Option<&Path>,
    options: &DetectionOptions,
) -> Option<Vec<Span>> {
    let mut vad = FsmnVad::load(directory, library_dir, options.threads).ok()?;
    let regions = vad.detect(samples, options).ok()?;
    if regions.is_empty() {
        None
    } else {
        Some(regions)
    }
}

fn firered_regions(
    samples: &[f32],
    directory: &Path,
    library_dir: Option<&Path>,
    options: &DetectionOptions,
) -> Option<Vec<Span>> {
    let mut vad = FireRedVad::load(directory, library_dir, options.threads).ok()?;
    let regions = vad.detect(samples, options).ok()?;
    if regions.is_empty() {
        None
    } else {
        Some(regions)
    }
}
