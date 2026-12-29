//! MiMo and X-ASR providers backed by resident CrispASR HTTP servers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use speech_assets::{extract_tar_zst, fetch_archive, PrepareConfig};
use speech_audio::decode_wave;
use speech_audio::health::{
    check_transcript, trim_short_trailing_marks, HealthInput, HealthResult,
};
use speech_gpu::{
    library_environment_for, release_provider_vram, release_vram_id, reserve_vram,
    update_provider_servers, GpuDevice, VramError,
};
use speech_platform::PrepareLockOptions;
use speech_protocol::state_file::random_hex;
use speech_protocol::{AssetManifest, CancellationToken, GpuBackend, ServerRecord, SharedConfig};

use crate::build::{ensure_crisp_binary, CrispBuildInput};
use crate::server::{CrispServer, CrispServerOptions};
use crate::spec::{
    mimo_language, mimo_model_root, mimo_paths, mimo_server_arguments, xasr_language, xasr_paths,
    xasr_server_arguments, MimoModelSpec, MimoPaths, XasrDevice, XasrModelSpec, XasrPaths,
};

/// Emitter invoked whenever the provider state changes.
pub type StateEmitter = Arc<dyn Fn(Value) + Send + Sync>;

/// Result of one CrispASR transcription.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrispTranscript {
    pub text: String,
    pub audio_seconds: f64,
    pub inference_seconds: f64,
}

/// Provider operation failure carrying an optional wire error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrispProviderError {
    pub message: String,
    pub code: Option<String>,
}

impl CrispProviderError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    #[must_use]
    pub fn coded(message: impl Into<String>, code: &str) -> Self {
        Self {
            message: message.into(),
            code: Some(code.to_string()),
        }
    }
}

impl std::fmt::Display for CrispProviderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CrispProviderError {}

impl From<String> for CrispProviderError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for CrispProviderError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<VramError> for CrispProviderError {
    fn from(error: VramError) -> Self {
        let code = error.code();
        let message = error.to_string();
        Self {
            message,
            code: code.map(str::to_string),
        }
    }
}

/// Construction inputs for one MiMo provider.
pub struct MimoProviderOptions {
    pub config: SharedConfig,
    pub live_config: Arc<Mutex<SharedConfig>>,
    pub spec: &'static MimoModelSpec,
    pub max_recording_seconds: u64,
    pub manifest: Option<AssetManifest>,
    pub device: Option<GpuDevice>,
    pub system_memory_bytes: u64,
    pub emit: Option<StateEmitter>,
    pub on_log: Option<crate::server::LogCallback>,
}

/// Construction inputs for one X-ASR provider.
pub struct XasrProviderOptions {
    pub config: SharedConfig,
    pub live_config: Arc<Mutex<SharedConfig>>,
    pub spec: &'static XasrModelSpec,
    pub max_recording_seconds: u64,
    pub manifest: Option<AssetManifest>,
    pub device: Option<GpuDevice>,
    pub system_memory_bytes: u64,
    pub emit: Option<StateEmitter>,
    pub on_log: Option<crate::server::LogCallback>,
}

