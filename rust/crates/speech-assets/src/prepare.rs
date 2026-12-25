//! Model acquisition: inspect what is on disk, then download, verify and expand what is missing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use speech_platform::{
    acquire_prepare_lock, PrepareLockError, PrepareLockOptions, PrepareWaitCallback,
};
use speech_protocol::{AssetManifest, AssetManifestError, AssetRecord, CancellationToken};
use tokio::io::AsyncWriteExt as _;

use crate::assets::{asset_for, asset_url};
use crate::download::{
    download_archive, verify_file, DownloadError, DownloadOptions, ProgressCallback,
};
use crate::tar::{extract_tar_zst, ExtractError};

/// Archive holding both voice-activity detectors, shared by every model.
pub const VAD_ARCHIVE: &str = "vad.tar.zst";

/// Errors raised while preparing model or shared assets.
#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error("speech-multi download wait cancelled")]
    Cancelled,
    #[error(transparent)]
    Manifest(#[from] AssetManifestError),
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Lock(#[from] PrepareLockError),
    #[error(transparent)]
    Extract(#[from] ExtractError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("speech-multi archive did not match the published digest after joining {parts} parts")]
    JoinedDigest { parts: usize },
    #[error("speech-multi archive {archive} did not contain {root}")]
    MissingContent { archive: String, root: String },
}

/// Model family whose marker file proves completeness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFamily {
    Xasr,
    Funasr,
}

impl ModelFamily {
    /// Marker file inside the model root.
    #[must_use]
    pub fn marker(self) -> &'static str {
        match self {
            Self::Xasr => "tokens.txt",
            Self::Funasr => "llm.int8.onnx",
        }
    }
}

/// One model's on-disk layout and published archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelAsset {
    pub id: String,
    pub family: ModelFamily,
    pub root: String,
    pub archive: String,
}

/// Locations, manifest, cancellation and callbacks shared by one preparation.
pub type NoticeCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct PrepareConfig {
    pub data_root: PathBuf,
    pub base_url: String,
    pub manifest: AssetManifest,
    pub cancellation: CancellationToken,
    pub progress_interval_ms: u64,
    pub segments: Option<u32>,
    pub on_progress: Option<ProgressCallback>,
    pub on_notice: Option<NoticeCallback>,
}

/// Shared asset locations resolved for one model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharedPaths {
    /// Directory holding the voice-activity detectors, when the shared archive is installed.
    pub vad: Option<PathBuf>,
}

/// Where one model's files live.
#[must_use]
pub fn model_root(data_root: &Path, model: &ModelAsset) -> PathBuf {
    data_root.join(&model.root)
}

/// Where archives are cached before expansion.
#[must_use]
pub fn archive_cache(data_root: &Path, model: &ModelAsset) -> PathBuf {
    data_root.join(".cache").join(&model.archive)
}

/// Whether a model is already installed, proven by its family marker file.
#[must_use]
pub fn is_installed(root: &Path, family: ModelFamily) -> bool {
    root.join(family.marker()).exists()
}

/// Check the shared archive independently of any model.
#[must_use]
pub fn is_shared_installed(data_root: &Path) -> bool {
    data_root.join("vad").join("fsmn.onnx").exists()
}

fn download_options(config: &PrepareConfig) -> DownloadOptions {
    DownloadOptions {
        cancellation: config.cancellation.clone(),
        segments: config.segments,
        progress_interval_ms: Some(config.progress_interval_ms),
        on_progress: config.on_progress.clone(),
    }
}

