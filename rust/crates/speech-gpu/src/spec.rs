//! The GPU model catalog: Qwen3-ASR, Cohere Transcribe 2.0 and their measured footprints.

use serde::{Deserialize, Serialize};

/// Weight precision of one GPU model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuQuant {
    #[serde(rename = "bf16")]
    Bf16,
    #[serde(rename = "f16")]
    F16,
    #[serde(rename = "q8_0")]
    Q8_0,
    #[serde(rename = "q6_k")]
    Q6K,
    #[serde(rename = "q4_k_m")]
    Q4KM,
}

/// Wire protocol one GPU model is driven over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuInferenceProtocol {
    Qwen3Completion,
    OpenaiTranscription,
}

/// What a device can do, as far as it could be determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCapabilities {
    /// Shader integer dot product, which quantised kernels rely on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integer_dot_product: Option<bool>,
}

/// Languages Cohere Transcribe 2.0 accepts, with `auto` for detection.
pub const COHERE_LANGUAGES: [&str; 15] = [
    "auto", "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
];

/// One selectable GPU recognizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub archive: &'static str,
    pub model_file: &'static str,
    pub mmproj_file: &'static str,
    pub quant: GpuQuant,
    pub protocol: GpuInferenceProtocol,
    pub languages: &'static [&'static str],
    pub supports_hotwords: bool,
    pub required_bytes: u64,
    pub expected_memory_bytes: u64,
    pub recommended_disk_bytes: u64,
}

const QWEN_LANGUAGES: [&str; 3] = ["auto", "zh", "en"];

/// Context the runtime is given.
pub const CONTEXT_SHORT: u32 = 4096;
/// Context for a recording longer than the short threshold.
pub const CONTEXT_LONG: u32 = 8192;
/// Recording length at or below which the short context is enough.
pub const SHORT_RECORDING_SECONDS: f64 = 120.0;

/// The seven GPU providers, ordered by the GPU memory they need.
pub const GPU_MODELS: &[GpuModelSpec] = &[
    GpuModelSpec {
        id: "multi-gpu-cohere2-bf16",
        quant: GpuQuant::Bf16,
        label: "Cohere Transcribe 2.0 BF16 (GPU)",
        archive: "cohere-transcribe-2-bf16.tar.zst",
        model_file: "cohere-transcribe-2.0-BF16.gguf",
        mmproj_file: "mmproj-cohere-transcribe-2.0-BF16.gguf",
        protocol: GpuInferenceProtocol::OpenaiTranscription,
        languages: &COHERE_LANGUAGES,
        supports_hotwords: false,
        required_bytes: 5_400_000_000,
        expected_memory_bytes: 6_260_000_000,
        recommended_disk_bytes: 4_260_000_000,
    },
    GpuModelSpec {
        id: "multi-gpu-qwen3-1.7b-bf16",
        quant: GpuQuant::Bf16,
        label: "Qwen3-ASR 1.7B BF16 (GPU)",
        archive: "qwen3-asr-1.7b-bf16.tar.zst",
        model_file: "Qwen3-ASR-1.7B-BF16.gguf",
        mmproj_file: "mmproj-Qwen3-ASR-1.7B-BF16.gguf",
        protocol: GpuInferenceProtocol::Qwen3Completion,
        languages: &QWEN_LANGUAGES,
        supports_hotwords: true,
        required_bytes: 4_630_000_000,
        expected_memory_bytes: 5_200_000_000,
        recommended_disk_bytes: 4_710_000_000,
    },
    GpuModelSpec {
        id: "multi-gpu-cohere2-q8",
        quant: GpuQuant::Q8_0,
        label: "Cohere Transcribe 2.0 Q8_0 (GPU)",
        archive: "cohere-transcribe-2-q8_0.tar.zst",
        model_file: "cohere-transcribe-2.0-Q8_0.gguf",
        mmproj_file: "mmproj-cohere-transcribe-2.0-Q8_0.gguf",
        protocol: GpuInferenceProtocol::OpenaiTranscription,
        languages: &COHERE_LANGUAGES,
        supports_hotwords: false,
        required_bytes: 3_360_000_000,
        expected_memory_bytes: 4_160_000_000,
        recommended_disk_bytes: 2_270_000_000,
    },
    GpuModelSpec {
        id: "multi-gpu-cohere2-q4",
        quant: GpuQuant::Q4KM,
        label: "Cohere Transcribe 2.0 Q4_K_M (GPU)",
        archive: "cohere-transcribe-2-q4_k_m.tar.zst",
        model_file: "cohere-transcribe-2.0-Q4_K_M.gguf",
        mmproj_file: "mmproj-cohere-transcribe-2.0-Q8_0.gguf",
        protocol: GpuInferenceProtocol::OpenaiTranscription,
        languages: &COHERE_LANGUAGES,
        supports_hotwords: false,
        required_bytes: 3_340_000_000,
        expected_memory_bytes: 4_140_000_000,
        recommended_disk_bytes: 2_200_000_000,
    },
    GpuModelSpec {
        id: "multi-gpu-qwen3-1.7b-q8",
        quant: GpuQuant::Q8_0,
        label: "Qwen3-ASR 1.7B Q8_0 (GPU)",
        archive: "qwen3-asr-1.7b-q8_0.tar.zst",
        model_file: "Qwen3-ASR-1.7B-Q8_0.gguf",
        mmproj_file: "mmproj-Qwen3-ASR-1.7B-Q8_0.gguf",
        protocol: GpuInferenceProtocol::Qwen3Completion,
        languages: &QWEN_LANGUAGES,
        supports_hotwords: true,
        required_bytes: 3_120_000_000,
        expected_memory_bytes: 3_500_000_000,
        recommended_disk_bytes: 2_520_000_000,
    },
    GpuModelSpec {
        id: "multi-gpu-qwen3-06b-bf16",
        quant: GpuQuant::Bf16,
        label: "Qwen3-ASR 0.6B BF16 (GPU)",
        archive: "qwen3-asr-06b-bf16.tar.zst",
        model_file: "Qwen3-ASR-0.6B-BF16.gguf",
        mmproj_file: "mmproj-Qwen3-ASR-0.6B-BF16.gguf",
        protocol: GpuInferenceProtocol::Qwen3Completion,
        languages: &QWEN_LANGUAGES,
        supports_hotwords: true,
        required_bytes: 2_530_000_000,
        expected_memory_bytes: 2_850_000_000,
        recommended_disk_bytes: 1_890_000_000,
    },
    GpuModelSpec {
        id: "multi-gpu-qwen3-06b-q8",
        quant: GpuQuant::Q8_0,
        label: "Qwen3-ASR 0.6B Q8_0 (GPU)",
        archive: "qwen3-asr-06b-q8_0.tar.zst",
        model_file: "Qwen3-ASR-0.6B-Q8_0.gguf",
        mmproj_file: "mmproj-Qwen3-ASR-0.6B-Q8_0.gguf",
        protocol: GpuInferenceProtocol::Qwen3Completion,
        languages: &QWEN_LANGUAGES,
        supports_hotwords: true,
        required_bytes: 2_010_000_000,
        expected_memory_bytes: 2_200_000_000,
        recommended_disk_bytes: 1_020_000_000,
    },
];