#[derive(Debug, Clone, Copy)]
enum CrispSpec {
    Mimo(&'static MimoModelSpec),
    Xasr(&'static XasrModelSpec),
}

impl CrispSpec {
    fn id(self) -> &'static str {
        match self {
            Self::Mimo(spec) => spec.id,
            Self::Xasr(spec) => spec.id,
        }
    }

    fn required_bytes(self) -> u64 {
        match self {
            Self::Mimo(spec) => spec.required_bytes,
            Self::Xasr(spec) => spec.required_bytes.unwrap_or(0),
        }
    }
}

struct ResolvedPaths {
    binary: PathBuf,
    main: PathBuf,
    tokenizer: Option<PathBuf>,
}

impl ResolvedPaths {
    fn missing(&self) -> Vec<String> {
        let mut paths = vec![self.binary.clone(), self.main.clone()];
        if let Some(tokenizer) = &self.tokenizer {
            paths.push(tokenizer.clone());
        }
        paths
            .into_iter()
            .filter(|path| !path.exists())
            .map(|path| path.display().to_string())
            .collect()
    }
}

struct Inner {
    config: SharedConfig,
    live_config: Arc<Mutex<SharedConfig>>,
    spec: CrispSpec,
    max_recording_seconds: u64,
    manifest: Option<AssetManifest>,
    backend: GpuBackend,
    device_name: Option<String>,
    state: Mutex<Value>,
    emit: Option<StateEmitter>,
    on_log: Option<crate::server::LogCallback>,
    cancel: Mutex<Option<CancellationToken>>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    server: tokio::sync::Mutex<Option<Arc<CrispServer>>>,
    capacity: Mutex<u64>,
    queue: tokio::sync::Mutex<()>,
    pending: AtomicU32,
    consecutive_failures: AtomicU32,
    server_suspect: AtomicBool,
    reservation_id: Mutex<Option<String>>,
    lifetime: CancellationToken,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

#[derive(Clone)]
struct ProviderCore {
    inner: Arc<Inner>,
}

struct ProviderSettings {
    config: SharedConfig,
    live_config: Arc<Mutex<SharedConfig>>,
    on_log: Option<crate::server::LogCallback>,
}

impl ProviderCore {
    fn new(
        settings: ProviderSettings,
        spec: CrispSpec,
        max_recording_seconds: u64,
        manifest: Option<AssetManifest>,
        device: Option<GpuDevice>,
        _system_memory_bytes: u64,
        emit: Option<StateEmitter>,
    ) -> Self {
        let ProviderSettings {
            config,
            live_config,
            on_log,
        } = settings;
        let backend = device
            .as_ref()
            .map(|item| item.backend)
            .or(config.gpu_backend)
            .unwrap_or(GpuBackend::OpenCl);
        let capacity = config
            .gpu_vram_override_bytes
            .or_else(|| device.as_ref().map(|item| item.vram_bytes))
            .unwrap_or(0);
        let device_name = device.map(|item| item.name);
        Self {
            inner: Arc::new(Inner {
                config,
                live_config,
                spec,
                max_recording_seconds,
                manifest,
                backend,
                device_name,
                state: Mutex::new(json!({ "phase": "unprepared" })),
                emit,
                on_log,
                cancel: Mutex::new(None),
                task: tokio::sync::Mutex::new(None),
                server: tokio::sync::Mutex::new(None),
                capacity: Mutex::new(capacity),
                queue: tokio::sync::Mutex::new(()),
                pending: AtomicU32::new(0),
                consecutive_failures: AtomicU32::new(0),
                server_suspect: AtomicBool::new(false),
                reservation_id: Mutex::new(None),
                lifetime: CancellationToken::new(),
            }),
        }
    }

    fn publish(&self, state: Value) {
        *lock(&self.inner.state) = state.clone();
        if let Some(emit) = &self.inner.emit {
            emit(state);
        }
    }

    fn snapshot(&self) -> Value {
        lock(&self.inner.state).clone()
    }

    fn preparing(&self) -> bool {
        matches!(
            self.snapshot().get("phase").and_then(Value::as_str),
            Some("checking" | "downloading" | "loading" | "waking" | "cancelling")
        )
    }

    fn inference_timeout_ms(&self) -> u64 {
        self.inner
            .live_config
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .inference_timeout_ms
    }

    fn paths(&self) -> ResolvedPaths {
        match self.inner.spec {
            CrispSpec::Mimo(spec) => {
                let paths = mimo_paths(&self.inner.config, spec);
                ResolvedPaths {
                    binary: paths.binary,
                    main: paths.main,
                    tokenizer: Some(paths.tokenizer),
                }
            }
            CrispSpec::Xasr(spec) => {
                let paths = xasr_paths(&self.inner.config, spec);
                ResolvedPaths {
                    binary: paths.binary,
                    main: paths.model,
                    tokenizer: None,
                }
            }
        }
    }

