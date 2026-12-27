//! One provider catalog for the plugin, engine and IME.

use serde::Serialize;
use serde_json::{json, Value};
use speech_crisp::{
    runnable_mimo_models, runnable_xasr_gpu_models, MimoModelSpec, XasrModelSpec, MIMO_LANGUAGES,
    MIMO_MODELS, XASR_LANGUAGES, XASR_MODELS,
};
use speech_gpu::{
    detect_gpu_cached, runnable_gpu_models, unsupported_reason, DeviceCapabilities, DeviceClass,
    GpuDevice, GpuModelSpec, GpuQuant, GPU_MODELS,
};
use speech_protocol::{DeviceTier, GpuBackend, HostFacts, PlatformId, SharedConfig};

/// Providers withdrawn from registration.
pub const HIDDEN_PROVIDER_IDS: [&str; 4] = [
    "multi-funasr",
    "multi-xasr-q8-cpu",
    "multi-xasr-q8-gpu",
    "multi-xasr-f16-gpu",
];

/// One built-in ONNX model descriptor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OnnxModelSpec {
    pub id: &'static str,
    pub family: &'static str,
    pub display_name: &'static str,
    pub languages: &'static [&'static str],
    pub priority: u32,
    pub block_seconds: f64,
    pub min_block_seconds: f64,
    pub hard_cap_seconds: f64,
    pub punctuation: &'static str,
    pub expected_memory_bytes: u64,
    pub recommended_disk_bytes: u64,
    pub archive: &'static str,
    pub root: &'static str,
}

/// The two built-in ONNX recognizers.
pub const ONNX_MODELS: &[OnnxModelSpec] = &[
    OnnxModelSpec {
        id: "multi-xasr",
        family: "xasr",
        display_name: "X-ASR zh-en (int8, punctuation)",
        languages: &["auto", "zh", "en"],
        priority: 1,
        block_seconds: 34.0,
        min_block_seconds: 20.0,
        hard_cap_seconds: 38.0,
        punctuation: "builtin",
        expected_memory_bytes: 1_000_000_000,
        recommended_disk_bytes: 180_000_000,
        archive: "xasr-zh-en-punct-int8.tar.zst",
        root: "sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03",
    },
    OnnxModelSpec {
        id: "multi-funasr",
        family: "funasr",
        display_name: "Fun-ASR-Nano (int8, 1024 context)",
        languages: &["auto", "zh", "en", "ja"],
        priority: 2,
        block_seconds: 10.0,
        min_block_seconds: 6.0,
        hard_cap_seconds: 20.0,
        punctuation: "builtin",
        expected_memory_bytes: 2_700_000_000,
        recommended_disk_bytes: 1_000_000_000,
        archive: "funasr-nano-1024-int8.tar.zst",
        root: "funasr-nano-1024",
    },
];

/// Look up one ONNX model by id.
#[must_use]
pub fn onnx_model(id: &str) -> Option<&'static OnnxModelSpec> {
    ONNX_MODELS.iter().find(|model| model.id == id)
}

/// Everything a client or backend needs to know about one provider.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDescriptor {
    pub id: String,
    pub kind: String,
    pub runtime: String,
    pub device: String,
    pub hidden: bool,
    pub display_name: String,
    pub languages: Vec<String>,
    pub expected_memory_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_disk_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_spec: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mimo_spec: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xasr_spec: Option<Value>,
}

fn is_hidden(id: &str) -> bool {
    HIDDEN_PROVIDER_IDS.contains(&id)
}

