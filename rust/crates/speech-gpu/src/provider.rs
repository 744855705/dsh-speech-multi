//! One GPU recognizer provider backed by a resident llama.cpp server with CPU batch fallback.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use speech_audio::chunking::{plan_blocks, quietest_cut, ChunkingPolicy, PlanInput, Span};
use speech_audio::health::{
    check_transcript, trim_short_trailing_marks, HealthInput, HealthResult,
};
use speech_audio::vad::{detect_speech, VadOptions};
use speech_audio::{decode_wave, encode_wave};
use speech_protocol::state_file::random_hex;
use speech_protocol::{AssetManifest, CancellationToken, GpuBackend, ServerRecord, SharedConfig};

use crate::build::{
    ensure_llama_binary, find_runtime_sync, resolve_runtime, BuildInput, RuntimeKind,
};
use crate::detect::{detect_gpu_cached, DeviceClass, GpuDevice};
use crate::files::{
    installed_gpu_files, record_failure, resolve_gpu_files, GpuFilePaths, ResolveGpuFilesInput,
};
use crate::host::{host_profile_for, library_environment_for};
use crate::ledger::{
    release_provider_vram, release_vram_id, reserve_vram, update_provider_servers, VramError,
};
use crate::server::{transcribe_with_llama, LlamaRequest, LlamaServer, ServerOptions};
use crate::spec::{GpuInferenceProtocol, GpuModelSpec};

/// Result of one transcription.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub text: String,
    pub audio_seconds: f64,
    pub inference_seconds: f64,
}

/// Provider operation failure carrying an optional wire error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub message: String,
    pub code: Option<String>,
}

impl ProviderError {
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

impl std::fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}

impl From<String> for ProviderError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for ProviderError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<VramError> for ProviderError {
    fn from(error: VramError) -> Self {
        let code = error.code();
        let message = error.to_string();
        Self {
            message,
            code: code.map(str::to_string),
        }
    }
}

/// Emitter invoked whenever the provider state changes.
pub type StateEmitter = Arc<dyn Fn(Value) + Send + Sync>;

/// Construction inputs for one GPU provider.
pub struct GpuProviderOptions {
    pub config: SharedConfig,
    pub live_config: Arc<Mutex<SharedConfig>>,
    pub spec: &'static GpuModelSpec,
    pub max_recording_seconds: u64,
    pub manifest: AssetManifest,
    pub device: Option<GpuDevice>,
    pub system_memory_bytes: u64,
    pub emit: Option<StateEmitter>,
    pub on_log: Option<crate::server::LogCallback>,
}

struct Inner {
    config: SharedConfig,
    live_config: Arc<Mutex<SharedConfig>>,
    spec: &'static GpuModelSpec,
    max_recording_seconds: u64,
    manifest: AssetManifest,
    backend: GpuBackend,
    device_name: Option<String>,
    system_memory_bytes: u64,
    state: Mutex<Value>,
    emit: Option<StateEmitter>,
    on_log: Option<crate::server::LogCallback>,
    cancel: Mutex<Option<CancellationToken>>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    server: tokio::sync::Mutex<Option<Arc<LlamaServer>>>,
    keepalive: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    binary: Mutex<Option<PathBuf>>,
    files: Mutex<Option<GpuFilePaths>>,
    capacity: Mutex<u64>,
    queue: tokio::sync::Mutex<()>,
    pending: AtomicU32,
    consecutive_failures: AtomicU32,
    server_suspect: AtomicBool,
    reservation_id: Mutex<Option<String>>,
    lifetime: CancellationToken,
}