    fn inspect(&self) {
        let missing = self.paths().missing();
        self.publish(if missing.is_empty() {
            json!({ "phase": "ready" })
        } else {
            json!({ "phase": "unprepared" })
        });
    }

    async fn prepare(&self) {
        if matches!(self.inner.spec, CrispSpec::Xasr(_)) {
            let missing = self.paths().missing();
            if missing.is_empty() {
                self.publish(json!({ "phase": "ready" }));
            } else {
                self.publish(json!({
                    "phase": "failed",
                    "message": format!(
                        "speech-multi {} is missing local files: {}",
                        self.inner.spec.id(),
                        missing.join(", ")
                    )
                }));
            }
            return;
        }
        let mut guard = self.inner.task.lock().await;
        if let Some(handle) = guard.as_ref() {
            if !handle.is_finished() {
                return;
            }
        }
        let cancel = CancellationToken::new();
        *lock(&self.inner.cancel) = Some(cancel.clone());
        let provider = self.clone();
        let handle = tokio::spawn(async move {
            provider.install_mimo(cancel).await;
        });
        *guard = Some(handle);
    }

    async fn install_mimo(&self, cancel: CancellationToken) {
        let CrispSpec::Mimo(spec) = self.inner.spec else {
            return;
        };
        self.publish(json!({ "phase": "loading", "startedAt": now_millis() }));
        let missing = self.paths().missing();
        if missing.is_empty() {
            self.publish(json!({ "phase": "ready" }));
            return;
        }
        if self.inner.config.mimo_binary.is_some()
            && !Path::new(self.inner.config.mimo_binary.as_deref().unwrap_or("")).exists()
        {
            self.publish(json!({
                "phase": "failed",
                "message": format!(
                    "speech-multi {} is missing local files: {}",
                    spec.id,
                    missing.join(", ")
                )
            }));
            return;
        }
        let model_root = mimo_model_root(&self.inner.config);
        let model_paths = mimo_paths(&self.inner.config, spec);
        let models_missing = !model_paths.main.exists() || !model_paths.tokenizer.exists();
        if models_missing {
            let Some(manifest) = self.inner.manifest.clone() else {
                self.publish(json!({
                    "phase": "failed",
                    "message": format!(
                        "speech-multi {} is missing local files: {}",
                        spec.id,
                        missing.join(", ")
                    )
                }));
                return;
            };
            let data_root = PathBuf::from(&self.inner.config.data_root);
            let lock_name = format!("model-{}", spec.archive);
            let acquired = match speech_platform::acquire_prepare_lock(
                &data_root,
                &lock_name,
                PrepareLockOptions {
                    purpose: Some(format!("download model {}", spec.archive)),
                    fields: BTreeMap::from([
                        (
                            String::from("archive"),
                            Value::String(spec.archive.to_string()),
                        ),
                        (String::from("provider"), Value::String(spec.id.to_string())),
                    ]),
                    cancellation: Some(cancel.clone()),
                    on_waiting: None,
                    poll_ms: None,
                },
            )
            .await
            {
                Ok(lock) => lock,
                Err(error) => {
                    self.fail_mimo(&error.to_string()).await;
                    return;
                }
            };
            let download_result: Result<(), String> = async {
                if model_paths.main.exists() && model_paths.tokenizer.exists() {
                    return Ok(());
                }
                let record = speech_assets::asset_for(&manifest, spec.archive)
                    .map_err(|error| error.to_string())?
                    .clone();
                let prepare_config = PrepareConfig {
                    data_root: data_root.clone(),
                    base_url: self.inner.config.release_base_url.clone(),
                    manifest,
                    cancellation: cancel.clone(),
                    progress_interval_ms: self.inner.config.progress_interval_ms,
                    segments: Some(self.inner.config.download_segments),
                    on_progress: None,
                    on_notice: None,
                };
                let cached = fetch_archive(&prepare_config, spec.archive, &record)
                    .await
                    .map_err(|error| error.to_string())?;
                if model_root.exists() {
                    tokio::fs::remove_dir_all(&model_root)
                        .await
                        .map_err(|error| error.to_string())?;
                }
                tokio::fs::create_dir_all(&model_root)
                    .await
                    .map_err(|error| error.to_string())?;
                if let Err(error) = extract_tar_zst(&cached, &model_root) {
                    let _ = tokio::fs::remove_dir_all(&model_root).await;
                    return Err(error.to_string());
                }
                if !model_paths.main.exists() || !model_paths.tokenizer.exists() {
                    let _ = tokio::fs::remove_dir_all(&model_root).await;
                    return Err(format!(
                        "speech-multi archive {} did not contain {} and {}",
                        spec.archive, spec.main_file, spec.tokenizer_file
                    ));
                }
                Ok(())
            }
            .await;
            acquired.release().await;
            if let Err(error) = download_result {
                if cancel.is_cancelled() {
                    self.publish(json!({ "phase": "cancelled" }));
                } else {
                    self.fail_mimo(&error).await;
                }
                return;
            }
        }
        if cancel.is_cancelled() {
            self.publish(json!({ "phase": "cancelled" }));
            return;
        }
        if self.inner.config.mimo_binary.is_none() {
            let provider = self.clone();
            let emit_step = Arc::new(move |_step: &str| {
                provider.publish(json!({
                    "phase": "loading",
                    "startedAt": now_millis()
                }));
            }) as crate::build::StepCallback;
            let input = CrispBuildInput {
                config: self.inner.config.clone(),
                backend: self.inner.backend,
                device_name: self.inner.device_name.clone(),
                cancellation: cancel.clone(),
                manifest: self.inner.manifest.clone(),
                on_step: Some(emit_step),
                on_progress: None,
                on_notice: None,
            };
            match ensure_crisp_binary(&input).await {
                Ok(_) => {}
                Err(error) => {
                    if cancel.is_cancelled() {
                        self.publish(json!({ "phase": "cancelled" }));
                    } else {
                        self.fail_mimo(&error).await;
                    }
                    return;
                }
            }
        }
        if cancel.is_cancelled() {
            self.publish(json!({ "phase": "cancelled" }));
            return;
        }
        let missing = self.paths().missing();
        if !missing.is_empty() {
            self.fail_mimo(&format!(
                "speech-multi {} is missing local files: {}",
                spec.id,
                missing.join(", ")
            ))
            .await;
            return;
        }
        self.publish(json!({ "phase": "ready" }));
    }

