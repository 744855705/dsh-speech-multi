//! Client for one provider backend over local IPC.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::Value;
use speech_platform::{
    current_platform_id, hidden_tokio_command, is_file_lock_held, lock_owner_alive, read_lock_file,
    IpcStream, PlatformId,
};
use speech_protocol::{
    encode_message, engine_endpoint, CancellationToken, EngineClientRole, EngineEvent,
    EngineRequest, HelloResult, StatusResult, TranscribeResult, ENGINE_PROTOCOL_VERSION,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, WriteHalf};
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use crate::backend_log::log_tail;

/// Deadline for requests that must never hang the caller (shutdown and unload).
const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// Deadline for the Abort handshake after a transcription was cancelled.
const ABORT_REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
/// Deadline for the hello and subscribe handshake of a fresh connection.
const HANDSHAKE_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// Windows named-pipe busy error code; transient while a pipe instance is recycled.
const ERROR_PIPE_BUSY: i32 = 231;
/// Retry budget and backoff for transient named-pipe busy errors on Windows.
const PIPE_BUSY_RETRIES: u32 = 3;
const PIPE_BUSY_BACKOFF: Duration = Duration::from_millis(50);

fn pipe_busy(error: &std::io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(ERROR_PIPE_BUSY)
}

/// Error raised by a backend or by the client transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError {
    pub message: String,
    pub code: Option<String>,
}

impl ClientError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    #[must_use]
    pub fn coded(message: impl Into<String>, code: Option<&str>) -> Self {
        Self {
            message: message.into(),
            code: code.map(str::to_string),
        }
    }

    #[must_use]
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ClientError {}

type Listener = Arc<dyn Fn(EngineEvent) + Send + Sync>;
type PendingSender = oneshot::Sender<Result<Option<Value>, ClientError>>;
type PendingMap = Arc<Mutex<HashMap<u64, PendingSender>>>;

fn lock_pending(pending: &PendingMap) -> std::sync::MutexGuard<'_, HashMap<u64, PendingSender>> {
    match pending.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn cancelled_error() -> ClientError {
    ClientError::coded("speech-multi request cancelled", Some("cancelled"))
}

struct SharedState {
    last_event: Mutex<Option<EngineEvent>>,
    listeners: Mutex<Vec<(u64, Listener)>>,
    next_listener: AtomicU64,
}

struct Connection {
    write: Arc<AsyncMutex<WriteHalf<IpcStream>>>,
    pending: PendingMap,
    closed: Arc<AtomicBool>,
    reader: tokio::task::JoinHandle<()>,
}

/// Removes the pending entry on every exit path, including future cancellation.
struct PendingGuard {
    pending: PendingMap,
    id: u64,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        lock_pending(&self.pending).remove(&self.id);
    }
}

fn fail_connection(connection: &Connection, message: &str) {
    connection.closed.store(true, Ordering::SeqCst);
    connection.reader.abort();
    let senders: Vec<PendingSender> = lock_pending(&connection.pending)
        .drain()
        .map(|(_, sender)| sender)
        .collect();
    for sender in senders {
        let _ = sender.send(Err(ClientError::new(message)));
    }
}

async fn await_response(
    receiver: oneshot::Receiver<Result<Option<Value>, ClientError>>,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
) -> Result<Option<Value>, ClientError> {
    let response = async {
        match receiver.await {
            Ok(outcome) => outcome,
            Err(_) => Err(ClientError::new("speech-multi backend connection closed")),
        }
    };
    let bounded = async {
        match timeout {
            Some(limit) => match tokio::time::timeout(limit, response).await {
                Ok(outcome) => outcome,
                Err(_) => Err(ClientError::coded(
                    "speech-multi backend request timed out",
                    Some("timeout"),
                )),
            },
            None => response.await,
        }
    };
    match cancel {
        Some(token) => {
            tokio::select! {
                biased;
                () = token.cancelled() => Err(cancelled_error()),
                outcome = bounded => outcome,
            }
        }
        None => bounded.await,
    }
}

