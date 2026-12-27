//! ONNX provider backed by an isolated `dsh-speech-engine worker` subprocess.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use speech_assets::{
    ensure_model, ensure_shared, is_installed, ModelAsset, ModelFamily, PrepareConfig,
};
use speech_audio::health::{
    check_transcript, trim_short_trailing_marks, HealthInput, HealthResult,
};
use speech_audio::{decode_wave, HOTWORD_CONFIG_LIMIT};
use speech_protocol::state_file::random_hex;
use speech_protocol::{AssetManifest, CancellationToken, SharedConfig};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};
use speech_platform::hidden_tokio_command;
use tokio::process::Child;

use crate::catalog::OnnxModelSpec;
use crate::{ProviderFailure, StateEmitter, Transcript};

struct Worker {
    child: Child,
    port: u16,
    token: String,
    hotwords_key: String,
}

async fn terminate_child(child: &mut Child, grace_ms: u64) {
    let Some(pid) = child.id() else {
        return;
    };
    let platform = speech_platform::host_profile(None);
    let label = format!("speech-multi worker {pid}");
    if let Err(error) = speech_platform::process::wait_for_exit(
        async {
            let _ = child.wait().await;
        },
        platform.terminate_tree(pid, grace_ms),
        speech_platform::process::CHILD_EXIT_WAIT_MS,
        &label,
    )
    .await
    {
        eprintln!("{error}");
    }
}

struct Inner {
    config: SharedConfig,
    live_config: Arc<std::sync::Mutex<SharedConfig>>,
    model: &'static OnnxModelSpec,
    max_recording_seconds: u64,
    manifest: AssetManifest,
    worker_binary: PathBuf,
    state: Mutex<Value>,
    emit: Option<StateEmitter>,
    cancel: Mutex<Option<CancellationToken>>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    worker: tokio::sync::Mutex<Option<Worker>>,
    root: Mutex<Option<PathBuf>>,
    queue: tokio::sync::Mutex<()>,
    pending: AtomicU32,
    worker_suspect: AtomicBool,
    lifetime: CancellationToken,
}

/// Construction inputs for one ONNX provider.
pub struct OnnxProviderOptions {
    pub config: SharedConfig,
    pub live_config: Arc<std::sync::Mutex<SharedConfig>>,
    pub model: &'static OnnxModelSpec,
    pub max_recording_seconds: u64,
    pub manifest: AssetManifest,
    pub worker_binary: PathBuf,
    pub emit: Option<StateEmitter>,
}

