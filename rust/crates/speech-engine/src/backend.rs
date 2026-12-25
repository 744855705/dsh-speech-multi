//! One provider backend process: IPC v1, config hot reload, VRAM self-heal and idle exit.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};
use speech_platform::{
    acquire_file_lock, current_platform_id, AcquireLockOptions, FileLock, IpcListener, IpcStream,
    LockError, StalePolicy,
};
use speech_protocol::{
    encode_message, engine_endpoint, shared_config_path, CancellationToken, EngineError,
    EngineEvent, EngineRequest, EngineResponse, HelloResult, SharedConfig, StatusResult,
    TranscribeResult, ENGINE_PROTOCOL_VERSION,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, WriteHalf};
use tokio::sync::{broadcast, Mutex as AsyncMutex};

use crate::backend_log::append_backend_log;
use crate::catalog::{resolve_backend_provider, ProviderDescriptor};
use crate::client::unload_existing_provider;
use crate::gpu_ledger;
use crate::provider_factory::{create_provider, Provider, ProviderFactoryInput};
use crate::selection::{read_selections, selection_holders};
use crate::{current_host_facts, embedded_manifest, load_shared_config, ProviderFailure};

/// Options for starting one provider backend.
pub struct BackendOptions {
    pub data_root: PathBuf,
    pub provider_id: String,
}

/// A running backend handle.
pub struct RunningBackend {
    pub provider_id: String,
    pub lock_path: PathBuf,
    pub address: String,
    close: CancellationToken,
    join: tokio::task::JoinHandle<()>,
}

impl RunningBackend {
    /// Request shutdown.
    pub fn close(&self) {
        self.close.cancel();
    }

    /// A clone of the shutdown token.
    #[must_use]
    pub fn close_token(&self) -> CancellationToken {
        self.close.clone()
    }