struct Inner {
    data_root: PathBuf,
    provider_id: String,
    role: EngineClientRole,
    client_id: String,
    binary_path: Option<PathBuf>,
    start_timeout_ms: u64,
    platform: PlatformId,
    connection: RwLock<Option<Arc<Connection>>>,
    reconnect: AsyncMutex<()>,
    next_id: AtomicU64,
    closed: AtomicBool,
    shared: Arc<SharedState>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let connection = match self.connection.get_mut() {
            Ok(guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(connection) = connection {
            fail_connection(&connection, "speech-multi backend connection closed");
        }
    }
}

/// Options for one provider client.
#[derive(Debug, Clone)]
pub struct EngineClientOptions {
    pub data_root: PathBuf,
    pub provider_id: String,
    pub role: Option<EngineClientRole>,
    pub client_id: Option<String>,
    pub binary_path: Option<PathBuf>,
    pub start_timeout_ms: Option<u64>,
    pub platform: Option<PlatformId>,
}

/// One client connection to a provider backend.
pub struct EngineClient {
    inner: Arc<Inner>,
}

impl EngineClient {
    /// Build a client with defaults for a provider.
    #[must_use]
    pub fn new(data_root: PathBuf, provider_id: String) -> Self {
        Self::with_options(EngineClientOptions {
            data_root,
            provider_id,
            role: None,
            client_id: None,
            binary_path: None,
            start_timeout_ms: None,
            platform: None,
        })
    }

    /// Build a client from explicit options.
    #[must_use]
    pub fn with_options(options: EngineClientOptions) -> Self {
        let role = options.role.unwrap_or(EngineClientRole::Plugin);
        let client_id = options.client_id.unwrap_or_else(|| {
            format!(
                "client:{}:{}",
                std::process::id(),
                speech_protocol::state_file::random_hex(4)
                    .unwrap_or_else(|_| String::from("00000000"))
            )
        });
        Self {
            inner: Arc::new(Inner {
                data_root: options.data_root,
                provider_id: options.provider_id,
                role,
                client_id,
                binary_path: options.binary_path,
                start_timeout_ms: options.start_timeout_ms.unwrap_or(20_000),
                platform: options.platform.unwrap_or_else(current_platform_id),
                connection: RwLock::new(None),
                reconnect: AsyncMutex::new(()),
                next_id: AtomicU64::new(1),
                closed: AtomicBool::new(false),
                shared: Arc::new(SharedState {
                    last_event: Mutex::new(None),
                    listeners: Mutex::new(Vec::new()),
                    next_listener: AtomicU64::new(1),
                }),
            }),
        }
    }

    #[must_use]
    pub fn provider_id(&self) -> &str {
        &self.inner.provider_id
    }

    #[must_use]
    pub fn last_event(&self) -> Option<EngineEvent> {
        self.inner
            .shared
            .last_event
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Register a state event listener; returns its id.
    pub fn on_event<F>(&self, listener: F) -> u64
    where
        F: Fn(EngineEvent) + Send + Sync + 'static,
    {
        let id = self.inner.shared.next_listener.fetch_add(1, Ordering::SeqCst);
        let listener: Listener = Arc::new(listener);
        if let Ok(mut guard) = self.inner.shared.listeners.lock() {
            guard.push((id, Arc::clone(&listener)));
        }
        if let Some(event) = self.last_event() {
            listener(event);
        }
        id
    }

    /// Remove one listener by id.
    pub fn remove_event_listener(&self, id: u64) {
        if let Ok(mut guard) = self.inner.shared.listeners.lock() {
            guard.retain(|(item, _)| *item != id);
        }
    }

    fn has_live_connection(&self) -> bool {
        let guard = match self.inner.connection.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.as_ref().is_some_and(|connection| {
            !connection.closed.load(Ordering::SeqCst)
        })
    }

    fn current_connection(&self) -> Result<Arc<Connection>, ClientError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(ClientError::new("speech-multi client is closed"));
        }
        let guard = match self.inner.connection.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.as_ref() {
            Some(connection) => Ok(Arc::clone(connection)),
            None => Err(ClientError::new(
                "speech-multi backend connection is unavailable",
            )),
        }
    }

