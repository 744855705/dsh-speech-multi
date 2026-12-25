//! CrispASR model catalog, paths and server arguments.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use speech_gpu::{host_profile_for, DeviceCapabilities};
use speech_protocol::SharedConfig;

/// One MiMo quantisation offered as a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MimoModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub quant: MimoQuant,
    pub main_file: &'static str,
    pub tokenizer_file: &'static str,
    pub archive: &'static str,
    pub required_bytes: u64,
}

/// MiMo weight precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MimoQuant {
    #[serde(rename = "q8_0")]
    Q8_0,
    #[serde(rename = "q6_k")]
    Q6K,
}

/// Language hints MiMo accepts. Unlisted hints fall back to auto.
pub const MIMO_LANGUAGES: [&str; 3] = ["auto", "zh", "en"];

/// Every MiMo provider this plugin knows how to run.
pub const MIMO_MODELS: &[MimoModelSpec] = &[
    MimoModelSpec {
        id: "multi-mimo-q8",
        display_name: "MiMo-V2.5-ASR Q8_0",
        quant: MimoQuant::Q8_0,
        main_file: "mimo-asr-q8_0.gguf",
        tokenizer_file: "mimo-tokenizer-q8_0.gguf",
        archive: "mimo-v2.5-asr-q8_0.tar.zst",
        required_bytes: 9_700_000_000,
    },
    MimoModelSpec {
        id: "multi-mimo-q6",
        display_name: "MiMo-V2.5-ASR Q6_K",
        quant: MimoQuant::Q6K,
        main_file: "mimo-asr-q6_k.gguf",
        tokenizer_file: "mimo-tokenizer-q6_k.gguf",
        archive: "mimo-v2.5-asr-q6_k.tar.zst",
        required_bytes: 7_700_000_000,
    },
];

fn executable_suffix(config: &SharedConfig) -> &'static str {
    host_profile_for(config).executable_suffix()
}

/// Resolve the CrispASR executable, or the default place in the data root.
#[must_use]
pub fn mimo_binary_path(config: &SharedConfig) -> PathBuf {
    if let Some(binary) = &config.mimo_binary {
        return PathBuf::from(binary);
    }
    Path::new(&config.data_root)
        .join("crisp")
        .join(format!("crispasr{}", executable_suffix(config)))
}

/// Resolve the directory holding the MiMo GGUF files.
#[must_use]
pub fn mimo_model_root(config: &SharedConfig) -> PathBuf {
    if let Some(root) = &config.mimo_local_root {
        return PathBuf::from(root);
    }
    Path::new(&config.data_root).join("mimo")
}

/// Paths one MiMo transcription spawn needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimoPaths {
    pub binary: PathBuf,
    pub main: PathBuf,
    pub tokenizer: PathBuf,
}

/// Resolve every path for one MiMo provider variant.
#[must_use]
pub fn mimo_paths(config: &SharedConfig, spec: &MimoModelSpec) -> MimoPaths {
    let root = mimo_model_root(config);
    MimoPaths {
        binary: mimo_binary_path(config),
        main: root.join(spec.main_file),
        tokenizer: root.join(spec.tokenizer_file),
    }
}

/// Narrow a host language hint to what MiMo accepts.
#[must_use]
pub fn mimo_language(language: &str) -> String {
    if MIMO_LANGUAGES.contains(&language) {
        language.to_string()
    } else {
        String::from("auto")
    }
}

/// Which MiMo variants a GPU can run.
#[must_use]
pub fn runnable_mimo_models(
    available_bytes: u64,
    capabilities: Option<&DeviceCapabilities>,
) -> Vec<&'static MimoModelSpec> {
    let lacks_integer_dot = capabilities.and_then(|cap| cap.integer_dot_product) == Some(false);
    MIMO_MODELS
        .iter()
        .filter(|spec| spec.required_bytes <= available_bytes && !lacks_integer_dot)
        .collect()
}

/// Look up a MiMo spec by id.
#[must_use]
pub fn find_mimo_model(id: &str) -> Option<&'static MimoModelSpec> {
    MIMO_MODELS.iter().find(|spec| spec.id == id)
}

/// One X-ASR provider variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct XasrModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub quant: XasrQuant,
    pub device: XasrDevice,
    pub file: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_bytes: Option<u64>,
    pub recommended_disk_bytes: u64,
}

/// Where one X-ASR provider executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum XasrDevice {
    Cpu,
    Gpu,
}

/// Weight precision offered for X-ASR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum XasrQuant {
    #[serde(rename = "q8_0")]
    Q8_0,
    #[serde(rename = "f16")]
    F16,
}

/// Language hints X-ASR accepts.
pub const XASR_LANGUAGES: [&str; 3] = ["auto", "zh", "en"];