    /// Wait until the backend has cleaned up and exited.
    pub async fn wait(&mut self) {
        let _ = (&mut self.join).await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigWatch {
    signature: Option<(Option<SystemTime>, u64)>,
}

fn watch_signature(path: &Path) -> ConfigWatch {
    match std::fs::metadata(path) {
        Ok(metadata) => ConfigWatch {
            signature: Some((metadata.modified().ok(), metadata.len())),
        },
        Err(_) => ConfigWatch { signature: None },
    }
}

fn fields_requiring_restart(old: &SharedConfig, next: &SharedConfig) -> bool {
    let mut left = old.clone();
    let mut right = next.clone();
    left.inference_timeout_ms = 0;
    right.inference_timeout_ms = 0;
    left.idle_timeout_ms = 0;
    right.idle_timeout_ms = 0;
    left.grace_ms = 0;
    right.grace_ms = 0;
    left.max_log_bytes = 0;
    right.max_log_bytes = 0;
    left.max_response_bytes = 0;
    right.max_response_bytes = 0;
    left != right
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

struct BackendShared {
    data_root: PathBuf,
    provider_id: String,
    host_facts: speech_protocol::HostFacts,
    manifest: speech_protocol::AssetManifest,
    worker_binary: PathBuf,
    token: String,
    config: Mutex<SharedConfig>,
    config_watch: Mutex<ConfigWatch>,
    provider: tokio::sync::RwLock<Option<Provider>>,
    active_requests: AtomicUsize,
    last_activity: Mutex<Instant>,
    shutdown: CancellationToken,
    events: broadcast::Sender<Value>,
    log_path: PathBuf,
    restart_pending: AtomicBool,
    shutdown_started: AtomicBool,
    restart_lock: tokio::sync::Mutex<()>,
}

impl BackendShared {
    fn current_config(&self) -> SharedConfig {
        self.config
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn touch_activity(&self) {
        let mut guard = self
            .last_activity
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *guard = Instant::now();
    }

    fn emitter(&self) -> crate::StateEmitter {
        let sender = self.events.clone();
        Arc::new(move |state: Value| {
            let _ = sender.send(state);
        })
    }

    async fn log(&self, message: &str) {
        let max_bytes = self.current_config().max_log_bytes;
        let line = format!("{} {}", now_millis(), message);
        append_backend_log(&self.log_path, &line, max_bytes).await;
    }

    async fn refresh_config(&self) -> bool {
        let path = shared_config_path(&self.data_root);
        let metadata = tokio::fs::metadata(&path).await.ok();
        let signature = metadata.map(|item| (item.modified().ok(), item.len()));
        {
            let mut watch = self
                .config_watch
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if watch.signature == signature {
                return false;
            }
            watch.signature = signature;
        }
        match load_shared_config(&self.data_root, &self.host_facts).await {
            Ok(next) => {
                let old = {
                    let mut guard = self
                        .config
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    let old = guard.clone();
                    *guard = next.clone();
                    old
                };
                if old != next {
                    if fields_requiring_restart(&old, &next) {
                        self.restart_pending.store(true, Ordering::SeqCst);
                    }
                    self.log("reloaded shared configuration").await;
                }
                true
            }
            Err(error) => {
                self.log(&format!("could not reload shared configuration: {error}"))
                    .await;
                false
            }
        }
    }

    async fn maybe_restart_provider(&self) {
        if !self.restart_pending.load(Ordering::SeqCst) {
            return;
        }
        if self.active_requests.load(Ordering::SeqCst) > 0 {
            return;
        }
        let _guard = self.restart_lock.lock().await;
        if !self.restart_pending.load(Ordering::SeqCst) {
            return;
        }
        {
            let provider = self.provider.read().await;
            if provider.as_ref().is_some_and(Provider::preparing) {
                return;
            }
        }
        let config = self.current_config();
        let Some((resolved, visible)) =
            resolve_backend_provider(&config, &self.provider_id, &self.host_facts)
        else {
            self.restart_pending.store(false, Ordering::SeqCst);
            self.log("configuration reload hid the active provider")
                .await;
            return;
        };
        let new_provider = match create_provider(ProviderFactoryInput {
            config: config.clone(),
            resolved,
            manifest: self.manifest.clone(),
            max_recording_seconds: visible.max_recording_seconds,
            host_facts: self.host_facts.clone(),
            worker_binary: self.worker_binary.clone(),
            emit: self.emitter(),
        }) {
            Ok(provider) => provider,
            Err(error) => {
                self.log(&format!(
                    "could not rebuild provider after configuration change: {error}"
                ))
                .await;
                return;
            }
        };
        new_provider.inspect();
        let old = {
            let mut guard = self.provider.write().await;
            guard.replace(new_provider)
        };
        if let Some(old) = old {
            old.dispose().await;
        }
        self.restart_pending.store(false, Ordering::SeqCst);
        self.log("reloaded provider after configuration change")
            .await;
    }

    async fn idle_exit_due(&self) -> bool {
        let config = self.current_config();
        if config.idle_timeout_ms == 0 {
            return false;
        }
        if self.active_requests.load(Ordering::SeqCst) > 0 {
            self.touch_activity();
            return false;
        }
        let preparing = {
            let provider = self.provider.read().await;
            provider.as_ref().is_some_and(Provider::preparing)
        };
        if preparing {
            self.touch_activity();
            return false;
        }
        let elapsed = {
            let guard = self
                .last_activity
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            guard.elapsed()
        };
        if elapsed < Duration::from_millis(config.idle_timeout_ms) {
            return false;
        }
        let holders = selection_holders(&self.data_root, &self.provider_id)
            .await
            .unwrap_or_default();
        if !holders.is_empty() {
            self.touch_activity();
            return false;
        }
        true
    }
}

struct ActiveGuard {
    shared: Arc<BackendShared>,
}

impl ActiveGuard {
    fn new(shared: Arc<BackendShared>) -> Self {
        shared.active_requests.fetch_add(1, Ordering::SeqCst);
        shared.touch_activity();
        Self { shared }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.shared.active_requests.fetch_sub(1, Ordering::SeqCst);
        self.shared.touch_activity();
    }
}

/// Start the backend for one provider.
///
/// Returns `None` when another live backend already owns the provider lock.
pub async fn start_backend(options: BackendOptions) -> Result<Option<RunningBackend>, String> {
    let data_root = options.data_root;
    let provider_id = options.provider_id;
    let endpoint = engine_endpoint(&data_root, &provider_id, current_platform_id());
    tokio::fs::create_dir_all(&endpoint.run_directory)
        .await
        .map_err(|error| error.to_string())?;
    let mut lock_holder = Some(
        match acquire_file_lock(
            &endpoint.lock_path,
            AcquireLockOptions {
                purpose: Some(format!("speech-engine:{provider_id}")),
                fields: BTreeMap::from([
                    (String::from("providerId"), json!(provider_id)),
                    (String::from("dataRoot"), json!(data_root.to_string_lossy())),
                    (String::from("address"), json!(endpoint.address)),
                ]),
                wait_ms: Some(0),
                poll_ms: Some(25),
                stale: StalePolicy::Clear,
                ..AcquireLockOptions::default()
            },
        )
        .await
        {
            Ok(lock) => lock,
            Err(LockError::Held(_)) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        },
    );
    let lock_token = lock_holder
        .as_ref()
        .map(|lock| lock.owner.token.clone())
        .unwrap_or_default();
    let result: Result<RunningBackend, String> = async {
        let listener =
            IpcListener::bind(std::path::Path::new(&endpoint.address)).map_err(|error| {
                format!(
                    "speech-multi could not listen on {}: {error}",
                    endpoint.address
                )
            })?;
        let host_facts = current_host_facts();
        let config = load_shared_config(&data_root, &host_facts)
            .await
            .map_err(|error| error.to_string())?;
        let manifest = embedded_manifest()?;
        let (resolved, visible) = resolve_backend_provider(&config, &provider_id, &host_facts)
            .ok_or_else(|| {
                format!("speech-multi provider {provider_id} is not visible on this host")
            })?;
        let descriptor: ProviderDescriptor = resolved.descriptor.clone();
        let gpu_like = descriptor.kind == "gpu"
            || descriptor.kind == "mimo"
            || (descriptor.kind == "xasr" && descriptor.device == "gpu");
        let started_at = now_millis();
        let log_path = endpoint.log_path.clone();
        let events = broadcast::channel::<Value>(64).0;
        let worker_binary = std::env::var_os("DSH_SPEECH_ENGINE_BIN")
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_else(|| PathBuf::from("dsh-speech-engine"));
        let shared = Arc::new(BackendShared {
            data_root: data_root.clone(),
            provider_id: provider_id.clone(),
            host_facts: host_facts.clone(),
            manifest: manifest.clone(),
            worker_binary: worker_binary.clone(),
            token: lock_token.clone(),
            config: Mutex::new(config.clone()),
            config_watch: Mutex::new(watch_signature(&shared_config_path(&data_root))),
            provider: tokio::sync::RwLock::new(None),
            active_requests: AtomicUsize::new(0),
            last_activity: Mutex::new(Instant::now()),
            shutdown: CancellationToken::new(),
            events,
            log_path: log_path.clone(),
            restart_pending: AtomicBool::new(false),
            shutdown_started: AtomicBool::new(false),
            restart_lock: tokio::sync::Mutex::new(()),
        });
        shared
            .log(&format!("starting backend for {provider_id}"))
            .await;
        if gpu_like {
            let stopped = speech_gpu::cleanup_orphans_for_provider(
                &data_root,
                &provider_id,
                &speech_gpu::host_profile_for(&config),
            )
            .await;
            if !stopped.is_empty() {
                shared
                    .log(&format!(
                        "stopped {} leftover runtime process(es) for {provider_id}",
                        stopped.len()
                    ))
                    .await;
            }
        }
        let provider = create_provider(ProviderFactoryInput {
            config,
            resolved,
            manifest,
            max_recording_seconds: visible.max_recording_seconds,
            host_facts,
            worker_binary,
            emit: shared.emitter(),
        })
        .map_err(|error| error.to_string())?;
        provider.inspect();
        *shared.provider.write().await = Some(provider);
        shared
            .log(&format!(
                "backend listening on {} (started {started_at})",
                endpoint.address
            ))
            .await;
        let shared_for_task = Arc::clone(&shared);
        let close = shared.shutdown.clone();
        let lock_path = endpoint.lock_path.clone();
        let address = endpoint.address.clone();
        let Some(owned_lock) = lock_holder.take() else {
            return Err(String::from("speech-multi backend lock is already taken"));
        };
        let join = tokio::spawn(async move {
            run_backend(shared_for_task, listener, owned_lock).await;
        });
        Ok(RunningBackend {
            provider_id: provider_id.clone(),
            lock_path,
            address,
            close,
            join,
        })
    }
    .await;
    match result {
        Ok(running) => Ok(Some(running)),
        Err(error) => {
            let lock = lock_holder.take();
            if let Some(lock) = lock {
                lock.release().await;
            }
            Err(error)
        }
    }
}

async fn run_backend(shared: Arc<BackendShared>, mut listener: IpcListener, lock: FileLock) {
    let mut connections = tokio::task::JoinSet::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = shared.shutdown.cancelled() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok(stream) => {
                        let shared_connection = Arc::clone(&shared);
                        connections.spawn(async move {
                            handle_connection(shared_connection, stream).await;
                        });
                    }
                    Err(error) => {
                        shared.log(&format!("backend accept error: {error}")).await;
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            _ = ticker.tick() => {
                shared.refresh_config().await;
                shared.maybe_restart_provider().await;
                if shared.idle_exit_due().await {
                    shared.shutdown.cancel();
                    break;
                }
            }
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    let provider = shared.provider.write().await.take();
    if let Some(provider) = provider {
        provider.dispose().await;
    }
    speech_gpu::release_provider_vram(&shared.data_root, &shared.provider_id, None).await;
    gpu_ledger::release_current(&shared.data_root, &shared.provider_id).await;
    drop(listener);
    lock.release().await;
    shared.log("backend closed").await;
}

struct ConnectionState {
    authenticated: AtomicBool,
    subscribed: AtomicBool,
    closed: AtomicBool,
}

async fn send_response(
    state: &ConnectionState,
    write: &Arc<AsyncMutex<WriteHalf<IpcStream>>>,
    response: &EngineResponse,
) {
    if state.closed.load(Ordering::SeqCst) {
        return;
    }
    let Ok(line) = encode_message(response) else {
        return;
    };
    let mut guard = write.lock().await;
    if guard.write_all(line.as_bytes()).await.is_err() {
        state.closed.store(true, Ordering::SeqCst);
        return;
    }
    let _ = guard.flush().await;
}

async fn send_event(
    state: &ConnectionState,
    write: &Arc<AsyncMutex<WriteHalf<IpcStream>>>,
    event: &EngineEvent,
) {
    if state.closed.load(Ordering::SeqCst) {
        return;
    }
    let Ok(line) = encode_message(event) else {
        return;
    };
    let mut guard = write.lock().await;
    if guard.write_all(line.as_bytes()).await.is_err() {
        state.closed.store(true, Ordering::SeqCst);
        return;
    }
    let _ = guard.flush().await;
}

fn ok_response(id: u64, result: Option<Value>) -> EngineResponse {
    EngineResponse::Ok { id, result }
}

fn error_response(id: u64, message: impl Into<String>, code: Option<&str>) -> EngineResponse {
    EngineResponse::Error {
        id,
        error: EngineError {
            message: message.into(),
            code: code.map(str::to_string),
        },
    }
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for index in 0..left.len() {
        difference |= left[index] ^ right[index];
    }
    difference == 0
}

async fn handle_connection(shared: Arc<BackendShared>, stream: IpcStream) {
    let (read_half, write_half) = tokio::io::split(stream);
    let write: Arc<AsyncMutex<WriteHalf<IpcStream>>> = Arc::new(AsyncMutex::new(write_half));
    let state = Arc::new(ConnectionState {
        authenticated: AtomicBool::new(false),
        subscribed: AtomicBool::new(false),
        closed: AtomicBool::new(false),
    });
    let state_for_events = Arc::clone(&state);
    let write_for_events = Arc::clone(&write);
    let shutdown_for_events = shared.shutdown.clone();
    let mut receiver = shared.events.subscribe();
    let event_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown_for_events.cancelled() => break,
                result = receiver.recv() => match result {
                    Ok(value) => {
                        if state_for_events.subscribed.load(Ordering::SeqCst)
                            && state_for_events.authenticated.load(Ordering::SeqCst)
                        {
                            let event = EngineEvent::Event {
                                event: String::from("state"),
                                data: value,
                            };
                            send_event(&state_for_events, &write_for_events, &event).await;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
    });
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    loop {
        line.clear();
        tokio::select! {
            () = shared.shutdown.cancelled() => break,
            result = reader.read_line(&mut line) => {
                match result {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            break;
        };
        let Ok(request) = serde_json::from_value::<EngineRequest>(value) else {
            let response = error_response(
                0,
                "speech engine received a malformed request",
                Some("protocol-error"),
            );
            send_response(&state, &write, &response).await;
            continue;
        };
        let close = handle_request(&shared, &state, &write, request).await;
        if close {
            break;
        }
    }
    state.closed.store(true, Ordering::SeqCst);
    event_task.abort();
}

async fn handle_request(
    shared: &Arc<BackendShared>,
    state: &Arc<ConnectionState>,
    write: &Arc<AsyncMutex<WriteHalf<IpcStream>>>,
    request: EngineRequest,
) -> bool {
    match request {
        EngineRequest::Hello {
            id,
            token,
            protocol,
            client_id: _,
            role: _,
        } => {
            if state.authenticated.load(Ordering::SeqCst) {
                send_response(
                    state,
                    write,
                    &error_response(id, "already authenticated", Some("protocol-error")),
                )
                .await;
                return false;
            }
            if protocol != ENGINE_PROTOCOL_VERSION {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        format!(
                            "speech engine protocol {protocol} does not match backend protocol {ENGINE_PROTOCOL_VERSION}"
                        ),
                        Some("protocol-mismatch"),
                    ),
                )
                .await;
                return true;
            }
            if !constant_time_eq(&token, &shared.token) {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine authentication failed",
                        Some("unauthorized"),
                    ),
                )
                .await;
                return true;
            }
            state.authenticated.store(true, Ordering::SeqCst);
            let result = HelloResult {
                protocol: ENGINE_PROTOCOL_VERSION,
                provider_id: shared.provider_id.clone(),
                engine_version: env!("CARGO_PKG_VERSION").to_string(),
                capabilities: vec![
                    String::from("prepare"),
                    String::from("cancel"),
                    String::from("transcribe"),
                    String::from("status"),
                    String::from("unload"),
                ],
            };
            send_response(
                state,
                write,
                &ok_response(id, serde_json::to_value(result).ok()),
            )
            .await;
            false
        }
        EngineRequest::Status { id } => {
            if !state.authenticated.load(Ordering::SeqCst) {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine request before authentication",
                        Some("unauthorized"),
                    ),
                )
                .await;
                return false;
            }
            shared.refresh_config().await;
            let guard = shared.provider.read().await;
            let Some(provider) = guard.as_ref() else {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine provider is not initialized",
                        Some("internal-error"),
                    ),
                )
                .await;
                return false;
            };
            let result = StatusResult {
                provider_id: shared.provider_id.clone(),
                preparation: provider.snapshot(),
                busy: shared.active_requests.load(Ordering::SeqCst) > 0,
                preparing: provider.preparing(),
            };
            send_response(
                state,
                write,
                &ok_response(id, serde_json::to_value(result).ok()),
            )
            .await;
            false
        }
        EngineRequest::Subscribe { id } => {
            if !state.authenticated.load(Ordering::SeqCst) {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine request before authentication",
                        Some("unauthorized"),
                    ),
                )
                .await;
                return false;
            }
            state.subscribed.store(true, Ordering::SeqCst);
            send_response(state, write, &ok_response(id, None)).await;
            let snapshot = {
                let guard = shared.provider.read().await;
                guard.as_ref().map(Provider::snapshot)
            };
            if let Some(snapshot) = snapshot {
                let event = EngineEvent::Event {
                    event: String::from("state"),
                    data: snapshot,
                };
                send_event(state, write, &event).await;
            }
            false
        }
        EngineRequest::Prepare { id } => {
            if !state.authenticated.load(Ordering::SeqCst) {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine request before authentication",
                        Some("unauthorized"),
                    ),
                )
                .await;
                return false;
            }
            shared.refresh_config().await;
            shared.touch_activity();
            let result = {
                let guard = shared.provider.read().await;
                match guard.as_ref() {
                    Some(provider) => provider.prepare().await,
                    None => Err(ProviderFailure::coded(
                        "speech engine provider is not initialized",
                        "internal-error",
                    )),
                }
            };
            match result {
                Ok(()) => send_response(state, write, &ok_response(id, None)).await,
                Err(error) => {
                    send_response(
                        state,
                        write,
                        &error_response(id, error.message, error.code.as_deref()),
                    )
                    .await
                }
            }
            false
        }
        EngineRequest::Cancel { id } => {
            if !state.authenticated.load(Ordering::SeqCst) {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine request before authentication",
                        Some("unauthorized"),
                    ),
                )
                .await;
                return false;
            }
            let result = {
                let guard = shared.provider.read().await;
                match guard.as_ref() {
                    Some(provider) => provider.cancel().await,
                    None => Err(ProviderFailure::coded(
                        "speech engine provider is not initialized",
                        "internal-error",
                    )),
                }
            };
            match result {
                Ok(()) => send_response(state, write, &ok_response(id, None)).await,
                Err(error) => {
                    send_response(
                        state,
                        write,
                        &error_response(id, error.message, error.code.as_deref()),
                    )
                    .await
                }
            }
            shared.touch_activity();
            false
        }
        EngineRequest::Unload { id } => {
            if !state.authenticated.load(Ordering::SeqCst) {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine request before authentication",
                        Some("unauthorized"),
                    ),
                )
                .await;
                return false;
            }
            if shared.active_requests.load(Ordering::SeqCst) > 0 {
                send_response(
                    state,
                    write,
                    &error_response(id, "speech-multi backend is busy", Some("busy")),
                )
                .await;
                return false;
            }
            let preparing = {
                let guard = shared.provider.read().await;
                guard.as_ref().is_some_and(Provider::preparing)
            };
            if preparing {
                send_response(
                    state,
                    write,
                    &error_response(id, "speech-multi backend is busy", Some("busy")),
                )
                .await;
                return false;
            }
            let holders = selection_holders(&shared.data_root, &shared.provider_id)
                .await
                .unwrap_or_default();
            if !holders.is_empty() {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech-multi provider is held by a client",
                        Some("held"),
                    ),
                )
                .await;
                return false;
            }
            let result = {
                let guard = shared.provider.read().await;
                match guard.as_ref() {
                    Some(provider) => provider.unload().await,
                    None => Ok(()),
                }
            };
            match result {
                Ok(()) => {
                    speech_gpu::release_provider_vram(&shared.data_root, &shared.provider_id, None)
                        .await;
                    send_response(state, write, &ok_response(id, None)).await;
                }
                Err(error) => {
                    send_response(
                        state,
                        write,
                        &error_response(id, error.message, error.code.as_deref()),
                    )
                    .await;
                }
            }
            shared.touch_activity();
            false
        }
        EngineRequest::Shutdown { id } => {
            if state.authenticated.load(Ordering::SeqCst) {
                if !shared.shutdown_started.swap(true, Ordering::SeqCst) {
                    send_response(state, write, &ok_response(id, None)).await;
                    let shared_shutdown = Arc::clone(shared);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        shared_shutdown.shutdown.cancel();
                    });
                }
            } else {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine request before authentication",
                        Some("unauthorized"),
                    ),
                )
                .await;
            }
            false
        }
        EngineRequest::Transcribe {
            id,
            audio,
            language,
            hotwords,
        } => {
            if !state.authenticated.load(Ordering::SeqCst) {
                send_response(
                    state,
                    write,
                    &error_response(
                        id,
                        "speech engine request before authentication",
                        Some("unauthorized"),
                    ),
                )
                .await;
                return false;
            }
            shared.refresh_config().await;
            let bytes = match speech_gpu::base64_decode(&audio) {
                Ok(bytes) if !bytes.is_empty() => bytes,
                _ => {
                    send_response(
                        state,
                        write,
                        &error_response(
                            id,
                            "speech-multi audio payload is empty or not valid base64",
                            Some("invalid-input"),
                        ),
                    )
                    .await;
                    return false;
                }
            };
            let _active = ActiveGuard::new(Arc::clone(shared));
            let result = transcribe_with_heal(shared, &bytes, &language, hotwords.as_deref()).await;
            match result {
                Ok(transcript) => {
                    let reply = TranscribeResult {
                        text: transcript.text,
                        audio_seconds: transcript.audio_seconds,
                        inference_seconds: transcript.inference_seconds,
                    };
                    send_response(
                        state,
                        write,
                        &ok_response(id, serde_json::to_value(reply).ok()),
                    )
                    .await;
                }
                Err(error) => {
                    send_response(
                        state,
                        write,
                        &error_response(id, error.message, error.code.as_deref()),
                    )
                    .await;
                }
            }
            false
        }
    }
}

