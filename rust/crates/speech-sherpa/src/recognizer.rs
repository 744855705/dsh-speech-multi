//! Safe RAII wrappers around the sherpa-onnx offline recognizer C API.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use crate::config::EngineSpec;
use crate::decode::StreamRecognizer;
use crate::error::SherpaError;
use crate::ffi::*;
use crate::loader::SherpaApi;

#[derive(Default)]
struct ConfigStrings {
    items: Vec<CString>,
}

impl ConfigStrings {
    fn add(&mut self, value: &str) -> Result<*const std::ffi::c_char, SherpaError> {
        let string = CString::new(value)?;
        let pointer = string.as_ptr();
        self.items.push(string);
        Ok(pointer)
    }
}

fn path_str(path: &Path) -> Result<&str, SherpaError> {
    path.to_str()
        .ok_or_else(|| SherpaError::Model(format!("path is not valid UTF-8: {}", path.display())))
}

fn prepare_config(
    spec: &EngineSpec,
) -> Result<(SherpaOnnxOfflineRecognizerConfig, ConfigStrings), SherpaError> {
    let mut strings = ConfigStrings::default();
    // SAFETY: sherpa-onnx documents that the recognizer config is zero-initialized before fields
    // are filled; every field is an integer, float, nested plain struct or raw pointer.
    let mut config: SherpaOnnxOfflineRecognizerConfig = unsafe { std::mem::zeroed() };
    config.feat_config.sample_rate = 16_000;
    config.feat_config.feature_dim = 80;
    config.model_config.tokens = strings.add(path_str(&spec.tokens)?)?;
    config.model_config.num_threads = spec.num_threads;
    config.model_config.debug = spec.debug;
    config.model_config.provider = strings.add(&spec.provider)?;
    if let Some(modeling_unit) = spec.modeling_unit.as_deref() {
        config.model_config.modeling_unit = strings.add(modeling_unit)?;
    }
    if let Some(transducer) = &spec.transducer {
        config.model_config.transducer.encoder = strings.add(path_str(&transducer.encoder)?)?;
        config.model_config.transducer.decoder = strings.add(path_str(&transducer.decoder)?)?;
        config.model_config.transducer.joiner = strings.add(path_str(&transducer.joiner)?)?;
    }
    if let Some(funasr) = &spec.funasr_nano {
        config.model_config.funasr_nano.encoder_adaptor =
            strings.add(path_str(&funasr.encoder_adaptor)?)?;
        config.model_config.funasr_nano.llm = strings.add(path_str(&funasr.llm)?)?;
        config.model_config.funasr_nano.embedding = strings.add(path_str(&funasr.embedding)?)?;
        config.model_config.funasr_nano.tokenizer = strings.add(path_str(&funasr.tokenizer)?)?;
        if let Some(hotwords) = funasr.hotwords.as_deref() {
            config.model_config.funasr_nano.hotwords = strings.add(hotwords)?;
        }
    }
    if let Some(decoding_method) = spec.decoding_method.as_deref() {
        config.decoding_method = strings.add(decoding_method)?;
    }
    if let Some(max_active_paths) = spec.max_active_paths {
        config.max_active_paths = max_active_paths;
    }
    Ok((config, strings))
}

/// RAII owner of a `SherpaOnnxOfflineRecognizer`.
pub struct OfflineRecognizer {
    api: Arc<SherpaApi>,
    handle: *const SherpaOnnxOfflineRecognizer,
}

impl OfflineRecognizer {
    /// Create a recognizer from a resolved family specification.
    pub fn create(api: Arc<SherpaApi>, spec: &EngineSpec) -> Result<Self, SherpaError> {
        let (config, _strings) = prepare_config(spec)?;
        // SAFETY: `api` owns the loaded library and function table; `_strings` keeps every C
        // string alive for the duration of the call and the handle is null-checked before use.
        let handle = unsafe { (api.create_offline_recognizer)(&config) };
        if handle.is_null() {
            return Err(SherpaError::NullHandle(
                "offline recognizer (check model and token files)".to_string(),
            ));
        }
        Ok(Self { api, handle })
    }

