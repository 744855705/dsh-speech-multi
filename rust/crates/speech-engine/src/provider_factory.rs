//! Builds the engine provider implementation for one resolved descriptor.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use speech_crisp::{
    MimoProvider, MimoProviderOptions, XasrProvider, XasrProviderOptions, MIMO_MODELS, XASR_MODELS,
};
use speech_gpu::{find_gpu_model, GpuProvider, GpuProviderOptions};
use speech_protocol::{AssetManifest, CancellationToken, HostFacts, SharedConfig};

use crate::catalog::{onnx_model, ResolvedProvider};
use crate::onnx_provider::{OnnxProvider, OnnxProviderOptions};
use crate::{ProviderFailure, StateEmitter, Transcript};

impl From<speech_gpu::ProviderError> for ProviderFailure {
    fn from(error: speech_gpu::ProviderError) -> Self {
        Self {
            message: error.message,
            code: error.code,
        }
    }
}

impl From<speech_crisp::CrispProviderError> for ProviderFailure {
    fn from(error: speech_crisp::CrispProviderError) -> Self {
        Self {
            message: error.message,
            code: error.code,
        }
    }
}

/// Inputs for constructing one provider.
pub struct ProviderFactoryInput {
    pub config: SharedConfig,
    pub live_config: Arc<Mutex<SharedConfig>>,
    pub resolved: ResolvedProvider,
    pub manifest: AssetManifest,
    pub max_recording_seconds: u64,
    pub host_facts: HostFacts,
    pub worker_binary: PathBuf,
    pub emit: StateEmitter,
    pub on_log: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

/// One provider implementation owned by a backend process.
pub enum Provider {
    Onnx(OnnxProvider),
    Gpu(GpuProvider),
    Mimo(MimoProvider),
    Xasr(XasrProvider),
    #[cfg(any(test, feature = "test-support"))]
    Scripted(crate::test_support::ScriptedProvider),
}

impl Provider {
    #[must_use]
    pub fn snapshot(&self) -> Value {
        match self {
            Self::Onnx(provider) => provider.snapshot(),
            Self::Gpu(provider) => provider.snapshot(),
            Self::Mimo(provider) => provider.snapshot(),
            Self::Xasr(provider) => provider.snapshot(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.snapshot(),
        }
    }

    #[must_use]
    pub fn preparing(&self) -> bool {
        match self {
            Self::Onnx(provider) => provider.preparing(),
            Self::Gpu(provider) => provider.preparing(),
            Self::Mimo(provider) => provider.preparing(),
            Self::Xasr(provider) => provider.preparing(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.preparing(),
        }
    }

    pub fn inspect(&self) {
        match self {
            Self::Onnx(provider) => provider.inspect(),
            Self::Gpu(provider) => provider.inspect(),
            Self::Mimo(provider) => provider.inspect(),
            Self::Xasr(provider) => provider.inspect(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.inspect(),
        }
    }

    pub async fn prepare(&self) -> Result<(), ProviderFailure> {
        match self {
            Self::Onnx(provider) => provider.prepare().await,
            Self::Gpu(provider) => {
                provider.prepare().await;
                Ok(())
            }
            Self::Mimo(provider) => {
                provider.prepare().await;
                Ok(())
            }
            Self::Xasr(provider) => {
                provider.prepare().await;
                Ok(())
            }
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.prepare().await,
        }
    }

    pub async fn cancel(&self) -> Result<(), ProviderFailure> {
        match self {
            Self::Onnx(provider) => provider.cancel().await,
            Self::Gpu(provider) => provider.cancel().await,
            Self::Mimo(provider) => provider.cancel().await,
            Self::Xasr(provider) => provider.cancel().await,
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.cancel().await,
        }
        Ok(())
    }

    pub async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        hotwords: Option<&[String]>,
        signal: &CancellationToken,
    ) -> Result<Transcript, ProviderFailure> {
        match self {
            Self::Onnx(provider) => provider.transcribe(audio, language, hotwords, signal).await,
            Self::Gpu(provider) => {
                let result = provider
                    .transcribe(audio, language, hotwords, signal)
                    .await?;
                Ok(Transcript {
                    text: result.text,
                    audio_seconds: result.audio_seconds,
                    inference_seconds: result.inference_seconds,
                })
            }
            Self::Mimo(provider) => {
                let result = provider.transcribe(audio, language, signal).await?;
                Ok(Transcript {
                    text: result.text,
                    audio_seconds: result.audio_seconds,
                    inference_seconds: result.inference_seconds,
                })
            }
            Self::Xasr(provider) => {
                let result = provider.transcribe(audio, language, signal).await?;
                Ok(Transcript {
                    text: result.text,
                    audio_seconds: result.audio_seconds,
                    inference_seconds: result.inference_seconds,
                })
            }
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.transcribe(audio, language, hotwords, signal).await,
        }
    }

    pub async fn unload(&self) -> Result<(), ProviderFailure> {
        match self {
            Self::Onnx(provider) => provider.unload().await,
            Self::Gpu(provider) => provider.unload().await,
            Self::Mimo(provider) => provider.unload().await,
            Self::Xasr(provider) => provider.unload().await,
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.unload().await,
        }
        Ok(())
    }

    pub async fn dispose(&self) {
        match self {
            Self::Onnx(provider) => provider.dispose().await,
            Self::Gpu(provider) => provider.dispose().await,
            Self::Mimo(provider) => provider.dispose().await,
            Self::Xasr(provider) => provider.dispose().await,
            #[cfg(any(test, feature = "test-support"))]
            Self::Scripted(provider) => provider.dispose().await,
        }
    }
}

/// Create one provider instance for a visible descriptor.
pub fn create_provider(input: ProviderFactoryInput) -> Result<Provider, ProviderFailure> {
    let descriptor = input.resolved.descriptor.clone();
    match descriptor.kind.as_str() {
        "onnx" => {
            let model = onnx_model(&descriptor.id).ok_or_else(|| {
                ProviderFailure::new(format!(
                    "speech-multi provider {} has no model descriptor",
                    descriptor.id
                ))
            })?;
            Ok(Provider::Onnx(OnnxProvider::new(OnnxProviderOptions {
                config: input.config,
                live_config: Arc::clone(&input.live_config),
                model,
                max_recording_seconds: input.max_recording_seconds,
                manifest: input.manifest,
                worker_binary: input.worker_binary,
                emit: Some(input.emit),
            })))
        }
        "gpu" => {
            let spec = find_gpu_model(&descriptor.id).ok_or_else(|| {
                ProviderFailure::new(format!(
                    "speech-multi provider {} has no GPU spec",
                    descriptor.id
                ))
            })?;
            Ok(Provider::Gpu(GpuProvider::new(GpuProviderOptions {
                config: input.config,
                live_config: Arc::clone(&input.live_config),
                spec,
                max_recording_seconds: input.max_recording_seconds,
                manifest: input.manifest,
                device: input.resolved.device.clone(),
                system_memory_bytes: input.host_facts.total_mem_bytes,
                emit: Some(input.emit),
                on_log: input.on_log,
            })))
        }
        "mimo" => {
            let spec = MIMO_MODELS
                .iter()
                .find(|item| item.id == descriptor.id)
                .ok_or_else(|| {
                    ProviderFailure::new(format!(
                        "speech-multi provider {} has no MiMo spec",
                        descriptor.id
                    ))
                })?;
            Ok(Provider::Mimo(MimoProvider::new(MimoProviderOptions {
                config: input.config,
                live_config: Arc::clone(&input.live_config),
                spec,
                max_recording_seconds: input.max_recording_seconds,
                manifest: Some(input.manifest),
                device: input.resolved.device.clone(),
                system_memory_bytes: input.host_facts.total_mem_bytes,
                emit: Some(input.emit),
                on_log: input.on_log,
            })))
        }
        "xasr" => {
            let spec = XASR_MODELS
                .iter()
                .find(|item| item.id == descriptor.id)
                .ok_or_else(|| {
                    ProviderFailure::new(format!(
                        "speech-multi provider {} has no X-ASR spec",
                        descriptor.id
                    ))
                })?;
            Ok(Provider::Xasr(XasrProvider::new(XasrProviderOptions {
                config: input.config,
                live_config: Arc::clone(&input.live_config),
                spec,
                max_recording_seconds: input.max_recording_seconds,
                manifest: Some(input.manifest),
                device: input.resolved.device.clone(),
                system_memory_bytes: input.host_facts.total_mem_bytes,
                emit: Some(input.emit),
                on_log: input.on_log,
            })))
        }
        other => Err(ProviderFailure::new(format!(
            "speech-multi unknown provider kind: {other}"
        ))),
    }
}