fn onnx_descriptor(model: &'static OnnxModelSpec) -> ProviderDescriptor {
    ProviderDescriptor {
        id: model.id.to_string(),
        kind: String::from("onnx"),
        runtime: String::from("sherpa-onnx"),
        device: String::from("cpu"),
        hidden: is_hidden(model.id),
        display_name: model.display_name.to_string(),
        languages: model
            .languages
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
        expected_memory_bytes: model.expected_memory_bytes,
        required_bytes: None,
        recommended_disk_bytes: Some(model.recommended_disk_bytes),
        model: Some(json!({
            "id": model.id,
            "family": model.family,
            "displayName": model.display_name,
            "languages": model.languages,
            "priority": model.priority,
            "chunking": {
                "blockSeconds": model.block_seconds,
                "minBlockSeconds": model.min_block_seconds,
                "hardCapSeconds": model.hard_cap_seconds,
            },
            "punctuation": model.punctuation,
            "expectedMemoryBytes": model.expected_memory_bytes,
            "recommendedDiskBytes": model.recommended_disk_bytes,
            "archive": model.archive,
            "root": model.root,
        })),
        gpu_spec: None,
        mimo_spec: None,
        xasr_spec: None,
    }
}

fn gpu_descriptor(spec: &'static GpuModelSpec) -> ProviderDescriptor {
    ProviderDescriptor {
        id: spec.id.to_string(),
        kind: String::from("gpu"),
        runtime: String::from("llama.cpp"),
        device: String::from("gpu"),
        hidden: is_hidden(spec.id),
        display_name: spec.label.to_string(),
        languages: spec
            .languages
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
        expected_memory_bytes: spec.expected_memory_bytes,
        required_bytes: Some(spec.required_bytes),
        recommended_disk_bytes: Some(spec.recommended_disk_bytes),
        model: None,
        gpu_spec: serde_json::to_value(spec).ok(),
        mimo_spec: None,
        xasr_spec: None,
    }
}

fn mimo_descriptor(spec: &'static MimoModelSpec) -> ProviderDescriptor {
    ProviderDescriptor {
        id: spec.id.to_string(),
        kind: String::from("mimo"),
        runtime: String::from("crispasr"),
        device: String::from("gpu"),
        hidden: is_hidden(spec.id),
        display_name: spec.display_name.to_string(),
        languages: MIMO_LANGUAGES
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
        expected_memory_bytes: spec.required_bytes,
        required_bytes: Some(spec.required_bytes),
        recommended_disk_bytes: None,
        model: None,
        gpu_spec: None,
        mimo_spec: serde_json::to_value(spec).ok(),
        xasr_spec: None,
    }
}

fn xasr_descriptor(spec: &'static XasrModelSpec) -> ProviderDescriptor {
    ProviderDescriptor {
        id: spec.id.to_string(),
        kind: String::from("xasr"),
        runtime: String::from("crispasr"),
        device: if spec.device == speech_crisp::XasrDevice::Cpu {
            String::from("cpu")
        } else {
            String::from("gpu")
        },
        hidden: is_hidden(spec.id),
        display_name: spec.display_name.to_string(),
        languages: XASR_LANGUAGES
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
        expected_memory_bytes: spec.required_bytes.unwrap_or(0),
        required_bytes: spec.required_bytes,
        recommended_disk_bytes: Some(spec.recommended_disk_bytes),
        model: None,
        gpu_spec: None,
        mimo_spec: None,
        xasr_spec: serde_json::to_value(spec).ok(),
    }
}

/// Every known provider, hidden or not, in catalog definition order.
#[must_use]
pub fn all_providers() -> Vec<ProviderDescriptor> {
    let mut all: Vec<ProviderDescriptor> = Vec::new();
    all.extend(ONNX_MODELS.iter().map(onnx_descriptor));
    all.extend(GPU_MODELS.iter().map(gpu_descriptor));
    all.extend(MIMO_MODELS.iter().map(mimo_descriptor));
    all.extend(XASR_MODELS.iter().map(xasr_descriptor));
    all
}

/// Look up a provider regardless of visibility.
#[must_use]
pub fn find_provider_descriptor(id: &str) -> Option<ProviderDescriptor> {
    all_providers()
        .into_iter()
        .find(|descriptor| descriptor.id == id)
}

/// A visible provider plus the facts used to decide it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedProvider {
    pub descriptor: ProviderDescriptor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<GpuDevice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<DeviceCapabilities>,
}