/// Pick the context for a recording.
#[must_use]
pub fn context_for(audio_seconds: f64) -> u32 {
    if audio_seconds <= SHORT_RECORDING_SECONDS {
        CONTEXT_SHORT
    } else {
        CONTEXT_LONG
    }
}

/// Find one model by provider id.
#[must_use]
pub fn find_gpu_model(id: &str) -> Option<&'static GpuModelSpec> {
    GPU_MODELS.iter().find(|spec| spec.id == id)
}

/// Whether a model can run on a device with these capabilities.
#[must_use]
pub fn supports(spec: &GpuModelSpec, capabilities: Option<&DeviceCapabilities>) -> bool {
    if matches!(spec.quant, GpuQuant::Bf16 | GpuQuant::F16) {
        return true;
    }
    capabilities.and_then(|cap| cap.integer_dot_product) != Some(false)
}

/// Why a model is not offered, for the provider's label.
#[must_use]
pub fn unsupported_reason(
    spec: &GpuModelSpec,
    capabilities: Option<&DeviceCapabilities>,
) -> Option<&'static str> {
    if supports(spec, capabilities) {
        None
    } else {
        Some("device lacks integer dot product")
    }
}

/// Which models a GPU with this much memory can run.
#[must_use]
pub fn runnable_gpu_models(
    available_bytes: u64,
    capabilities: Option<&DeviceCapabilities>,
) -> Vec<&'static GpuModelSpec> {
    GPU_MODELS
        .iter()
        .filter(|spec| spec.required_bytes <= available_bytes && supports(spec, capabilities))
        .collect()
}

/// Serialized quantization label matching the catalog fixture.
impl GpuQuant {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bf16 => "bf16",
            Self::F16 => "f16",
            Self::Q8_0 => "q8_0",
            Self::Q6K => "q6_k",
            Self::Q4KM => "q4_k_m",
        }
    }
}

impl GpuInferenceProtocol {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Qwen3Completion => "qwen3-completion",
            Self::OpenaiTranscription => "openai-transcription",
        }
    }
}