    async fn fail_mimo(&self, message: &str) {
        self.publish(json!({ "phase": "failed", "message": message }));
    }

    async fn cancel(&self) {
        if let Some(token) = lock(&self.inner.cancel).take() {
            token.cancel();
        }
        let handle = self.inner.task.lock().await.take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        let phase = self
            .snapshot()
            .get("phase")
            .and_then(Value::as_str)
            .map(str::to_string);
        if matches!(phase.as_deref(), Some("downloading" | "loading")) {
            self.publish(json!({ "phase": "cancelled" }));
        }
    }

    async fn stop_server(&self) {
        let server = self.inner.server.lock().await.take();
        if let Some(server) = server {
            server.stop().await;
        }
        let reservation = lock(&self.inner.reservation_id).take();
        if let Some(id) = reservation {
            release_vram_id(Path::new(&self.inner.config.data_root), &id).await;
        }
        release_provider_vram(
            Path::new(&self.inner.config.data_root),
            self.inner.spec.id(),
            None,
        )
        .await;
        let _ = update_provider_servers(
            Path::new(&self.inner.config.data_root),
            self.inner.spec.id(),
            &[],
        )
        .await;
    }

    async fn ensure_server(
        &self,
        paths: &ResolvedPaths,
        signal: &CancellationToken,
    ) -> Result<Arc<CrispServer>, CrispProviderError> {
        if self.inner.server_suspect.swap(false, Ordering::SeqCst) {
            self.stop_server().await;
        }
        let mut guard = self.inner.server.lock().await;
        if let Some(server) = guard.as_ref() {
            if server.running() {
                return Ok(Arc::clone(server));
            }
            let stale = guard.take();
            if let Some(server) = stale {
                server.stop().await;
            }
            let reservation = lock(&self.inner.reservation_id).take();
            if let Some(id) = reservation {
                release_vram_id(Path::new(&self.inner.config.data_root), &id).await;
            }
        }
        let required = self.inner.spec.required_bytes();
        let mut reservation_guard: Option<ReservationGuard> = None;
        if required > 0 {
            let capacity = *lock(&self.inner.capacity);
            if capacity == 0 {
                return Err(CrispProviderError::new(format!(
                    "speech-multi GPU capacity for {} is unavailable",
                    self.inner.spec.id()
                )));
            }
            let instance_id = format!(
                "{}-{}",
                std::process::id(),
                random_hex(6).map_err(|error| CrispProviderError::new(error.to_string()))?
            );
            let reservation = reserve_vram(
                Path::new(&self.inner.config.data_root),
                self.inner.spec.id(),
                required,
                capacity,
                &instance_id,
            )
            .await?;
            reservation_guard = Some(ReservationGuard::new(
                Path::new(&self.inner.config.data_root),
                reservation.entry.id.clone(),
            ));
        }
        let binary = paths.binary.clone();
        let main = paths.main.clone();
        let tokenizer = paths.tokenizer.clone();
        let threads = self.inner.config.threads;
        let device = match self.inner.spec {
            CrispSpec::Mimo(_) => XasrDevice::Gpu,
            CrispSpec::Xasr(spec) => spec.device,
        };
        let spec = self.inner.spec;
        let arguments: crate::server::ArgumentsCallback = Arc::new(move |port| match spec {
            CrispSpec::Mimo(_) => mimo_server_arguments(
                &MimoPaths {
                    binary: binary.clone(),
                    main: main.clone(),
                    tokenizer: tokenizer.clone().unwrap_or_default(),
                },
                port,
                threads,
            ),
            CrispSpec::Xasr(_) => xasr_server_arguments(
                &XasrPaths {
                    binary: binary.clone(),
                    model: main.clone(),
                },
                port,
                threads,
                device,
            ),
        });
        let chunk_seconds = match self.inner.spec {
            CrispSpec::Mimo(_) => None,
            CrispSpec::Xasr(_) => {
                Some(u32::try_from(self.inner.max_recording_seconds).unwrap_or(u32::MAX))
            }
        };
        let options = CrispServerOptions {
            binary: paths.binary.clone(),
            threads,
            environment: library_environment_for(&self.inner.config, &paths.binary),
            on_log: self.inner.on_log.clone(),
            arguments,
            chunk_seconds,
            chunk_overlap: Some(0),
            on_stopped: None,
        };
        let server = Arc::new(CrispServer::new(options));
        let port = match server.start(signal).await {
            Ok(port) => port,
            Err(error) => {
                server.stop().await;
                if let Some(guard) = reservation_guard.take() {
                    guard.release().await;
                }
                return Err(CrispProviderError::new(error));
            }
        };
        if let Some(guard) = reservation_guard.take() {
            *lock(&self.inner.reservation_id) = Some(guard.commit());
        }
        let record = ServerRecord {
            pid: server.pid().unwrap_or(0),
            port,
            provider_id: self.inner.spec.id().to_string(),
            owner_pid: Some(std::process::id()),
            owner_token: None,
            owner_host: Some(speech_platform::current_hostname()),
        };
        let _ = update_provider_servers(
            Path::new(&self.inner.config.data_root),
            self.inner.spec.id(),
            &[record],
        )
        .await;
        *guard = Some(Arc::clone(&server));
        Ok(server)
    }