/// One ONNX-backed recognizer.
#[derive(Clone)]
pub struct OnnxProvider {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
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

fn model_family(model: &OnnxModelSpec) -> ModelFamily {
    if model.family == "xasr" {
        ModelFamily::Xasr
    } else {
        ModelFamily::Funasr
    }
}

fn marker_present(root: &Path, model: &OnnxModelSpec) -> bool {
    is_installed(root, model_family(model))
}

impl OnnxProvider {
    /// Build one ONNX provider.
    #[must_use]
    pub fn new(options: OnnxProviderOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: options.config,
                live_config: options.live_config,
                model: options.model,
                max_recording_seconds: options.max_recording_seconds,
                manifest: options.manifest,
                worker_binary: options.worker_binary,
                state: Mutex::new(initial_state()),
                emit: options.emit,
                cancel: Mutex::new(None),
                task: tokio::sync::Mutex::new(None),
                worker: tokio::sync::Mutex::new(None),
                root: Mutex::new(None),
                queue: tokio::sync::Mutex::new(()),
                pending: AtomicU32::new(0),
                worker_suspect: AtomicBool::new(false),
                lifetime: CancellationToken::new(),
            }),
        }
    }

    fn inference_timeout_ms(&self) -> u64 {
        self.inner
            .live_config
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .inference_timeout_ms
    }

    fn mark_worker_suspect(&self) {
        self.inner.worker_suspect.store(true, Ordering::SeqCst);
    }

    fn publish(&self, state: Value) {
        *lock(&self.inner.state) = state.clone();
        if let Some(emit) = &self.inner.emit {
            emit(state);
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> Value {
        lock(&self.inner.state).clone()
    }

    #[must_use]
    pub fn preparing(&self) -> bool {
        matches!(
            self.snapshot().get("phase").and_then(Value::as_str),
            Some("checking" | "downloading" | "loading" | "waking" | "cancelling")
        )
    }

    /// Inspect local model files without downloading or starting a worker.
    pub fn inspect(&self) {
        if self.preparing() {
            return;
        }
        let root = PathBuf::from(&self.inner.config.data_root).join(self.inner.model.root);
        if marker_present(&root, self.inner.model) {
            *lock(&self.inner.root) = Some(root);
            self.publish(standby_state());
        } else {
            *lock(&self.inner.root) = None;
            self.publish(initial_state());
        }
    }

    /// Start or join model preparation.
    pub async fn prepare(&self) -> Result<(), ProviderFailure> {
        let mut guard = self.inner.task.lock().await;
        if let Some(handle) = guard.as_ref() {
            if !handle.is_finished() {
                return Ok(());
            }
        }
        let cancel = CancellationToken::new();
        *lock(&self.inner.cancel) = Some(cancel.clone());
        let provider = self.clone();
        let handle = tokio::spawn(async move {
            provider.install(cancel).await;
        });
        *guard = Some(handle);
        Ok(())
    }

    async fn install(&self, cancel: CancellationToken) {
        self.publish(json!({ "phase": "checking", "step": "check", "startedAt": now_millis() }));
        let config = PrepareConfig {
            data_root: PathBuf::from(&self.inner.config.data_root),
            base_url: self.inner.config.release_base_url.clone(),
            manifest: self.inner.manifest.clone(),
            cancellation: cancel.clone(),
            progress_interval_ms: self.inner.config.progress_interval_ms,
            segments: Some(self.inner.config.download_segments),
            on_progress: None,
            on_notice: None,
        };
        let model = ModelAsset {
            id: self.inner.model.id.to_string(),
            family: model_family(self.inner.model),
            root: self.inner.model.root.to_string(),
            archive: self.inner.model.archive.to_string(),
        };
        let result: Result<PathBuf, String> = async {
            let root = ensure_model(&config, &model)
                .await
                .map_err(|error| error.to_string())?;
            // Shared VAD assets are an optimization: their absence degrades to energy detection.
            let _ = ensure_shared(&config).await;
            if cancel.is_cancelled() {
                return Err(String::from("speech-multi preparation cancelled"));
            }
            if !marker_present(&root, self.inner.model) {
                return Err(format!(
                    "speech-multi model {} is incomplete at {}",
                    self.inner.model.id,
                    root.display()
                ));
            }
            Ok(root)
        }
        .await;
        if cancel.is_cancelled() {
            self.publish(json!({ "phase": "cancelled" }));
            return;
        }
        match result {
            Ok(root) => {
                *lock(&self.inner.root) = Some(root);
                self.publish(ready_state());
            }
            Err(message) => {
                self.publish(json!({ "phase": "failed", "message": message }));
            }
        }
    }

    /// Cancel preparation and wait for it to settle.
    pub async fn cancel(&self) {
        if let Some(token) = lock(&self.inner.cancel).take() {
            token.cancel();
        }
        if let Some(handle) = self.inner.task.lock().await.take() {
            let _ = handle.await;
        }
        let phase = self
            .snapshot()
            .get("phase")
            .and_then(Value::as_str)
            .map(str::to_string);
        if matches!(
            phase.as_deref(),
            Some("downloading" | "loading" | "checking")
        ) {
            self.publish(json!({ "phase": "cancelled" }));
        }
    }

    async fn stop_worker(&self) {
        let worker = self.inner.worker.lock().await.take();
        if let Some(mut worker) = worker {
            terminate_child(&mut worker.child, 5_000).await;
        }
    }

    fn resolve_root(&self) -> Option<PathBuf> {
        if let Some(root) = lock(&self.inner.root).clone() {
            if marker_present(&root, self.inner.model) {
                return Some(root);
            }
        }
        let root = PathBuf::from(&self.inner.config.data_root).join(self.inner.model.root);
        if marker_present(&root, self.inner.model) {
            *lock(&self.inner.root) = Some(root.clone());
            return Some(root);
        }
        None
    }

    fn worker_payload(&self, root: &Path, hotwords: &[String]) -> Value {
        let mut payload = json!({
            "modelId": self.inner.model.id,
            "family": self.inner.model.family,
            "root": root.to_string_lossy(),
            "threads": self.inner.config.threads,
            "maxAudioBytes": self.inner.config.max_audio_bytes,
            "chunking": {
                "blockSeconds": self.inner.model.block_seconds,
                "minBlockSeconds": self.inner.model.min_block_seconds,
                "hardCapSeconds": self.inner.model.hard_cap_seconds,
            },
            "detection": {
                "threshold": self.inner.config.vad_threshold,
                "minSilenceSeconds": self.inner.config.min_silence_seconds,
                "minSpeechSeconds": self.inner.config.min_speech_seconds,
                "maxSpeechSeconds": self.inner.config.max_speech_seconds,
            },
        });
        if !hotwords.is_empty() {
            payload["hotwords"] = json!(hotwords);
        }
        let vad_directory = PathBuf::from(&self.inner.config.data_root).join("vad");
        if vad_directory.join("fsmn.onnx").exists() {
            payload["vadDirectory"] = json!(vad_directory.to_string_lossy());
        }
        payload
    }

    async fn ensure_worker(
        &self,
        signal: &CancellationToken,
        hotwords: &[String],
    ) -> Result<(u16, String), ProviderFailure> {
        let mut guard = self.inner.worker.lock().await;
        if self.inner.worker_suspect.swap(false, Ordering::SeqCst) {
            if let Some(mut stale) = guard.take() {
                terminate_child(&mut stale.child, 5_000).await;
            }
        }
        let hotwords_key = serde_json::to_string(hotwords).unwrap_or_default();
        if let Some(worker) = guard.as_mut() {
            let alive = matches!(worker.child.try_wait(), Ok(None));
            if alive && worker.hotwords_key == hotwords_key {
                return Ok((worker.port, worker.token.clone()));
            }
            if let Some(mut stale) = guard.take() {
                terminate_child(&mut stale.child, 5_000).await;
            }
        }
        let Some(root) = self.resolve_root() else {
            return Err(ProviderFailure::new(format!(
                "speech-multi provider {} is not prepared",
                self.inner.model.id
            )));
        };
        let payload = self.worker_payload(&root, hotwords);
        let token = random_hex(32).map_err(|error| ProviderFailure::new(error.to_string()))?;
        let mut child = hidden_tokio_command(&self.inner.worker_binary)
            .arg("worker")
            .arg("--payload")
            .arg(payload.to_string())
            .env("DSH_SPEECH_TOKEN", &token)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                ProviderFailure::new(format!(
                    "speech-multi could not start worker {}: {error}",
                    self.inner.worker_binary.display()
                ))
            })?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = stderr {
            let tail = Arc::clone(&tail);
            tokio::spawn(async move {
                let mut reader = stderr;
                let mut buffer = [0u8; 1024];
                while let Ok(count) = reader.read(&mut buffer).await {
                    if count == 0 {
                        break;
                    }
                    if let Ok(mut guard) = tail.lock() {
                        guard.push_str(&String::from_utf8_lossy(&buffer[..count]));
                        if guard.len() > 4000 {
                            let mut cut = guard.len() - 4000;
                            while !guard.is_char_boundary(cut) {
                                cut += 1;
                            }
                            let trimmed = guard[cut..].to_string();
                            *guard = trimmed;
                        }
                    }
                }
            });
        }
        let Some(stdout) = stdout else {
            return Err(ProviderFailure::new("speech-multi worker has no stdout"));
        };
        let mut reader = tokio::io::BufReader::new(stdout);
        let mut line = String::new();
        let read = reader.read_line(&mut line);
        let wait_ms = self.inner.config.prepare_timeout_ms.max(1);
        let result = tokio::select! {
            () = signal.cancelled() => Err(ProviderFailure::coded("speech-multi worker startup cancelled", "cancelled")),
            outcome = tokio::time::timeout(Duration::from_millis(wait_ms), read) => match outcome {
                Err(_) => Err(ProviderFailure::new("speech-multi worker did not report a port in time")),
                Ok(Err(error)) => Err(ProviderFailure::new(error.to_string())),
                Ok(Ok(0)) => Err(ProviderFailure::new("speech-multi worker exited before reporting a port")),
                Ok(Ok(_)) => Ok(()),
            },
        };
        if let Err(error) = result {
            terminate_child(&mut child, 5_000).await;
            let detail = lock(&tail).trim().to_string();
            return Err(if detail.is_empty() {
                error
            } else {
                ProviderFailure::new(format!("{}: {detail}", error.message))
            });
        }
        let port = serde_json::from_str::<Value>(line.trim())
            .ok()
            .and_then(|value| value.get("port").and_then(Value::as_u64))
            .and_then(|value| u16::try_from(value).ok())
            .ok_or_else(|| {
                ProviderFailure::new(format!(
                    "speech-multi worker reported an invalid port: {}",
                    line.trim()
                ))
            })?;
        *guard = Some(Worker {
            child,
            port,
            token: token.clone(),
            hotwords_key,
        });
        Ok((port, token))
    }

    /// Transcribe one recording.
    pub async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        hotwords: Option<&[String]>,
        signal: &CancellationToken,
    ) -> Result<Transcript, ProviderFailure> {
        let _ = language;
        if signal.is_cancelled() || self.inner.lifetime.is_cancelled() {
            return Err(ProviderFailure::coded(
                "speech-multi request cancelled",
                "cancelled",
            ));
        }
        if self.inner.pending.load(Ordering::SeqCst) >= self.inner.config.max_pending {
            return Err(ProviderFailure::new(format!(
                "speech-multi queue for {} is full",
                self.inner.model.id
            )));
        }
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        let _guard = PendingGuard(Arc::clone(&self.inner));
        let _queue = tokio::select! {
            queue = self.inner.queue.lock() => queue,
            () = signal.cancelled() => {
                return Err(ProviderFailure::coded(
                    "speech-multi request cancelled",
                    "cancelled",
                ));
            }
        };
        if signal.is_cancelled() {
            return Err(ProviderFailure::coded(
                "speech-multi request cancelled",
                "cancelled",
            ));
        }
        let wave = decode_wave(audio).map_err(|error| ProviderFailure::new(error.to_string()))?;
        if wave.seconds > self.inner.max_recording_seconds as f64 {
            return Err(ProviderFailure::new(format!(
                "speech-multi accepts at most {}s; got {:.1}s",
                self.inner.max_recording_seconds, wave.seconds
            )));
        }
        let hotwords: Vec<String> = hotwords
            .unwrap_or(&[])
            .iter()
            .take(HOTWORD_CONFIG_LIMIT)
            .filter(|term| !term.trim().is_empty())
            .cloned()
            .collect();
        let (port, token) = match self.ensure_worker(signal, &hotwords).await {
            Ok(value) => value,
            Err(error) => {
                if error.code.as_deref() != Some("cancelled") {
                    self.stop_worker().await;
                }
                return Err(error);
            }
        };
        let url = format!("http://127.0.0.1:{port}/transcribe");
        let client = reqwest::Client::new();
        let request = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "audio/wav")
            .body(audio.to_vec());
        let timeout_ms = self.inference_timeout_ms();
        let mut exchange_guard = WorkerDropGuard::new(self);
        let outcome = tokio::select! {
            () = signal.cancelled() => WorkerHttpOutcome::Cancelled,
            outcome = async {
                let exchange = async {
                    let response = request
                        .send()
                        .await
                        .map_err(|error| ProviderFailure::new(error.to_string()))?;
                    let status = response.status();
                    let body = response
                        .text()
                        .await
                        .map_err(|error| ProviderFailure::new(error.to_string()))?;
                    if !status.is_success() {
                        let excerpt: String = body.chars().take(200).collect();
                        return Err(ProviderFailure::new(format!(
                            "speech-multi worker answered {}: {excerpt}",
                            status.as_u16()
                        )));
                    }
                    Ok(body)
                };
                if timeout_ms == 0 {
                    match exchange.await {
                        Ok(body) => WorkerHttpOutcome::Ok(body),
                        Err(error) => WorkerHttpOutcome::BodyError(error.message),
                    }
                } else {
                    match tokio::time::timeout(Duration::from_millis(timeout_ms), exchange).await {
                        Ok(Ok(body)) => WorkerHttpOutcome::Ok(body),
                        Ok(Err(error)) => WorkerHttpOutcome::BodyError(error.message),
                        Err(_) => WorkerHttpOutcome::TimedOut(timeout_ms),
                    }
                }
            } => outcome,
        };
        exchange_guard.disarm();
        let body = match outcome {
            WorkerHttpOutcome::Ok(body) => body,
            WorkerHttpOutcome::Cancelled => {
                return Err(ProviderFailure::coded(
                    "speech-multi request cancelled",
                    "cancelled",
                ));
            }
            WorkerHttpOutcome::TimedOut(timeout_ms) => {
                self.mark_worker_suspect();
                self.stop_worker().await;
                return Err(ProviderFailure::coded(
                    format!("speech-multi worker transcription timed out after {timeout_ms} ms"),
                    "timeout",
                ));
            }
            WorkerHttpOutcome::BodyError(message) => {
                self.mark_worker_suspect();
                self.stop_worker().await;
                return Err(ProviderFailure::coded(message, "body-error"));
            }
        };
        let reply: WorkerReply = match serde_json::from_str(&body) {
            Ok(reply) => reply,
            Err(error) => {
                self.mark_worker_suspect();
                self.stop_worker().await;
                return Err(ProviderFailure::coded(
                    format!("invalid worker reply: {error}"),
                    "body-error",
                ));
            }
        };
        let text = speech_audio::health::sanitize(&reply.text);
        let verdict = check_transcript(&HealthInput {
            text: &reply.text,
            audio_seconds: reply.audio_seconds,
            speech_seconds: reply.speech_seconds,
        });
        if let HealthResult::Failed { check, detail } = verdict {
            if matches!(
                check,
                speech_audio::health::HealthCheck::Marker
                    | speech_audio::health::HealthCheck::Repetition
            ) {
                return Err(ProviderFailure::new(format!(
                    "speech-multi rejected the {} transcript ({}): {detail}",
                    self.inner.model.id,
                    check.as_str()
                )));
            }
        }
        Ok(Transcript {
            text: trim_short_trailing_marks(&text),
            audio_seconds: if reply.audio_seconds > 0.0 {
                reply.audio_seconds
            } else {
                wave.seconds
            },
            inference_seconds: reply.inference_seconds,
        })
    }

    /// Stop the worker and return to the local inspection state.
    pub async fn unload(&self) {
        self.stop_worker().await;
        self.inspect();
    }

    /// Abort preparation and stop the worker.
    pub async fn dispose(&self) {
        self.inner.lifetime.cancel();
        if let Some(token) = lock(&self.inner.cancel).take() {
            token.cancel();
        }
        if let Some(handle) = self.inner.task.lock().await.take() {
            let _ = handle.await;
        }
        self.stop_worker().await;
    }
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerReply {
    text: String,
    #[serde(default)]
    audio_seconds: f64,
    #[serde(default)]
    speech_seconds: Option<f64>,
    #[serde(default)]
    inference_seconds: f64,
}

struct PendingGuard(Arc<Inner>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::SeqCst);
    }
}

enum WorkerHttpOutcome {
    Ok(String),
    Cancelled,
    TimedOut(u64),
    BodyError(String),
}

struct WorkerDropGuard {
    provider: OnnxProvider,
    armed: bool,
}

impl WorkerDropGuard {
    fn new(provider: &OnnxProvider) -> Self {
        Self {
            provider: provider.clone(),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WorkerDropGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let provider = self.provider.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                provider.mark_worker_suspect();
                provider.stop_worker().await;
            });
        }
    }
}