    /// Create a decoding stream, optionally with per-stream hotwords.
    pub fn create_stream(&self, hotwords: Option<&str>) -> Result<OfflineStream, SherpaError> {
        let handle = match hotwords {
            Some(hotwords) => {
                let text = CString::new(hotwords)?;
                // SAFETY: the recognizer handle is valid and `text` outlives the call.
                unsafe {
                    (self.api.create_offline_stream_with_hotwords)(self.handle, text.as_ptr())
                }
            }
            None => {
                // SAFETY: the recognizer handle is valid.
                unsafe { (self.api.create_offline_stream)(self.handle) }
            }
        };
        if handle.is_null() {
            return Err(SherpaError::NullHandle("offline stream".to_string()));
        }
        Ok(OfflineStream {
            api: Arc::clone(&self.api),
            handle,
        })
    }

    /// Decode one stream.
    pub fn decode(&self, stream: &OfflineStream) -> Result<(), SherpaError> {
        // SAFETY: both handles are valid; decode mutates only the stream's decoding state.
        unsafe {
            (self.api.decode_offline_stream)(self.handle, stream.handle);
        }
        Ok(())
    }

    /// Read the text of one decoded stream.
    pub fn result_text(&self, stream: &OfflineStream) -> Result<String, SherpaError> {
        // SAFETY: the stream handle is valid; the returned result is owned by the caller and
        // wrapped in `OfflineResult` which destroys it on drop.
        let handle = unsafe { (self.api.get_offline_stream_result)(stream.handle) };
        if handle.is_null() {
            return Ok(String::new());
        }
        let result = OfflineResult {
            api: Arc::clone(&self.api),
            handle,
        };
        result.text()
    }
}

impl Drop for OfflineRecognizer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` came from `create_offline_recognizer` and is destroyed exactly once.
            unsafe {
                (self.api.destroy_offline_recognizer)(self.handle);
            }
        }
    }
}

/// RAII owner of a `SherpaOnnxOfflineStream`.
pub struct OfflineStream {
    api: Arc<SherpaApi>,
    handle: *const SherpaOnnxOfflineStream,
}

impl OfflineStream {
    /// Feed the complete utterance to the stream.
    pub fn accept_waveform(&self, sample_rate: i32, samples: &[f32]) -> Result<(), SherpaError> {
        let count = i32::try_from(samples.len())
            .map_err(|_| SherpaError::Model("audio block exceeds i32 sample count".to_string()))?;
        let pointer = if samples.is_empty() {
            ptr::null()
        } else {
            samples.as_ptr()
        };
        // SAFETY: the stream handle is valid, `samples` stays alive for the call and `count`
        // matches its length.
        unsafe {
            (self.api.accept_waveform_offline)(self.handle, sample_rate, pointer, count);
        }
        Ok(())
    }
}

impl Drop for OfflineStream {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` came from `create_offline_stream` and is destroyed exactly once.
            unsafe {
                (self.api.destroy_offline_stream)(self.handle);
            }
        }
    }
}

/// RAII owner of a `SherpaOnnxOfflineRecognizerResult`.
pub struct OfflineResult {
    api: Arc<SherpaApi>,
    handle: *const SherpaOnnxOfflineRecognizerResult,
}

impl OfflineResult {
    /// Copy the recognized text out of the result.
    pub fn text(&self) -> Result<String, SherpaError> {
        // SAFETY: `handle` is a non-null result owned by this guard for its lifetime.
        let pointer = unsafe { (*self.handle).text };
        if pointer.is_null() {
            return Ok(String::new());
        }
        // SAFETY: `text` is a NUL-terminated string owned by the result.
        let text = unsafe { CStr::from_ptr(pointer) };
        text.to_str().map(ToOwned::to_owned).map_err(|error| {
            SherpaError::Model(format!("sherpa-onnx returned non-UTF-8 text: {error}"))
        })
    }
}

impl Drop for OfflineResult {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` came from `get_offline_stream_result` and is destroyed once.
            unsafe {
                (self.api.destroy_offline_recognizer_result)(self.handle);
            }
        }
    }
}

impl StreamRecognizer for OfflineRecognizer {
    type Stream = OfflineStream;

    fn create_stream(&self, hotwords: Option<&str>) -> Result<Self::Stream, SherpaError> {
        OfflineRecognizer::create_stream(self, hotwords)
    }

    fn accept_waveform(
        &self,
        stream: &Self::Stream,
        sample_rate: i32,
        samples: &[f32],
    ) -> Result<(), SherpaError> {
        stream.accept_waveform(sample_rate, samples)
    }

    fn decode(&self, stream: &Self::Stream) -> Result<(), SherpaError> {
        OfflineRecognizer::decode(self, stream)
    }

    fn result_text(&self, stream: &Self::Stream) -> Result<String, SherpaError> {
        OfflineRecognizer::result_text(self, stream)
    }
}