    async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        signal: &CancellationToken,
    ) -> Result<CrispTranscript, CrispProviderError> {
        let paths = self.paths();
        let missing = paths.missing();
        if !missing.is_empty() {
            self.inspect();
            return Err(CrispProviderError::new(format!(
                "prepare {} before recording: missing {}",
                self.inner.spec.id(),
                missing.join(", ")
            )));
        }
        let phase = self
            .snapshot()
            .get("phase")
            .and_then(Value::as_str)
            .map(str::to_string);
        if phase.as_deref() != Some("ready") {
            self.inspect();
        }
        if signal.is_cancelled() || self.inner.lifetime.is_cancelled() {
            return Err(CrispProviderError::coded(
                "speech-multi request cancelled",
                "cancelled",
            ));
        }
        if self.inner.pending.load(Ordering::SeqCst) >= self.inner.config.max_pending {
            return Err(CrispProviderError::new(format!(
                "speech-multi queue for {} is full",
                self.inner.spec.id()
            )));
        }
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        let _guard = CrispPendingGuard(Arc::clone(&self.inner));
        let _queue = tokio::select! {
            queue = self.inner.queue.lock() => queue,
            () = signal.cancelled() => {
                return Err(CrispProviderError::coded(
                    "speech-multi request cancelled",
                    "cancelled",
                ));
            }
        };
        if signal.is_cancelled() {
            return Err(CrispProviderError::coded(
                "speech-multi request cancelled",
                "cancelled",
            ));
        }
        let wave =
            decode_wave(audio).map_err(|error| CrispProviderError::new(error.to_string()))?;
        if wave.seconds > self.inner.max_recording_seconds as f64 {
            return Err(CrispProviderError::new(format!(
                "speech-multi accepts at most {}s on this device tier; got {:.1}s",
                self.inner.max_recording_seconds, wave.seconds
            )));
        }
        let started = Instant::now();
        let language = match self.inner.spec {
            CrispSpec::Mimo(_) => mimo_language(language),
            CrispSpec::Xasr(_) => xasr_language(language),
        };
        let result: Result<String, CrispProviderError> = async {
            let server = self.ensure_server(&paths, signal).await?;
            let mut guard = ServerDropGuard::new(self);
            let raw_result = server
                .transcribe_with_timeout(audio, signal, &language, self.inference_timeout_ms())
                .await;
            guard.disarm();
            let raw = raw_result.map_err(|error| {
                let tail = server.log_tail(4);
                if tail.is_empty() {
                    CrispProviderError::new(error)
                } else {
                    CrispProviderError::new(format!("{error} [server log: {tail}]"))
                }
            })?;
            Ok(speech_audio::health::sanitize(&raw))
        }
        .await;
        let raw = match result {
            Ok(text) => {
                self.inner.consecutive_failures.store(0, Ordering::SeqCst);
                text
            }
            Err(error) => {
                if !signal.is_cancelled() && error.code.as_deref() != Some("insufficient-vram") {
                    let failures = self
                        .inner
                        .consecutive_failures
                        .fetch_add(1, Ordering::SeqCst)
                        + 1;
                    if failures >= 2 || error.message.contains("timed out") {
                        self.inner.server_suspect.store(true, Ordering::SeqCst);
                    }
                    self.stop_server().await;
                }
                return Err(error);
            }
        };
        let text = trim_short_trailing_marks(&raw);
        let verdict = check_transcript(&HealthInput {
            text: &text,
            audio_seconds: wave.seconds,
            speech_seconds: Some(wave.seconds),
        });
        if let HealthResult::Failed { check, detail } = verdict {
            if matches!(
                check,
                speech_audio::health::HealthCheck::Marker
                    | speech_audio::health::HealthCheck::Repetition
            ) {
                self.stop_server().await;
                return Err(CrispProviderError::new(format!(
                    "speech-multi rejected the {} transcript ({}): {detail}",
                    self.inner.spec.id(),
                    check.as_str()
                )));
            }
        }
        Ok(CrispTranscript {
            text,
            audio_seconds: wave.seconds,
            inference_seconds: started.elapsed().as_secs_f64(),
        })
    }