/// One GPU-backed recognizer.
#[derive(Clone)]
pub struct GpuProvider {
    inner: Arc<Inner>,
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

fn initial_state() -> Value {
    json!({
        "phase": "unprepared",
        "steps": [
            { "kind": "check", "status": "pending" },
            { "kind": "model", "status": "pending" },
            { "kind": "verify", "status": "pending" },
            { "kind": "load", "status": "pending" }
        ]
    })
}

fn standby_state() -> Value {
    json!({
        "phase": "standby",
        "steps": [
            { "kind": "check", "status": "complete" },
            { "kind": "model", "status": "complete" },
            { "kind": "verify", "status": "complete" },
            { "kind": "load", "status": "pending" }
        ]
    })
}

fn ready_state() -> Value {
    json!({
        "phase": "ready",
        "steps": [
            { "kind": "check", "status": "complete" },
            { "kind": "model", "status": "complete" },
            { "kind": "verify", "status": "complete" },
            { "kind": "load", "status": "complete" }
        ]
    })
}

fn loading_state(step: &str) -> Value {
    json!({
        "phase": "loading",
        "startedAt": now_millis(),
        "step": step,
        "steps": [
            { "kind": "check", "status": if step == "check" { "running" } else { "complete" } },
            { "kind": "model", "status": if step == "model" { "running" } else { "pending" } },
            { "kind": "verify", "status": if step == "verify" { "running" } else { "pending" } },
            { "kind": "load", "status": if step == "load" { "running" } else { "pending" } }
        ]
    })
}

fn phase_is_preparing(state: &Value) -> bool {
    matches!(
        state.get("phase").and_then(Value::as_str),
        Some("checking" | "downloading" | "loading" | "waking" | "cancelling")
    )
}

impl GpuProvider {
    /// Build one provider.
    #[must_use]
    pub fn new(options: GpuProviderOptions) -> Self {
        let backend = options
            .device
            .as_ref()
            .map(|device| device.backend)
            .or(options.config.gpu_backend)
            .unwrap_or(GpuBackend::OpenCl);
        let initial_capacity = options
            .config
            .gpu_vram_override_bytes
            .or_else(|| options.device.as_ref().map(|device| device.vram_bytes))
            .unwrap_or(0);
        Self {
            inner: Arc::new(Inner {
                config: options.config,
                live_config: options.live_config,
                spec: options.spec,
                max_recording_seconds: options.max_recording_seconds,
                manifest: options.manifest,
                backend,
                device_name: options.device.as_ref().map(|device| device.name.clone()),
                system_memory_bytes: options.system_memory_bytes,
                state: Mutex::new(initial_state()),
                emit: options.emit,
                on_log: options.on_log,
                cancel: Mutex::new(None),
                task: tokio::sync::Mutex::new(None),
                server: tokio::sync::Mutex::new(None),
                keepalive: tokio::sync::Mutex::new(None),
                binary: Mutex::new(None),
                files: Mutex::new(None),
                capacity: Mutex::new(initial_capacity),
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

    /// Current preparation state.
    #[must_use]
    pub fn snapshot(&self) -> Value {
        lock(&self.inner.state).clone()
    }

    /// Whether preparation or transcription is in flight.
    #[must_use]
    pub fn preparing(&self) -> bool {
        phase_is_preparing(&self.snapshot())
    }

    #[must_use]
    pub fn config(&self) -> &SharedConfig {
        &self.inner.config
    }

    /// Inspect local files without downloading or starting anything.
    pub fn inspect(&self) {
        let binary = if let Some(binary) = &self.inner.config.gpu_binary {
            Some(PathBuf::from(binary))
        } else {
            find_runtime_sync(&self.inner.config, self.inner.backend, RuntimeKind::Server)
        };
        let files = installed_gpu_files(&self.inner.config, self.inner.spec);
        let ready = binary.is_some() && files.is_some();
        if ready {
            *lock(&self.inner.binary) = binary;
            *lock(&self.inner.files) = files;
        }
        self.publish(if ready {
            standby_state()
        } else {
            initial_state()
        });
    }

    /// Start preparing the runtime and model files.
    pub async fn prepare(&self) {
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
            provider.install(cancel).await;
        });
        *guard = Some(handle);
    }

    async fn install(&self, cancel: CancellationToken) {
        self.publish(loading_state("check"));
        let profile = host_profile_for(&self.inner.config);
        let device_name = self.inner.device_name.clone();
        let state = Arc::new(self.clone());
        let emit_step = {
            let state = Arc::clone(&state);
            Arc::new(move |step: &str| {
                state.publish(loading_state(step));
            }) as Arc<dyn Fn(&str) + Send + Sync>
        };
        let progress_provider = self.clone();
        let on_progress: speech_assets::ProgressCallback =
            Arc::new(move |progress: speech_assets::DownloadProgress| {
                let mut state = json!({
                    "phase": "downloading",
                    "completedBytes": progress.completed_bytes,
                });
                if let Some(total) = progress.total_bytes {
                    state["totalBytes"] = json!(total);
                }
                progress_provider.publish(state);
            });
        let build_input = BuildInput {
            config: self.inner.config.clone(),
            manifest: self.inner.manifest.clone(),
            backend: self.inner.backend,
            device_name,
            cancellation: cancel.clone(),
            on_step: Some(emit_step),
            on_progress: Some(Arc::clone(&on_progress)),
            on_notice: None,
        };
        let files_input = ResolveGpuFilesInput {
            config: self.inner.config.clone(),
            spec: self.inner.spec,
            manifest: self.inner.manifest.clone(),
            cancellation: cancel.clone(),
            on_progress: Some(on_progress),
            on_notice: None,
        };
        let (binary_result, files_result) = tokio::join!(
            ensure_llama_binary(&build_input),
            resolve_gpu_files(&files_input)
        );
        if cancel.is_cancelled() {
            self.publish(json!({ "phase": "cancelled" }));
            return;
        }
        let (binary, files) = match (binary_result, files_result) {
            (Ok(binary), Ok(files)) => (binary, files),
            (Err(error), Ok(_)) => {
                self.fail(&error).await;
                return;
            }
            (Ok(_), Err(error)) => {
                self.fail(&error).await;
                return;
            }
            (Err(build_error), Err(file_error)) => {
                self.fail(&format!("{build_error}; {file_error}")).await;
                return;
            }
        };
        *lock(&self.inner.binary) = Some(binary.clone());
        *lock(&self.inner.files) = Some(files);
        let capacity = *lock(&self.inner.capacity);
        if capacity == 0 {
            let class = match self.inner.config.gpu_device_class {
                speech_protocol::GpuDeviceClass::Discrete => DeviceClass::Discrete,
                speech_protocol::GpuDeviceClass::Integrated => DeviceClass::Integrated,
                speech_protocol::GpuDeviceClass::Auto => DeviceClass::Auto,
            };
            let detected = detect_gpu_cached(
                self.inner.config.gpu_backend,
                &profile,
                class,
                self.inner.system_memory_bytes,
                Some(&binary),
            );
            let Some(device) = detected else {
                self.fail(&format!(
                    "speech-multi could not find an {} device: the runtime enumerated none",
                    crate::build::backend_name(self.inner.backend)
                ))
                .await;
                return;
            };
            let capacity = self
                .inner
                .config
                .gpu_vram_override_bytes
                .unwrap_or(device.vram_bytes);
            *lock(&self.inner.capacity) = capacity;
        }
        if cancel.is_cancelled() {
            self.publish(json!({ "phase": "cancelled" }));
            return;
        }
        let capacity = *lock(&self.inner.capacity);
        if capacity > 0 && self.inner.spec.required_bytes > capacity {
            self.fail(&format!(
                "speech-multi needs {:.1} GB for {}, but the device offers {:.1} GB",
                self.inner.spec.required_bytes as f64 / 1e9,
                self.inner.spec.label,
                capacity as f64 / 1e9
            ))
            .await;
            return;
        }
        self.publish(ready_state());
    }

    async fn fail(&self, message: &str) {
        self.publish(json!({ "phase": "failed", "message": message }));
        record_failure(&self.inner.config.data_root, self.inner.spec.id, message).await;
    }

    /// Cancel preparation and wait for it to settle.
    pub async fn cancel(&self) {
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

    fn capacity(&self) -> u64 {
        *lock(&self.inner.capacity)
    }

    fn inference_timeout_ms(&self) -> u64 {
        self.inner
            .live_config
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .inference_timeout_ms
    }

    async fn stop_server(&self) {
        let keepalive = self.inner.keepalive.lock().await.take();
        if let Some(handle) = keepalive {
            handle.abort();
        }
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
            self.inner.spec.id,
            None,
        )
        .await;
        let _ = update_provider_servers(
            Path::new(&self.inner.config.data_root),
            self.inner.spec.id,
            &[],
        )
        .await;
    }

    async fn ensure_server(
        &self,
        binary: &Path,
        files: &GpuFilePaths,
        signal: &CancellationToken,
    ) -> Result<Arc<LlamaServer>, ProviderError> {
        if self.inner.server_suspect.swap(false, Ordering::SeqCst) {
            self.stop_server().await;
        }
        let existing = {
            let guard = self.inner.server.lock().await;
            guard.as_ref().filter(|server| server.running()).cloned()
        };
        if let Some(server) = existing {
            self.arm_keepalive(Arc::clone(&server)).await;
            return Ok(server);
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
        let capacity = self.capacity();
        if capacity == 0 {
            return Err(ProviderError::new(format!(
                "speech-multi GPU capacity for {} is unavailable",
                self.inner.spec.id
            )));
        }
        let instance_id = format!(
            "{}-{}",
            std::process::id(),
            random_hex(6).map_err(|error| ProviderError::new(error.to_string()))?
        );
        let reservation = reserve_vram(
            Path::new(&self.inner.config.data_root),
            self.inner.spec.id,
            self.inner.spec.required_bytes,
            capacity,
            &instance_id,
        )
        .await?;
        let reservation_guard = ReservationGuard::new(
            Path::new(&self.inner.config.data_root),
            reservation.entry.id.clone(),
        );
        let profile = host_profile_for(&self.inner.config);
        let options = ServerOptions {
            binary: binary.to_path_buf(),
            files: files.clone(),
            protocol: self.inner.spec.protocol,
            threads: self.inner.config.threads,
            environment: library_environment_for(&self.inner.config, binary),
            on_log: self.inner.on_log.clone(),
            hotwords: Vec::new(),
            tuning: profile.server_tuning(),
            on_stopped: None,
        };
        let server = Arc::new(LlamaServer::new(options));
        let port = match server.start(signal).await {
            Ok(port) => port,
            Err(error) => {
                server.stop().await;
                reservation_guard.release().await;
                return Err(ProviderError::new(error));
            }
        };
        *lock(&self.inner.reservation_id) = Some(reservation_guard.commit());
        self.arm_keepalive(Arc::clone(&server)).await;
        let record = ServerRecord {
            pid: server.pid().unwrap_or(0),
            port,
            provider_id: self.inner.spec.id.to_string(),
            owner_pid: Some(std::process::id()),
            owner_token: None,
            owner_host: Some(speech_platform::current_hostname()),
        };
        let _ = update_provider_servers(
            Path::new(&self.inner.config.data_root),
            self.inner.spec.id,
            &[record],
        )
        .await;
        *guard = Some(Arc::clone(&server));
        Ok(server)
    }

    async fn arm_keepalive(&self, server: Arc<LlamaServer>) {
        let seconds = self.inner.config.keep_alive_seconds;
        if seconds == 0 {
            return;
        }
        let mut guard = self.inner.keepalive.lock().await;
        if guard.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        let mut failures = 0u32;
        let handle = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                if inner.lifetime.is_cancelled() || !server.running() {
                    break;
                }
                if inner.pending.load(Ordering::SeqCst) > 0 {
                    continue;
                }
                let token = CancellationToken::new();
                match tokio::time::timeout(Duration::from_secs(10), server.ping(&token)).await {
                    Ok(Ok(())) => failures = 0,
                    _ => {
                        failures += 1;
                        if failures >= 2 {
                            break;
                        }
                    }
                }
            }
        });
        *guard = Some(handle);
    }

