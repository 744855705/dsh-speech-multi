//! GPU model files: resolution, archive installation and failure records.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use speech_assets::{asset_for, extract_tar_zst, fetch_archive, PrepareConfig, ProgressCallback};
use speech_platform::{acquire_prepare_lock, PrepareLockOptions, PrepareWaitCallback};
use speech_protocol::{AssetManifest, CancellationToken, SharedConfig};

use crate::spec::GpuModelSpec;

/// The two files one GPU model needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuFilePaths {
    /// Text model weights.
    pub model: PathBuf,
    /// Audio encoder, run on the CPU by the runtime.
    pub mmproj: PathBuf,
}

/// Where one GPU model is installed.
#[must_use]
pub fn gpu_model_root(config: &SharedConfig, spec: &GpuModelSpec) -> PathBuf {
    Path::new(&config.data_root).join("gpu").join(spec.id)
}

async fn readable(path: &Path) -> bool {
    tokio::fs::File::open(path).await.is_ok()
}

/// Find the model files without touching the network.
#[must_use]
pub fn installed_gpu_files(config: &SharedConfig, spec: &GpuModelSpec) -> Option<GpuFilePaths> {
    let mut candidates: Vec<GpuFilePaths> = Vec::new();
    if let Some(local) = &config.gpu_local_root {
        let local = Path::new(local);
        candidates.push(GpuFilePaths {
            model: local.join(spec.model_file),
            mmproj: local.join(spec.mmproj_file),
        });
    }
    let root = gpu_model_root(config, spec);
    candidates.push(GpuFilePaths {
        model: root.join(spec.model_file),
        mmproj: root.join(spec.mmproj_file),
    });
    candidates
        .into_iter()
        .find(|paths| paths.model.exists() && paths.mmproj.exists())
}

/// Preparation notice callback.
pub type NoticeCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// Inputs for resolving one model's files.
pub struct ResolveGpuFilesInput {
    pub config: SharedConfig,
    pub spec: &'static GpuModelSpec,
    pub manifest: AssetManifest,
    pub cancellation: CancellationToken,
    pub on_progress: Option<ProgressCallback>,
    pub on_notice: Option<NoticeCallback>,
}

fn waiting_callback(on_notice: Option<NoticeCallback>) -> Option<PrepareWaitCallback> {
    on_notice.map(|notice| {
        let callback: PrepareWaitCallback = Arc::new(move |owner, _path| {
            let purpose = owner
                .and_then(|item| item.purpose.as_deref())
                .unwrap_or("another GPU model preparation");
            let pid = owner
                .map(|item| item.pid.to_string())
                .unwrap_or_else(|| String::from("unknown"));
            notice(&format!(
                "speech-multi is waiting for {purpose} (pid {pid})"
            ));
        });
        callback
    })
}

/// Resolve the model files, installing them from the release when missing.
pub async fn resolve_gpu_files(input: &ResolveGpuFilesInput) -> Result<GpuFilePaths, String> {
    if let Some(local) = &input.config.gpu_local_root {
        let local = Path::new(local);
        let model = local.join(input.spec.model_file);
        let mmproj = local.join(input.spec.mmproj_file);
        if readable(&model).await && readable(&mmproj).await {
            return Ok(GpuFilePaths { model, mmproj });
        }
    }
    let root = gpu_model_root(&input.config, input.spec);
    let installed = GpuFilePaths {
        model: root.join(input.spec.model_file),
        mmproj: root.join(input.spec.mmproj_file),
    };
    if readable(&installed.model).await && readable(&installed.mmproj).await {
        return Ok(installed);
    }
    let data_root = PathBuf::from(&input.config.data_root);
    let lock_name = format!("model-{}", input.spec.archive);
    let lock = acquire_prepare_lock(
        &data_root,
        &lock_name,
        PrepareLockOptions {
            purpose: Some(format!("download model {}", input.spec.archive)),
            fields: BTreeMap::from([
                (
                    String::from("archive"),
                    Value::String(input.spec.archive.to_string()),
                ),
                (
                    String::from("provider"),
                    Value::String(input.spec.id.to_string()),
                ),
            ]),
            cancellation: Some(input.cancellation.clone()),
            on_waiting: waiting_callback(input.on_notice.clone()),
            poll_ms: None,
        },
    )
    .await
    .map_err(|error| error.to_string())?;
    let result = install_files(input, &root, &installed).await;
    lock.release().await;
    result
}

async fn install_files(
    input: &ResolveGpuFilesInput,
    root: &Path,
    installed: &GpuFilePaths,
) -> Result<GpuFilePaths, String> {
    if readable(&installed.model).await && readable(&installed.mmproj).await {
        return Ok(installed.clone());
    }
    let record =
        asset_for(&input.manifest, input.spec.archive).map_err(|error| error.to_string())?;
    let prepare_config = PrepareConfig {
        data_root: PathBuf::from(&input.config.data_root),
        base_url: input.config.release_base_url.clone(),
        manifest: input.manifest.clone(),
        cancellation: input.cancellation.clone(),
        progress_interval_ms: input.config.progress_interval_ms,
        segments: Some(input.config.download_segments),
        on_progress: input.on_progress.clone(),
        on_notice: input.on_notice.clone(),
    };
    let cached = fetch_archive(&prepare_config, input.spec.archive, record)
        .await
        .map_err(|error| error.to_string())?;
    if root.exists() {
        tokio::fs::remove_dir_all(root)
            .await
            .map_err(|error| error.to_string())?;
    }
    tokio::fs::create_dir_all(root)
        .await
        .map_err(|error| error.to_string())?;
    if input.cancellation.is_cancelled() {
        return Err(String::from("speech-multi cancellation requested"));
    }
    if let Err(error) = extract_tar_zst(&cached, root) {
        let _ = tokio::fs::remove_dir_all(root).await;
        return Err(error.to_string());
    }
    if !readable(&installed.model).await || !readable(&installed.mmproj).await {
        let _ = tokio::fs::remove_dir_all(root).await;
        return Err(format!(
            "speech-multi archive {} did not contain {} and {}",
            input.spec.archive, input.spec.model_file, input.spec.mmproj_file
        ));
    }
    Ok(installed.clone())
}

/// Path of the failure record for one data root.
#[must_use]
pub fn failure_path(data_root: &str) -> PathBuf {
    Path::new(data_root).join("gpu").join("last-error.json")
}

/// Record why a preparation failed; best effort only.
pub async fn record_failure(data_root: &str, provider_id: &str, message: &str) {
    let record = serde_json::json!({
        "at": iso_now(),
        "providerId": provider_id,
        "message": message,
    });
    let target = failure_path(data_root);
    if let Some(parent) = target.parent() {
        if tokio::fs::create_dir_all(parent).await.is_err() {
            return;
        }
    }
    if let Ok(text) = serde_json::to_string_pretty(&record) {
        let _ = tokio::fs::write(&target, format!("{text}\n")).await;
    }
}

fn iso_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("{seconds}")
}