    async fn unload(&self) {
        self.stop_server().await;
        self.inspect();
    }

    async fn dispose(&self) {
        self.inner.lifetime.cancel();
        if let Some(token) = lock(&self.inner.cancel).take() {
            token.cancel();
        }
        let handle = self.inner.task.lock().await.take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        self.stop_server().await;
    }
}

struct CrispPendingGuard(Arc<Inner>);

impl Drop for CrispPendingGuard {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::SeqCst);
    }
}

struct ReservationGuard {
    data_root: PathBuf,
    id: String,
    committed: bool,
}

impl ReservationGuard {
    fn new(data_root: &Path, id: String) -> Self {
        Self {
            data_root: data_root.to_path_buf(),
            id,
            committed: false,
        }
    }

    fn commit(mut self) -> String {
        self.committed = true;
        self.id.clone()
    }

    async fn release(mut self) {
        if self.committed {
            return;
        }
        self.committed = true;
        release_vram_id(&self.data_root, &self.id).await;
    }
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let data_root = self.data_root.clone();
        let id = self.id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                release_vram_id(&data_root, &id).await;
            });
        } else {
            std::thread::spawn(move || {
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    runtime.block_on(release_vram_id(&data_root, &id));
                }
            });
        }
    }
}

struct ServerDropGuard {
    core: ProviderCore,
    armed: bool,
}