/// Every X-ASR provider this plugin knows how to run.
pub const XASR_MODELS: &[XasrModelSpec] = &[
    XasrModelSpec {
        id: "multi-xasr-q8-cpu",
        display_name: "X-ASR zh-en Q8_0 (CPU, CrispASR)",
        quant: XasrQuant::Q8_0,
        device: XasrDevice::Cpu,
        file: "x-asr-zh-en-q8_0.gguf",
        required_bytes: None,
        recommended_disk_bytes: 168_189_920,
    },
    XasrModelSpec {
        id: "multi-xasr-q8-gpu",
        display_name: "X-ASR zh-en Q8_0 (GPU, CrispASR)",
        quant: XasrQuant::Q8_0,
        device: XasrDevice::Gpu,
        file: "x-asr-zh-en-q8_0.gguf",
        required_bytes: Some(512_000_000),
        recommended_disk_bytes: 168_189_920,
    },
    XasrModelSpec {
        id: "multi-xasr-f16-gpu",
        display_name: "X-ASR zh-en F16 (GPU, CrispASR)",
        quant: XasrQuant::F16,
        device: XasrDevice::Gpu,
        file: "x-asr-zh-en-f16.gguf",
        required_bytes: Some(768_000_000),
        recommended_disk_bytes: 309_797_536,
    },
];

/// Resolve the CrispASR executable for X-ASR.
#[must_use]
pub fn xasr_binary_path(config: &SharedConfig) -> PathBuf {
    mimo_binary_path(config)
}

/// Resolve the directory holding the X-ASR GGUF files.
#[must_use]
pub fn xasr_model_root(config: &SharedConfig) -> PathBuf {
    Path::new(&config.data_root).join("xasr")
}

/// Paths one X-ASR server start needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XasrPaths {
    pub binary: PathBuf,
    pub model: PathBuf,
}

/// Resolve every path for one X-ASR variant.
#[must_use]
pub fn xasr_paths(config: &SharedConfig, spec: &XasrModelSpec) -> XasrPaths {
    XasrPaths {
        binary: xasr_binary_path(config),
        model: xasr_model_root(config).join(spec.file),
    }
}

/// Which GPU X-ASR variants a device can hold.
#[must_use]
pub fn runnable_xasr_gpu_models(
    available_bytes: u64,
    capabilities: Option<&DeviceCapabilities>,
) -> Vec<&'static XasrModelSpec> {
    let lacks_integer_dot = capabilities.and_then(|cap| cap.integer_dot_product) == Some(false);
    XASR_MODELS
        .iter()
        .filter(|spec| {
            spec.device == XasrDevice::Gpu
                && spec
                    .required_bytes
                    .is_some_and(|required| required <= available_bytes)
                && (spec.quant != XasrQuant::Q8_0 || !lacks_integer_dot)
        })
        .collect()
}

/// Narrow a host language hint to what X-ASR accepts.
#[must_use]
pub fn xasr_language(language: &str) -> String {
    if XASR_LANGUAGES.contains(&language) {
        language.to_string()
    } else {
        String::from("auto")
    }
}

/// Look up an X-ASR spec by id.
#[must_use]
pub fn find_xasr_model(id: &str) -> Option<&'static XasrModelSpec> {
    XASR_MODELS.iter().find(|spec| spec.id == id)
}

/// Build the arguments for one resident MiMo server.
#[must_use]
pub fn mimo_server_arguments(paths: &MimoPaths, port: u16, threads: u32) -> Vec<String> {
    vec![
        String::from("--server"),
        String::from("--backend"),
        String::from("mimo-asr"),
        String::from("-m"),
        paths.main.to_string_lossy().into_owned(),
        String::from("--codec-model"),
        paths.tokenizer.to_string_lossy().into_owned(),
        String::from("--host"),
        String::from("127.0.0.1"),
        String::from("--port"),
        port.to_string(),
        String::from("-t"),
        threads.to_string(),
        String::from("--max-new-tokens"),
        String::from("4096"),
        String::from("--no-warmup"),
    ]
}

/// Build the arguments for one resident X-ASR server.
#[must_use]
pub fn xasr_server_arguments(
    paths: &XasrPaths,
    port: u16,
    threads: u32,
    device: XasrDevice,
) -> Vec<String> {
    let mut args = vec![
        String::from("--server"),
        String::from("--backend"),
        String::from("xasr"),
        String::from("-m"),
        paths.model.to_string_lossy().into_owned(),
        String::from("--host"),
        String::from("127.0.0.1"),
        String::from("--port"),
        port.to_string(),
        String::from("-t"),
        threads.to_string(),
    ];
    if device == XasrDevice::Cpu {
        args.push(String::from("--no-gpu"));
    }
    args.push(String::from("--no-warmup"));
    args
}