    /// Number of in-flight requests currently waiting for a backend reply.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        let guard = match self.inner.connection.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.as_ref().map_or(0, |connection| {
            lock_pending(&connection.pending).len()
        })
    }

    fn drop_connection(&self) {
        let taken = match self.inner.connection.write() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(connection) = taken {
            fail_connection(&connection, "speech-multi backend connection closed");
        }
    }

    /// Close the local connection only; the backend keeps serving other clients.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.drop_connection();
    }

    /// Drop the active socket without permanently closing this client.
    pub fn disconnect(&self) {
        self.drop_connection();
    }

    fn endpoint(&self) -> speech_protocol::EngineEndpoint {
        engine_endpoint(
            &self.inner.data_root,
            &self.inner.provider_id,
            self.inner.platform,
        )
    }

    async fn establish_connection(
        &self,
        stream: IpcStream,
        token: &str,
    ) -> Result<(), ClientError> {
        let (read_half, write_half) = tokio::io::split(stream);
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let write = Arc::new(AsyncMutex::new(write_half));
        let shared = Arc::clone(&self.inner.shared);
        let pending_reader = Arc::clone(&pending);
        let closed_reader = Arc::clone(&closed);
        let reader = tokio::spawn(async move {
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                    break;
                };
                match value.get("type").and_then(Value::as_str) {
                    Some("response") => {
                        if let Ok(response) =
                            serde_json::from_value::<speech_protocol::EngineResponse>(value)
                        {
                            let (id, outcome) = match response {
                                speech_protocol::EngineResponse::Ok { id, result } => {
                                    (id, Ok(result))
                                }
                                speech_protocol::EngineResponse::Error { id, error } => (
                                    id,
                                    Err(ClientError::coded(error.message, error.code.as_deref())),
                                ),
                            };
                            let sender = lock_pending(&pending_reader).remove(&id);
                            if let Some(sender) = sender {
                                let _ = sender.send(outcome);
                            }
                        }
                    }
                    Some("event") => {
                        if let Ok(event) = serde_json::from_value::<EngineEvent>(value) {
                            if let Ok(mut guard) = shared.last_event.lock() {
                                *guard = Some(event.clone());
                            }
                            let listeners: Vec<Listener> = shared
                                .listeners
                                .lock()
                                .map(|guard| {
                                    guard.iter().map(|(_, item)| Arc::clone(item)).collect()
                                })
                                .unwrap_or_default();
                            for listener in listeners {
                                listener(event.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
            closed_reader.store(true, Ordering::SeqCst);
            let senders: Vec<PendingSender> = lock_pending(&pending_reader)
                .drain()
                .map(|(_, sender)| sender)
                .collect();
            for sender in senders {
                let _ = sender.send(Err(ClientError::new(
                    "speech-multi backend connection closed",
                )));
            }
        });
        let connection = Arc::new(Connection {
            write,
            pending,
            closed,
            reader,
        });
        {
            let mut guard = match self.inner.connection.write() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(previous) = guard.replace(connection) {
                fail_connection(&previous, "speech-multi backend connection closed");
            }
        }
        let client_id = self.inner.client_id.clone();
        let role = self.inner.role;
        let token = token.to_string();
        let hello = self
            .request_raw(
                |id| EngineRequest::Hello {
                    id,
                    token,
                    protocol: ENGINE_PROTOCOL_VERSION,
                    client_id: Some(client_id),
                    role: Some(role),
                },
                None,
                Some(HANDSHAKE_REQUEST_TIMEOUT),
            )
            .await;
        if let Err(error) = hello {
            self.drop_connection();
            return Err(error);
        }
        let subscribe = self
            .request_raw(
                |id| EngineRequest::Subscribe { id },
                None,
                Some(HANDSHAKE_REQUEST_TIMEOUT),
            )
            .await;
        if let Err(error) = subscribe {
            self.drop_connection();
            return Err(error);
        }
        Ok(())
    }

    async fn request_raw<F>(
        &self,
        build: F,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<Option<Value>, ClientError>
    where
        F: FnOnce(u64) -> EngineRequest,
    {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let request = build(id);
        let line = encode_message(&request).map_err(|error| ClientError::new(error.to_string()))?;
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(cancelled_error());
        }
        let connection = self.current_connection()?;
        if connection.closed.load(Ordering::SeqCst) {
            return Err(ClientError::new(
                "speech-multi backend connection is closed",
            ));
        }
        let (sender, receiver) = oneshot::channel();
        lock_pending(&connection.pending).insert(id, sender);
        let pending_guard = PendingGuard {
            pending: Arc::clone(&connection.pending),
            id,
        };
        {
            let mut write = connection.write.lock().await;
            if let Err(error) = write.write_all(line.as_bytes()).await {
                drop(pending_guard);
                return Err(ClientError::new(error.to_string()));
            }
            if let Err(error) = write.flush().await {
                drop(pending_guard);
                return Err(ClientError::new(error.to_string()));
            }
        }
        await_response(receiver, cancel, timeout).await
    }

    async fn connect_existing(&self) -> Result<bool, ClientError> {
        let endpoint = self.endpoint();
        let read = read_lock_file(&endpoint.lock_path).await;
        let Some(owner) = read.owner else {
            return Ok(false);
        };
        if !is_file_lock_held(&endpoint.lock_path)
            && !lock_owner_alive(&owner, self.inner.platform)
        {
            return Ok(false);
        }
        let stream = {
            let mut retries = 0_u32;
            loop {
                match tokio::time::timeout(
                    Duration::from_millis(1_500),
                    IpcStream::connect(Path::new(&endpoint.address)),
                )
                .await
                {
                    Ok(Ok(stream)) => break stream,
                    Ok(Err(error)) if pipe_busy(&error) && retries < PIPE_BUSY_RETRIES => {
                        retries += 1;
                        tokio::time::sleep(PIPE_BUSY_BACKOFF).await;
                    }
                    _ => return Ok(false),
                }
            }
        };
        match self.establish_connection(stream, &owner.token).await {
            Ok(()) => Ok(true),
            Err(error)
                if matches!(
                    error.code.as_deref(),
                    Some("protocol-mismatch" | "unauthorized")
                ) =>
            {
                Err(error)
            }
            Err(_) => Ok(false),
        }
    }

    /// Ensure a live, authenticated connection, starting a backend if necessary.
    pub async fn connect(&self) -> Result<(), ClientError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(ClientError::new("speech-multi client is closed"));
        }
        if self.has_live_connection() {
            return Ok(());
        }
        let _reconnect = self.inner.reconnect.lock().await;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(ClientError::new("speech-multi client is closed"));
        }
        if self.has_live_connection() {
            return Ok(());
        }
        if self.connect_existing().await? {
            return Ok(());
        }
        let endpoint = self.endpoint();
        tokio::fs::create_dir_all(&endpoint.run_directory)
            .await
            .map_err(|error| ClientError::new(error.to_string()))?;
        let binary = self
            .inner
            .binary_path
            .clone()
            .or_else(|| std::env::var_os("DSH_SPEECH_ENGINE_BIN").map(PathBuf::from))
            .or_else(|| {
                let exe = std::env::current_exe().ok()?;
                let resolved = std::fs::canonicalize(&exe).unwrap_or(exe);
                let name = if cfg!(windows) {
                    "dsh-speech-engine.exe"
                } else {
                    "dsh-speech-engine"
                };
                if resolved.file_name().is_some_and(|file| file == name) {
                    return Some(resolved);
                }
                let sibling = resolved.parent()?.join(name);
                sibling.is_file().then_some(sibling)
            })
            .unwrap_or_else(|| {
                PathBuf::from(if cfg!(windows) {
                    "dsh-speech-engine.exe"
                } else {
                    "dsh-speech-engine"
                })
            });
        let mut child = spawn_backend(&binary, &self.inner.data_root, &self.inner.provider_id);
        let mut last_spawn = Instant::now();
        let deadline = Instant::now() + Duration::from_millis(self.inner.start_timeout_ms);
        loop {
            if self.inner.closed.load(Ordering::SeqCst) {
                return Err(ClientError::new("speech-multi client is closed"));
            }
            if self.connect_existing().await? {
                return Ok(());
            }
            if self.inner.closed.load(Ordering::SeqCst) {
                return Err(ClientError::new("speech-multi client is closed"));
            }
            let read = read_lock_file(&endpoint.lock_path).await;
            let owner_alive = read
                .owner
                .as_ref()
                .is_some_and(|owner| lock_owner_alive(owner, self.inner.platform));
            let live_owner = is_file_lock_held(&endpoint.lock_path) || owner_alive;
            let exited = match child.as_mut() {
                Some(process) => matches!(process.try_wait(), Ok(Some(_)) | Err(_)),
                None => true,
            };
            if !live_owner && exited && last_spawn.elapsed() >= Duration::from_millis(250) {
                child = spawn_backend(&binary, &self.inner.data_root, &self.inner.provider_id);
                last_spawn = Instant::now();
            }
            if Instant::now() >= deadline {
                let tail = log_tail(&endpoint.log_path, 4_000).await;
                let lines: Vec<&str> = tail.trim().lines().rev().take(4).collect();
                let detail = lines.into_iter().rev().collect::<Vec<_>>().join(" | ");
                return Err(ClientError::new(format!(
                    "speech-multi could not start backend for {}: {}",
                    self.inner.provider_id,
                    if detail.is_empty() {
                        "no readiness output"
                    } else {
                        &detail
                    }
                )));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn request<T>(
        &self,
        build: impl FnOnce(u64) -> EngineRequest,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<Option<T>, ClientError>
    where
        T: DeserializeOwned,
    {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(ClientError::new("speech-multi client is closed"));
        }
        self.connect().await?;
        let value = self.request_raw(build, cancel, timeout).await?;
        match value {
            None => Ok(None),
            Some(value) => serde_json::from_value::<T>(value)
                .map(Some)
                .map_err(|error| ClientError::new(error.to_string())),
        }
    }

    pub async fn status(&self) -> Result<StatusResult, ClientError> {
        let result = self
            .request::<StatusResult>(
                |id| EngineRequest::Status { id },
                None,
                None,
            )
            .await?;
        result.ok_or_else(|| ClientError::new("speech-multi status reply is missing"))
    }

    pub async fn prepare(&self) -> Result<(), ClientError> {
        let _ = self
            .request::<Value>(
                |id| EngineRequest::Prepare { id },
                None,
                None,
            )
            .await?;
        Ok(())
    }

    pub async fn cancel(&self) -> Result<(), ClientError> {
        let _ = self
            .request::<Value>(
                |id| EngineRequest::Cancel { id },
                None,
                None,
            )
            .await?;
        Ok(())
    }

    pub async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        hotwords: Option<&[String]>,
    ) -> Result<TranscribeResult, ClientError> {
        let never = CancellationToken::new();
        self.transcribe_cancellable(audio, language, hotwords, &never)
            .await
    }

    /// Transcribe audio and abort the backend request when `cancel` fires.
    pub async fn transcribe_cancellable(
        &self,
        audio: &[u8],
        language: &str,
        hotwords: Option<&[String]>,
        cancel: &CancellationToken,
    ) -> Result<TranscribeResult, ClientError> {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let encoded = speech_gpu::base64_encode(audio);
        let language = language.to_string();
        let hotwords = hotwords.map(|terms| terms.to_vec());
        let mut transcribe_id = 0_u64;
        let result = self
            .request::<TranscribeResult>(
                |id| {
                    transcribe_id = id;
                    EngineRequest::Transcribe {
                        id,
                        audio: encoded,
                        language,
                        hotwords,
                    }
                },
                Some(cancel),
                None,
            )
            .await;
        match result {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(ClientError::new("speech-multi transcribe reply is missing")),
            Err(error) if error.code.as_deref() == Some("cancelled") => {
                if transcribe_id != 0 {
                    self.abort_transcribe(transcribe_id).await;
                }
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    async fn abort_transcribe(&self, target: u64) {
        let result = self
            .request_raw(
                |id| EngineRequest::Abort { id, target },
                None,
                Some(ABORT_REQUEST_TIMEOUT),
            )
            .await;
        if let Err(error) = result {
            if error.code.as_deref() == Some("protocol-error") {
                // Older backends do not understand Abort; disconnect instead.
                self.drop_connection();
            } else if matches!(error.code.as_deref(), Some("timeout") | None) {
                self.drop_connection();
            }
        }
    }

    /// Ask an already-running backend to release its resident model.
    pub async fn unload_existing(&self) -> Result<bool, ClientError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let had_connection = self.has_live_connection();
        if !had_connection && !self.connect_existing().await? {
            return Ok(false);
        }
        let result = self
            .request_raw(
                |id| EngineRequest::Unload { id },
                None,
                Some(CONTROL_REQUEST_TIMEOUT),
            )
            .await;
        if !had_connection {
            self.drop_connection();
        }
        result.map(|_| true)
    }

    /// Ask the backend to shut down without ever blocking longer than 3 seconds.
    pub async fn shutdown(&self) -> Result<(), ClientError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let work = async {
            if !self.has_live_connection() {
                let _ = self.connect_existing().await?;
            }
            if self.has_live_connection() {
                let _ = self
                    .request_raw(
                        |id| EngineRequest::Shutdown { id },
                        None,
                        Some(CONTROL_REQUEST_TIMEOUT),
                    )
                    .await;
            }
            Ok::<(), ClientError>(())
        };
        let _ = tokio::time::timeout(CONTROL_REQUEST_TIMEOUT, work).await;
        self.close();
        Ok(())
    }
}

fn backend_command(binary: &Path, data_root: &Path, provider_id: &str) -> tokio::process::Command {
    let mut command = hidden_tokio_command(binary);
    command
        .arg("serve")
        .arg("--data-root")
        .arg(data_root)
        .arg("--provider")
        .arg(provider_id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
#[cfg(windows)]
const ERROR_ACCESS_DENIED: i32 = 5;

fn spawn_backend(
    binary: &Path,
    data_root: &Path,
    provider_id: &str,
) -> Option<tokio::process::Child> {
    #[cfg(unix)]
    {
        let mut command = backend_command(binary, data_root, provider_id);
        command.process_group(0);
        command.spawn().ok()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let base_flags = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        let mut command = backend_command(binary, data_root, provider_id);
        command
            .as_std_mut()
            .creation_flags(base_flags | CREATE_BREAKAWAY_FROM_JOB);
        match command.spawn() {
            Ok(child) => Some(child),
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
                let mut fallback = backend_command(binary, data_root, provider_id);
                fallback.as_std_mut().creation_flags(base_flags);
                fallback.spawn().ok()
            }
            Err(_) => None,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        backend_command(binary, data_root, provider_id).spawn().ok()
    }
}

/// Ask an already-running provider backend to unload; never starts one.
pub async fn unload_existing_provider(data_root: &Path, provider_id: &str) -> bool {
    let client = EngineClient::new(data_root.to_path_buf(), provider_id.to_string());
    let result = client.unload_existing().await.unwrap_or(false);
    client.close();
    result
}

/// Parse one hello result; exposed for tests.
pub fn parse_hello(value: &Value) -> Result<HelloResult, ClientError> {
    serde_json::from_value(value.clone()).map_err(|error| ClientError::new(error.to_string()))
}