async fn transcribe_attempt(
    shared: &Arc<BackendShared>,
    audio: &[u8],
    language: &str,
    hotwords: Option<&[String]>,
) -> Result<crate::Transcript, ProviderFailure> {
    let config = shared.current_config();
    let guard = shared.provider.read().await;
    let Some(provider) = guard.as_ref() else {
        return Err(ProviderFailure::coded(
            "speech engine provider is not initialized",
            "internal-error",
        ));
    };
    let future = provider.transcribe(audio, language, hotwords, &shared.shutdown);
    if config.inference_timeout_ms == 0 {
        future.await
    } else {
        match tokio::time::timeout(Duration::from_millis(config.inference_timeout_ms), future).await
        {
            Ok(result) => result,
            Err(_) => Err(ProviderFailure::coded(
                format!(
                    "speech-multi {} transcription timed out after {} ms",
                    shared.provider_id, config.inference_timeout_ms
                ),
                "timeout",
            )),
        }
    }
}

async fn heal_vram_conflicts(shared: &Arc<BackendShared>) {
    let held: HashSet<String> = read_selections(&shared.data_root)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.provider_id)
        .collect();
    for entry in speech_gpu::read_vram_reservations(&shared.data_root).await {
        if entry.provider_id == shared.provider_id || held.contains(&entry.provider_id) {
            continue;
        }
        let _ = unload_existing_provider(&shared.data_root, &entry.provider_id).await;
    }
}

async fn transcribe_with_heal(
    shared: &Arc<BackendShared>,
    audio: &[u8],
    language: &str,
    hotwords: Option<&[String]>,
) -> Result<crate::Transcript, ProviderFailure> {
    let first = transcribe_attempt(shared, audio, language, hotwords).await;
    match first {
        Err(error) if error.code.as_deref() == Some("insufficient-vram") => {
            heal_vram_conflicts(shared).await;
            shared
                .log("transcription insufficient-vram; retrying once after re-check")
                .await;
            transcribe_attempt(shared, audio, language, hotwords).await
        }
        other => other,
    }
}