/// Result of resolving the visible provider set.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisibleProviders {
    pub all: Vec<ResolvedProvider>,
    pub default_ime_provider_id: Option<String>,
    pub tier: String,
    pub max_recording_seconds: u64,
}

/// Classify memory into a device tier.
#[must_use]
pub fn classify_tier(total_memory_bytes: u64) -> String {
    let gib = 1024u64 * 1024 * 1024;
    if total_memory_bytes == 0 || total_memory_bytes < 8 * gib {
        String::from("light")
    } else if total_memory_bytes < 16 * gib {
        String::from("standard")
    } else {
        String::from("large")
    }
}

fn tier_max_recording_seconds(tier: &str) -> u64 {
    match tier {
        "light" => 60,
        "standard" => 120,
        _ => 300,
    }
}

fn device_class_for(shared: &SharedConfig) -> DeviceClass {
    match shared.gpu_device_class {
        speech_protocol::GpuDeviceClass::Discrete => DeviceClass::Discrete,
        speech_protocol::GpuDeviceClass::Integrated => DeviceClass::Integrated,
        speech_protocol::GpuDeviceClass::Auto => DeviceClass::Auto,
    }
}

fn resolve_visible(
    host_facts: &HostFacts,
    shared: &SharedConfig,
    platform_override: Option<PlatformId>,
) -> VisibleProviders {
    let tier = match shared.device_tier {
        DeviceTier::Auto => classify_tier(host_facts.total_mem_bytes),
        DeviceTier::Light => String::from("light"),
        DeviceTier::Standard => String::from("standard"),
        DeviceTier::Large => String::from("large"),
    };
    let max_recording_seconds = shared
        .max_recording_seconds
        .unwrap_or_else(|| tier_max_recording_seconds(&tier));
    let profile = match platform_override {
        Some(id) => {
            speech_platform::PlatformProfile::with_config(id, speech_gpu::platform_config(shared))
        }
        None => speech_gpu::host_profile_for(shared),
    };
    let class = device_class_for(shared);
    let mut probed = false;
    let mut raw_device: Option<GpuDevice> = None;
    let mut detect_once = || -> Option<GpuDevice> {
        if !probed {
            probed = true;
            raw_device = detect_gpu_cached(
                shared.gpu_backend,
                &profile,
                class,
                host_facts.total_mem_bytes,
                None,
            );
        }
        raw_device.clone()
    };
    let with_override = |device: GpuDevice| -> GpuDevice {
        match shared.gpu_vram_override_bytes {
            Some(bytes) => GpuDevice {
                vram_bytes: bytes,
                ..device
            },
            None => device,
        }
    };
    let mut gpu_providers: Vec<ResolvedProvider> = Vec::new();
    let mut mimo_providers: Vec<ResolvedProvider> = Vec::new();
    let mut xasr_providers: Vec<ResolvedProvider> = Vec::new();
    let mut onnx_providers: Vec<ResolvedProvider> = Vec::new();
    if shared.gpu_enabled {
        if profile.runtime_preference() == speech_platform::RuntimePreference::BuildFirst {
            let pending = GpuDevice {
                backend: shared.gpu_backend.unwrap_or(GpuBackend::OpenCl),
                name: String::from("pending"),
                vram_bytes: 0,
                capabilities: None,
            };
            for descriptor in GPU_MODELS
                .iter()
                .map(gpu_descriptor)
                .filter(|descriptor| !descriptor.hidden)
            {
                gpu_providers.push(ResolvedProvider {
                    descriptor,
                    device: Some(pending.clone()),
                    capabilities: None,
                });
            }
        } else if let Some(detected) = detect_once() {
            let device = with_override(detected);
            let runnable = runnable_gpu_models(device.vram_bytes, device.capabilities.as_ref());
            for spec in runnable {
                if let Some(descriptor) = find_provider_descriptor(spec.id) {
                    if !descriptor.hidden {
                        gpu_providers.push(ResolvedProvider {
                            descriptor,
                            device: Some(device.clone()),
                            capabilities: device.capabilities,
                        });
                    }
                }
            }
        }
    }
    if shared.mimo_enabled {
        if let Some(detected) = detect_once() {
            let device = with_override(detected);
            let runnable = runnable_mimo_models(device.vram_bytes, device.capabilities.as_ref());
            if !runnable.is_empty() {
                let mut available = true;
                let binary = speech_crisp::mimo_binary_path(shared);
                if !binary.exists()
                    && (shared.mimo_binary.is_some()
                        || !speech_crisp::supports_crisp_source_build(device.backend))
                {
                    available = false;
                }
                if available {
                    for spec in runnable {
                        if let Some(descriptor) = find_provider_descriptor(spec.id) {
                            if !descriptor.hidden {
                                mimo_providers.push(ResolvedProvider {
                                    descriptor,
                                    device: Some(device.clone()),
                                    capabilities: None,
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    let visible_xasr: Vec<&'static XasrModelSpec> = XASR_MODELS
        .iter()
        .filter(|spec| !is_hidden(spec.id))
        .collect();
    if !visible_xasr.is_empty() {
        let detected = detect_once().map(with_override);
        let device = detected;
        let gpu_runnable: Vec<&'static XasrModelSpec> = match &device {
            Some(item) => runnable_xasr_gpu_models(item.vram_bytes, item.capabilities.as_ref()),
            None => Vec::new(),
        };
        for spec in visible_xasr {
            if spec.device == speech_crisp::XasrDevice::Cpu
                || gpu_runnable.iter().any(|item| item.id == spec.id)
            {
                let descriptor = xasr_descriptor(spec);
                xasr_providers.push(ResolvedProvider {
                    descriptor,
                    device: if spec.device == speech_crisp::XasrDevice::Gpu {
                        device.clone()
                    } else {
                        None
                    },
                    capabilities: None,
                });
            }
        }
    }
    for descriptor in ONNX_MODELS
        .iter()
        .map(onnx_descriptor)
        .filter(|descriptor| !descriptor.hidden)
    {
        onnx_providers.push(ResolvedProvider {
            descriptor,
            device: None,
            capabilities: None,
        });
    }
    let mut all: Vec<ResolvedProvider> = Vec::new();
    all.extend(gpu_providers);
    all.extend(mimo_providers);
    all.extend(xasr_providers);
    all.extend(onnx_providers);
    let default_ime_provider_id = all
        .iter()
        .filter(|provider| provider.descriptor.device == "cpu" && !provider.descriptor.hidden)
        .min_by_key(|provider| provider.descriptor.expected_memory_bytes)
        .map(|provider| provider.descriptor.id.clone());
    VisibleProviders {
        all,
        default_ime_provider_id,
        tier,
        max_recording_seconds,
    }
}

/// Resolve the providers this host should offer.
#[must_use]
pub fn visible_providers(host_facts: &HostFacts, shared: &SharedConfig) -> VisibleProviders {
    resolve_visible(host_facts, shared, None)
}

/// Resolve visibility for an explicit platform override.
#[must_use]
pub fn visible_providers_on(
    host_facts: &HostFacts,
    shared: &SharedConfig,
    platform: PlatformId,
) -> VisibleProviders {
    resolve_visible(host_facts, shared, Some(platform))
}

/// Resolve one provider for a backend, re-checking visibility.
#[must_use]
pub fn resolve_backend_provider(
    shared: &SharedConfig,
    provider_id: &str,
    host_facts: &HostFacts,
) -> Option<(ResolvedProvider, VisibleProviders)> {
    if let Some(descriptor) = find_provider_descriptor(provider_id) {
        if descriptor.hidden {
            return None;
        }
        if descriptor.kind == "onnx" {
            // ONNX providers are CPU-only: their visibility never depends on GPU probes.
            let resolved = ResolvedProvider {
                descriptor,
                device: None,
                capabilities: None,
            };
            let tier = match shared.device_tier {
                DeviceTier::Auto => classify_tier(host_facts.total_mem_bytes),
                DeviceTier::Light => String::from("light"),
                DeviceTier::Standard => String::from("standard"),
                DeviceTier::Large => String::from("large"),
            };
            let max_recording_seconds = shared
                .max_recording_seconds
                .unwrap_or_else(|| tier_max_recording_seconds(&tier));
            let visible = VisibleProviders {
                all: vec![resolved.clone()],
                default_ime_provider_id: Some(provider_id.to_string()),
                tier,
                max_recording_seconds,
            };
            return Some((resolved, visible));
        }
    }
    let visible = visible_providers(host_facts, shared);
    let provider = visible
        .all
        .iter()
        .find(|item| item.descriptor.id == provider_id)
        .cloned()?;
    Some((provider, visible))
}

/// Build the settings-page info block for one resolved provider.
#[must_use]
pub fn provider_info(resolved: &ResolvedProvider) -> Value {
    let descriptor = &resolved.descriptor;
    match descriptor.kind.as_str() {
        "onnx" => {
            let Some(model) = onnx_model(&descriptor.id) else {
                return json!({ "id": descriptor.id, "name": descriptor.display_name, "location": "host-local", "languages": descriptor.languages });
            };
            json!({
                "id": descriptor.id,
                "name": descriptor.display_name,
                "location": "host-local",
                "languages": descriptor.languages,
                "setupEstimate": {
                    "recommendedDiskBytes": model.recommended_disk_bytes,
                    "expectedMemoryBytes": model.expected_memory_bytes,
                    "minimumMinutes": 1,
                    "maximumMinutes": 20,
                }
            })
        }
        "gpu" => {
            let name = speech_gpu::find_gpu_model(&descriptor.id)
                .and_then(|spec| {
                    unsupported_reason(spec, resolved.capabilities.as_ref())
                        .map(|reason| format!("{} — {reason}", spec.label))
                })
                .unwrap_or_else(|| descriptor.display_name.clone());
            let spec = speech_gpu::find_gpu_model(&descriptor.id);
            json!({
                "id": descriptor.id,
                "name": name,
                "location": "host-local",
                "languages": descriptor.languages,
                "setupEstimate": {
                    "recommendedDiskBytes": spec.map(|item| item.recommended_disk_bytes).unwrap_or(0),
                    "expectedMemoryBytes": spec.map(|item| item.expected_memory_bytes).unwrap_or(0),
                    "minimumMinutes": 5,
                    "maximumMinutes": 40,
                }
            })
        }
        "mimo" => {
            let required = descriptor.required_bytes.unwrap_or(0);
            json!({
                "id": descriptor.id,
                "name": descriptor.display_name,
                "location": "host-local",
                "languages": descriptor.languages,
                "setupEstimate": {
                    "recommendedDiskBytes": required,
                    "expectedMemoryBytes": required,
                    "minimumMinutes": 5,
                    "maximumMinutes": 45,
                }
            })
        }
        _ => json!({
            "id": descriptor.id,
            "name": descriptor.display_name,
            "location": "host-local",
            "languages": descriptor.languages,
        }),
    }
}

/// Serialize the CLI catalog response for one data root.
#[must_use]
pub fn catalog_json(
    host_facts: &HostFacts,
    shared: &SharedConfig,
    platform: Option<PlatformId>,
) -> Value {
    let visible = match platform {
        Some(id) => visible_providers_on(host_facts, shared, id),
        None => visible_providers(host_facts, shared),
    };
    let all: Vec<Value> = visible
        .all
        .iter()
        .map(|resolved| {
            json!({
                "descriptor": resolved.descriptor,
                "info": provider_info(resolved),
                "device": resolved.device,
                "capabilities": resolved.capabilities,
            })
        })
        .collect();
    json!({
        "tier": visible.tier,
        "maxRecordingSeconds": visible.max_recording_seconds,
        "defaultImeProviderId": visible.default_ime_provider_id,
        "all": all,
    })
}

/// Quantization label helper re-exported for tests.
#[must_use]
pub fn quant_label(quant: GpuQuant) -> &'static str {
    quant.as_str()
}