    fn hotwords_for(&self, request: Option<&[String]>) -> Vec<String> {
        if !self.inner.spec.supports_hotwords {
            return Vec::new();
        }
        let requested: Vec<String> = request
            .unwrap_or(&[])
            .iter()
            .take(speech_audio::HOTWORD_CONFIG_LIMIT)
            .cloned()
            .collect();
        host_profile_for(&self.inner.config).hotword_limit(&requested)
    }

    fn cohere_chunks(samples: &[f32], sample_rate: usize) -> Vec<Span> {
        let total = samples.len();
        if total == 0 {
            return Vec::new();
        }
        let cap = (30.0 * sample_rate as f64).floor() as usize;
        if total <= cap {
            return vec![Span {
                start: 0,
                end: total,
            }];
        }
        let segments = detect_speech(samples, sample_rate, &VadOptions::default());
        let policy = ChunkingPolicy {
            block_seconds: 30.0,
            min_block_seconds: 10.0,
            hard_cap_seconds: 30.0,
        };
        plan_blocks(&PlanInput {
            total_samples: total,
            sample_rate,
            segments: &segments,
            policy: &policy,
            find_cut: Some(&|from, to| quietest_cut(samples, from as i64, to as i64)),
        })
    }

    fn join_chunks(parts: &[String]) -> String {
        let mut text = String::new();
        for part in parts {
            let piece = part.trim();
            if piece.is_empty() {
                continue;
            }
            let latin_end = text
                .chars()
                .next_back()
                .is_some_and(|character| character.is_ascii_alphanumeric());
            let latin_start = piece
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_alphanumeric());
            if !text.is_empty() && latin_end && latin_start {
                text.push(' ');
            }
            text.push_str(piece);
        }
        text
    }

