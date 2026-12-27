//! Disk-only inspection of a provider without downloads or processes.

use std::path::PathBuf;

use serde_json::{json, Value};
use speech_gpu::{find_gpu_model, find_runtime_sync, installed_gpu_files, RuntimeKind};
use speech_protocol::SharedConfig;

use crate::catalog::{onnx_model, ProviderDescriptor, ResolvedProvider};

fn steps(installed: bool, pending_load: bool) -> Value {
    let load = if pending_load { "pending" } else { "complete" };
    json!([
        { "kind": "check", "status": "complete" },
        { "kind": "model", "status": if installed { "complete" } else { "pending" } },
        { "kind": "verify", "status": if installed { "complete" } else { "pending" } },
        { "kind": "load", "status": if installed { load } else { "pending" } }
    ])
}

/// Inspect one provider's local files.
#[must_use]
pub fn inspect_provider_local(
    descriptor: &ProviderDescriptor,
    config: &SharedConfig,
    resolved: &ResolvedProvider,
) -> Value {
    match descriptor.kind.as_str() {
        "onnx" => {
            let Some(model) = onnx_model(&descriptor.id) else {
                return json!({ "phase": "unprepared" });
            };
            let root = PathBuf::from(&config.data_root).join(model.root);
            let marker = if model.family == "xasr" {
                "tokens.txt"
            } else {
                "llm.int8.onnx"
            };
            if root.join(marker).exists() {
                json!({
                    "phase": "standby",
                    "steps": steps(true, true),
                })
            } else {
                json!({
                    "phase": "unprepared",
                    "steps": steps(false, false),
                })
            }
        }
        "gpu" => {
            let Some(spec) = find_gpu_model(&descriptor.id) else {
                return json!({ "phase": "unprepared" });
            };
            let backend = resolved
                .device
                .as_ref()
                .map(|device| device.backend)
                .or(config.gpu_backend)
                .unwrap_or(speech_protocol::GpuBackend::OpenCl);
            let binary = config
                .gpu_binary
                .as_ref()
                .map(PathBuf::from)
                .or_else(|| find_runtime_sync(config, backend, RuntimeKind::Server));
            let files = installed_gpu_files(config, spec);
            let ready = binary.is_some() && files.is_some();
            if ready {
                json!({ "phase": "standby", "steps": steps(true, false) })
            } else {
                json!({ "phase": "unprepared", "steps": steps(false, false) })
            }
        }
        "mimo" => {
            let Some(spec) = speech_crisp::MIMO_MODELS
                .iter()
                .find(|item| item.id == descriptor.id)
            else {
                return json!({ "phase": "unprepared" });
            };
            let paths = speech_crisp::mimo_paths(config, spec);
            if paths.binary.exists() && paths.main.exists() && paths.tokenizer.exists() {
                json!({ "phase": "ready" })
            } else {
                json!({ "phase": "unprepared" })
            }
        }
        "xasr" => {
            let Some(spec) = speech_crisp::XASR_MODELS
                .iter()
                .find(|item| item.id == descriptor.id)
            else {
                return json!({ "phase": "unprepared" });
            };
            let paths = speech_crisp::xasr_paths(config, spec);
            if paths.binary.exists() && paths.model.exists() {
                json!({ "phase": "ready" })
            } else {
                json!({ "phase": "unprepared" })
            }
        }
        _ => json!({ "phase": "unprepared" }),
    }
}