fn waiting_callback(
    on_notice: Option<NoticeCallback>,
    fallback: &'static str,
) -> Option<PrepareWaitCallback> {
    on_notice.map(|notice| {
        let callback: PrepareWaitCallback = Arc::new(move |owner, _path| {
            let purpose = owner
                .and_then(|item| item.purpose.as_deref())
                .unwrap_or(fallback);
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

/// Concatenate the slices of one archive and verify the result.
pub async fn join_parts(
    slices: &[PathBuf],
    destination: &Path,
    record: &AssetRecord,
) -> Result<(), PrepareError> {
    let _ = tokio::fs::remove_file(destination).await;
    {
        let mut output = tokio::fs::File::create(destination).await?;
        for slice in slices {
            let mut input = tokio::fs::File::open(slice).await?;
            tokio::io::copy(&mut input, &mut output).await?;
        }
        output.flush().await?;
    }
    if !verify_file(destination, record).await {
        let _ = tokio::fs::remove_file(destination).await;
        return Err(PrepareError::JoinedDigest {
            parts: slices.len(),
        });
    }
    Ok(())
}

/// Fetch one archive into the cache, reassembling it when published in parts.
pub async fn fetch_archive(
    config: &PrepareConfig,
    archive: &str,
    record: &AssetRecord,
) -> Result<PathBuf, PrepareError> {
    let cache_dir = config.data_root.join(".cache");
    tokio::fs::create_dir_all(&cache_dir).await?;
    let cached = cache_dir.join(archive);
    let options = download_options(config);
    let Some(parts) = record.parts.as_ref() else {
        if !verify_file(&cached, record).await {
            download_archive(
                &asset_url(&config.base_url, Some(record), archive),
                &cached,
                record,
                &options,
            )
            .await?;
        }
        return Ok(cached);
    };
    if verify_file(&cached, record).await {
        return Ok(cached);
    }
    let mut slices = Vec::new();
    for part in parts {
        let slice = cache_dir.join(&part.name);
        let part_record = AssetRecord {
            sha256: part.sha256.clone(),
            bytes: part.bytes,
            release: record.release.clone(),
            parts: None,
        };
        if !verify_file(&slice, &part_record).await {
            download_archive(
                &asset_url(&config.base_url, Some(record), &part.name),
                &slice,
                &part_record,
                &options,
            )
            .await?;
        }
        slices.push(slice);
    }
    if config.cancellation.is_cancelled() {
        return Err(PrepareError::Cancelled);
    }
    join_parts(&slices, &cached, record).await?;
    for slice in &slices {
        let _ = tokio::fs::remove_file(slice).await;
    }
    Ok(cached)
}

async fn remove_root(root: &Path) -> Result<(), PrepareError> {
    match tokio::fs::remove_dir_all(root).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Make a model available on disk.
pub async fn ensure_model(
    config: &PrepareConfig,
    model: &ModelAsset,
) -> Result<PathBuf, PrepareError> {
    let root = model_root(&config.data_root, model);
    if is_installed(&root, model.family) {
        return Ok(root);
    }
    let lock = acquire_prepare_lock(
        &config.data_root,
        &format!("model-{}", model.archive),
        PrepareLockOptions {
            purpose: Some(format!("download model {}", model.archive)),
            fields: BTreeMap::from([
                (
                    String::from("archive"),
                    Value::String(model.archive.clone()),
                ),
                (String::from("provider"), Value::String(model.id.clone())),
            ]),
            cancellation: Some(config.cancellation.clone()),
            on_waiting: waiting_callback(config.on_notice.clone(), "another model preparation"),
            poll_ms: None,
        },
    )
    .await?;
    let result: Result<PathBuf, PrepareError> = async {
        if is_installed(&root, model.family) {
            return Ok(root.clone());
        }
        let record = asset_for(&config.manifest, &model.archive)?;
        let cached = archive_cache(&config.data_root, model);
        tokio::fs::create_dir_all(config.data_root.join(".cache")).await?;
        fetch_archive(config, &model.archive, record).await?;
        if config.cancellation.is_cancelled() {
            return Err(PrepareError::Cancelled);
        }
        remove_root(&root).await?;
        if let Err(error) = extract_tar_zst(&cached, &config.data_root) {
            let _ = tokio::fs::remove_dir_all(&root).await;
            return Err(error.into());
        }
        if !is_installed(&root, model.family) {
            return Err(PrepareError::MissingContent {
                archive: model.archive.clone(),
                root: model.root.clone(),
            });
        }
        Ok(root.clone())
    }
    .await;
    lock.release().await;
    result
}

/// Make the shared archives available.
pub async fn ensure_shared(config: &PrepareConfig) -> Result<SharedPaths, PrepareError> {
    let vad = config.data_root.join("vad");
    tokio::fs::create_dir_all(config.data_root.join(".cache")).await?;
    if is_shared_installed(&config.data_root) {
        return Ok(SharedPaths { vad: Some(vad) });
    }
    let lock = acquire_prepare_lock(
        &config.data_root,
        &format!("shared-{VAD_ARCHIVE}"),
        PrepareLockOptions {
            purpose: Some(format!("download shared assets {VAD_ARCHIVE}")),
            fields: BTreeMap::from([(
                String::from("archive"),
                Value::String(VAD_ARCHIVE.to_string()),
            )]),
            cancellation: Some(config.cancellation.clone()),
            on_waiting: waiting_callback(
                config.on_notice.clone(),
                "another shared-asset preparation",
            ),
            poll_ms: None,
        },
    )
    .await?;
    let result: Result<SharedPaths, PrepareError> = async {
        let Some(record) = config.manifest.files.get(VAD_ARCHIVE) else {
            return Ok(SharedPaths { vad: None });
        };
        let cached = fetch_archive(config, VAD_ARCHIVE, record).await?;
        extract_tar_zst(&cached, &config.data_root)?;
        Ok(SharedPaths {
            vad: Some(vad.clone()),
        })
    }
    .await;
    lock.release().await;
    result
}