    /// Transcribe one recording.
    pub async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        hotwords: Option<&[String]>,
        signal: &CancellationToken,
    ) -> Result<Transcript, ProviderError> {
        let binary = lock(&self.inner.binary).clone();
        let files = lock(&self.inner.files).clone();
        let (Some(binary), Some(files)) = (binary, files) else {
            return Err(ProviderError::new(format!(
                "speech-multi provider {} is not prepared",
                self.inner.spec.id
            )));
        };
        if signal.is_cancelled() || self.inner.lifetime.is_cancelled() {
            return Err(ProviderError::coded(
                "speech-multi request cancelled",
                "cancelled",
            ));
        }
        if self.inner.pending.load(Ordering::SeqCst) >= self.inner.config.max_pending {
            return Err(ProviderError::new(format!(
                "speech-multi queue for {} is full",
                self.inner.spec.id
            )));
        }
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        let _guard = PendingGuard(Arc::clone(&self.inner));
        let _queue = tokio::select! {
            queue = self.inner.queue.lock() => queue,
            () = signal.cancelled() => {
                return Err(ProviderError::coded(
                    "speech-multi request cancelled",
                    "cancelled",
                ));
            }
        };
        if signal.is_cancelled() {
            return Err(ProviderError::coded(
                "speech-multi request cancelled",
                "cancelled",
            ));
        }
        let wave = decode_wave(audio).map_err(|error| ProviderError::new(error.to_string()))?;
        let ceiling = self
            .inner
            .config
            .max_recording_seconds
            .unwrap_or(self.inner.max_recording_seconds);
        if wave.seconds > ceiling as f64 {
            return Err(ProviderError::new(format!(
                "speech-multi accepts at most {ceiling}s; got {:.1}s",
                wave.seconds
            )));
        }
        let limited_hotwords = self.hotwords_for(hotwords);
        let blocks: Vec<Span> =
            if self.inner.spec.protocol == GpuInferenceProtocol::OpenaiTranscription {
                Self::cohere_chunks(&wave.samples, wave.sample_rate as usize)
            } else {
                vec![Span {
                    start: 0,
                    end: wave.samples.len(),
                }]
            };
        let started = Instant::now();
        let mut parts = Vec::new();
        let mut inference_seconds = 0.0;
        for block in &blocks {
            if signal.is_cancelled() {
                return Err(ProviderError::coded(
                    "speech-multi request cancelled",
                    "cancelled",
                ));
            }
            let seconds = (block.end - block.start) as f64 / wave.sample_rate as f64;
            let segment: Vec<u8> = if blocks.len() == 1 {
                audio.to_vec()
            } else {
                encode_wave(&wave.samples[block.start..block.end], wave.sample_rate)
            };
            let request = RunRequest {
                binary: &binary,
                files: &files,
                audio: &segment,
                language,
                audio_seconds: seconds,
                signal,
                hotwords: &limited_hotwords,
            };
            let (text, seconds_taken) = self.run(&request).await?;
            inference_seconds += seconds_taken;
            if !text.is_empty() {
                parts.push(text);
            }
        }
        let text = if blocks.len() == 1 {
            parts.first().cloned().unwrap_or_default()
        } else {
            Self::join_chunks(&parts)
        };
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
                return Err(ProviderError::new(format!(
                    "speech-multi rejected the {} transcript ({}): {detail}",
                    self.inner.spec.id,
                    check.as_str()
                )));
            }
        }
        let total_seconds = if blocks.len() == 1 {
            inference_seconds
        } else {
            started.elapsed().as_secs_f64()
        };
        Ok(Transcript {
            text: trim_short_trailing_marks(&text),
            audio_seconds: wave.seconds,
            inference_seconds: total_seconds,
        })
    }

    async fn run(&self, request: &RunRequest<'_>) -> Result<(String, f64), ProviderError> {
        let started = Instant::now();
        let timeout_ms = self.inference_timeout_ms();
        let gpu_result: Result<String, ProviderError> = async {
            let server = self
                .ensure_server(request.binary, request.files, request.signal)
                .await?;
            let mut guard = ServerDropGuard::new(self);
            let raw_result = server
                .transcribe_with_timeout(
                    request.audio,
                    request.signal,
                    2048,
                    request.hotwords,
                    Some(request.language),
                    timeout_ms,
                )
                .await;
            guard.disarm();
            let raw = raw_result.map_err(|error| {
                let tail = server.log_tail(4);
                if tail.is_empty() {
                    ProviderError::new(error)
                } else {
                    ProviderError::new(format!("{error} [server log: {tail}]"))
                }
            })?;
            Ok(speech_audio::health::sanitize(&raw))
        }
        .await;
        match gpu_result {
            Ok(text) => {
                self.inner.consecutive_failures.store(0, Ordering::SeqCst);
                Ok((text, started.elapsed().as_secs_f64()))
            }
            Err(error) => {
                if request.signal.is_cancelled() {
                    return Err(error);
                }
                if error.code.as_deref() == Some("insufficient-vram") {
                    return Err(error);
                }
                let failures = self
                    .inner
                    .consecutive_failures
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
                if failures >= 2 || error.message.contains("timed out") {
                    self.inner.server_suspect.store(true, Ordering::SeqCst);
                }
                self.stop_server().await;
                let batch = resolve_runtime(&self.inner.config, self.inner.backend, RuntimeKind::Batch)
                    .await
                    .ok_or_else(|| {
                        ProviderError::new(format!(
                            "speech-multi {} GPU transcription failed ({}) and no batch runtime is available for {}; set gpuBinary or gpuRuntimeDir",
                            self.inner.spec.id,
                            error.message,
                            crate::build::backend_name(self.inner.backend)
                        ))
                    })?;
                let environment = library_environment_for(&self.inner.config, &batch);
                let result = transcribe_with_llama(&LlamaRequest {
                    binary: batch,
                    files: request.files.clone(),
                    audio: request.audio.to_vec(),
                    audio_seconds: request.audio_seconds,
                    threads: self.inner.config.threads,
                    cancellation: request.signal.clone(),
                    environment,
                    cpu: true,
                    protocol: self.inner.spec.protocol,
                    language: Some(request.language.to_string()),
                })
                .await;
                match result {
                    Ok(result) => Ok((result.text, result.inference_seconds)),
                    Err(cpu_error) => {
                        if request.signal.is_cancelled() {
                            return Err(ProviderError::coded(cpu_error, "cancelled"));
                        }
                        Err(ProviderError::new(format!(
                            "speech-multi {} GPU transcription failed ({}) and the CPU fallback also failed: {cpu_error}",
                            self.inner.spec.id, error.message
                        )))
                    }
                }
            }
        }
    }

    /// Stop the resident server and clear the VRAM reservation.
    pub async fn unload(&self) {
        self.stop_server().await;
        self.inspect();
    }

    /// Abort work and release every resource this provider owns.
    pub async fn dispose(&self) {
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

struct RunRequest<'a> {
    binary: &'a Path,
    files: &'a GpuFilePaths,
    audio: &'a [u8],
    language: &'a str,
    audio_seconds: f64,
    signal: &'a CancellationToken,
    hotwords: &'a [String],
}

struct PendingGuard(Arc<Inner>);

impl Drop for PendingGuard {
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
    provider: GpuProvider,
    armed: bool,
}

impl ServerDropGuard {
    fn new(provider: &GpuProvider) -> Self {
        Self {
            provider: provider.clone(),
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
        let provider = self.provider.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                provider
                    .inner
                    .server_suspect
                    .store(true, Ordering::SeqCst);
                provider.stop_server().await;
            });
        }
    }
}