impl ServerDropGuard {
    fn new(core: &ProviderCore) -> Self {
        Self {
            core: core.clone(),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ServerDropGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let core = self.core.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                core.inner.server_suspect.store(true, Ordering::SeqCst);
                core.stop_server().await;
            });
        }
    }
}

/// One MiMo-backed recognizer.
#[derive(Clone)]
pub struct MimoProvider {
    core: ProviderCore,
}

impl MimoProvider {
    /// Build one MiMo provider.
    #[must_use]
    pub fn new(options: MimoProviderOptions) -> Self {
        Self {
            core: ProviderCore::new(
                ProviderSettings {
                    config: options.config,
                    live_config: options.live_config,
                    on_log: options.on_log,
                },
                CrispSpec::Mimo(options.spec),
                options.max_recording_seconds,
                options.manifest,
                options.device,
                options.system_memory_bytes,
                options.emit,
            ),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> Value {
        self.core.snapshot()
    }

    #[must_use]
    pub fn preparing(&self) -> bool {
        self.core.preparing()
    }

    pub fn inspect(&self) {
        self.core.inspect();
    }

    pub async fn prepare(&self) {
        self.core.prepare().await;
    }

    pub async fn cancel(&self) {
        self.core.cancel().await;
    }

    pub async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        signal: &CancellationToken,
    ) -> Result<CrispTranscript, CrispProviderError> {
        self.core.transcribe(audio, language, signal).await
    }

    pub async fn unload(&self) {
        self.core.unload().await;
    }

    pub async fn dispose(&self) {
        self.core.dispose().await;
    }
}

/// One X-ASR-backed recognizer.
#[derive(Clone)]
pub struct XasrProvider {
    core: ProviderCore,
}

impl XasrProvider {
    /// Build one X-ASR provider.
    #[must_use]
    pub fn new(options: XasrProviderOptions) -> Self {
        Self {
            core: ProviderCore::new(
                ProviderSettings {
                    config: options.config,
                    live_config: options.live_config,
                    on_log: options.on_log,
                },
                CrispSpec::Xasr(options.spec),
                options.max_recording_seconds,
                options.manifest,
                options.device,
                options.system_memory_bytes,
                options.emit,
            ),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> Value {
        self.core.snapshot()
    }

    #[must_use]
    pub fn preparing(&self) -> bool {
        self.core.preparing()
    }

    pub fn inspect(&self) {
        self.core.inspect();
    }

    pub async fn prepare(&self) {
        self.core.prepare().await;
    }

    pub async fn cancel(&self) {
        self.core.cancel().await;
    }

    pub async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        signal: &CancellationToken,
    ) -> Result<CrispTranscript, CrispProviderError> {
        self.core.transcribe(audio, language, signal).await
    }

    pub async fn unload(&self) {
        self.core.unload().await;
    }

    pub async fn dispose(&self) {
        self.core.dispose().await;
    }
}
