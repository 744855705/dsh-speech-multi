//! Client for one provider backend over local IPC.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::Value;
use speech_platform::{
    current_platform_id, lock_owner_alive, read_lock_file, IpcStream, PlatformId,
};
use speech_protocol::{
    encode_message, engine_endpoint, EngineClientRole, EngineEvent, EngineRequest, HelloResult,
    StatusResult, TranscribeResult, ENGINE_PROTOCOL_VERSION,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, WriteHalf};
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use crate::backend_log::log_tail;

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
type PendingMap = Arc<AsyncMutex<HashMap<u64, PendingSender>>>;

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
    data_root: PathBuf,
    provider_id: String,
    role: EngineClientRole,
    client_id: String,
    binary_path: Option<PathBuf>,
    start_timeout_ms: u64,
    platform: PlatformId,
    connection: Option<Connection>,
    next_id: u64,
    closed: bool,
    shared: Arc<SharedState>,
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
            data_root: options.data_root,
            provider_id: options.provider_id,
            role,
            client_id,
            binary_path: options.binary_path,
            start_timeout_ms: options.start_timeout_ms.unwrap_or(20_000),
            platform: options.platform.unwrap_or_else(current_platform_id),
            connection: None,
            next_id: 1,
            closed: false,
            shared: Arc::new(SharedState {
                last_event: Mutex::new(None),
                listeners: Mutex::new(Vec::new()),
                next_listener: AtomicU64::new(1),
            }),
        }
    }

    #[must_use]
    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    #[must_use]
    pub fn last_event(&self) -> Option<EngineEvent> {
        self.shared
            .last_event
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Register a state event listener; returns its id.
    pub fn on_event<F>(&mut self, listener: F) -> u64
    where
        F: Fn(EngineEvent) + Send + Sync + 'static,
    {
        let id = self.shared.next_listener.fetch_add(1, Ordering::SeqCst);
        let listener: Listener = Arc::new(listener);
        if let Ok(mut guard) = self.shared.listeners.lock() {
            guard.push((id, Arc::clone(&listener)));
        }
        if let Some(event) = self.last_event() {
            listener(event);
        }
        id
    }

    /// Remove one listener by id.
    pub fn remove_event_listener(&mut self, id: u64) {
        if let Ok(mut guard) = self.shared.listeners.lock() {
            guard.retain(|(item, _)| *item != id);
        }
    }

    fn drop_connection(&mut self) {
        if let Some(connection) = self.connection.take() {
            connection.closed.store(true, Ordering::SeqCst);
            connection.reader.abort();
        }
    }

    /// Close the local connection only; the backend keeps serving other clients.
    pub fn close(&mut self) {
        self.closed = true;
        self.drop_connection();
    }

    /// Drop the active socket without permanently closing this client.
    pub fn disconnect(&mut self) {
        self.drop_connection();
    }

    fn endpoint(&self) -> speech_protocol::EngineEndpoint {
        engine_endpoint(&self.data_root, &self.provider_id, self.platform)
    }

    async fn establish_connection(
        &mut self,
        stream: IpcStream,
        token: &str,
    ) -> Result<(), ClientError> {
        let (read_half, write_half) = tokio::io::split(stream);
        let pending: PendingMap = Arc::new(AsyncMutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let write = Arc::new(AsyncMutex::new(write_half));
        let shared = Arc::clone(&self.shared);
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
                            let sender = pending_reader.lock().await.remove(&id);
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
            let mut map = pending_reader.lock().await;
            for (_, sender) in map.drain() {
                let _ = sender.send(Err(ClientError::new(
                    "speech-multi backend connection closed",
                )));
            }
        });
        self.connection = Some(Connection {
            write,
            pending,
            closed,
            reader,
        });
        let client_id = self.client_id.clone();
        let role = self.role;
        let token = token.to_string();
        let hello = self
            .request_raw(|id| EngineRequest::Hello {
                id,
                token,
                protocol: ENGINE_PROTOCOL_VERSION,
                client_id: Some(client_id),
                role: Some(role),
            })
            .await;
        if let Err(error) = hello {
            self.drop_connection();
            return Err(error);
        }
        if let Err(error) = self.request_raw(|id| EngineRequest::Subscribe { id }).await {
            self.drop_connection();
            return Err(error);
        }
        Ok(())
    }

    async fn request_raw<F>(&mut self, build: F) -> Result<Option<Value>, ClientError>
    where
        F: FnOnce(u64) -> EngineRequest,
    {
        let id = self.next_id;
        self.next_id += 1;
        let request = build(id);
        let line = encode_message(&request).map_err(|error| ClientError::new(error.to_string()))?;
        let Some(connection) = self.connection.as_ref() else {
            return Err(ClientError::new(
                "speech-multi backend connection is unavailable",
            ));
        };
        if connection.closed.load(Ordering::SeqCst) {
            return Err(ClientError::new(
                "speech-multi backend connection is closed",
            ));
        }
        let (sender, receiver) = oneshot::channel();
        connection.pending.lock().await.insert(id, sender);
        {
            let mut write = connection.write.lock().await;
            if let Err(error) = write.write_all(line.as_bytes()).await {
                connection.pending.lock().await.remove(&id);
                return Err(ClientError::new(error.to_string()));
            }
            if let Err(error) = write.flush().await {
                connection.pending.lock().await.remove(&id);
                return Err(ClientError::new(error.to_string()));
            }
        }
        receiver
            .await
            .map_err(|_| ClientError::new("speech-multi backend connection closed"))?
    }

    async fn connect_existing(&mut self) -> Result<bool, ClientError> {
        let endpoint = self.endpoint();
        let read = read_lock_file(&endpoint.lock_path).await;
        let Some(owner) = read.owner else {
            return Ok(false);
        };
        if !lock_owner_alive(&owner, self.platform) {
            return Ok(false);
        }
        let stream = match tokio::time::timeout(
            Duration::from_millis(1_500),
            IpcStream::connect(Path::new(&endpoint.address)),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            _ => return Ok(false),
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
    pub async fn connect(&mut self) -> Result<(), ClientError> {
        if self.closed {
            return Err(ClientError::new("speech-multi client is closed"));
        }
        if let Some(connection) = &self.connection {
            if !connection.closed.load(Ordering::SeqCst) {
                return Ok(());
            }
        }
        if self.connect_existing().await? {
            return Ok(());
        }
        let endpoint = self.endpoint();
        tokio::fs::create_dir_all(&endpoint.run_directory)
            .await
            .map_err(|error| ClientError::new(error.to_string()))?;
        let binary = self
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
        let mut child = spawn_backend(&binary, &self.data_root, &self.provider_id);
        let mut last_spawn = Instant::now();
        let deadline = Instant::now() + Duration::from_millis(self.start_timeout_ms);
        loop {
            if self.closed {
                return Err(ClientError::new("speech-multi client is closed"));
            }
            if self.connect_existing().await? {
                return Ok(());
            }
            if self.closed {
                return Err(ClientError::new("speech-multi client is closed"));
            }
            let read = read_lock_file(&endpoint.lock_path).await;
            let live_owner = read
                .owner
                .as_ref()
                .is_some_and(|owner| lock_owner_alive(owner, self.platform));
            let exited = match child.as_mut() {
                Some(process) => matches!(process.try_wait(), Ok(Some(_)) | Err(_)),
                None => true,
            };
            if !live_owner && exited && last_spawn.elapsed() >= Duration::from_millis(250) {
                child = spawn_backend(&binary, &self.data_root, &self.provider_id);
                last_spawn = Instant::now();
            }
            if Instant::now() >= deadline {
                let tail = log_tail(&endpoint.log_path, 4_000).await;
                let lines: Vec<&str> = tail.trim().lines().rev().take(4).collect();
                let detail = lines.into_iter().rev().collect::<Vec<_>>().join(" | ");
                return Err(ClientError::new(format!(
                    "speech-multi could not start backend for {}: {}",
                    self.provider_id,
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
        &mut self,
        build: impl FnOnce(u64) -> EngineRequest,
    ) -> Result<Option<T>, ClientError>
    where
        T: DeserializeOwned,
    {
        if self.closed {
            return Err(ClientError::new("speech-multi client is closed"));
        }
        self.connect().await?;
        let value = self.request_raw(build).await?;
        match value {
            None => Ok(None),
            Some(value) => serde_json::from_value::<T>(value)
                .map(Some)
                .map_err(|error| ClientError::new(error.to_string())),
        }
    }

    pub async fn status(&mut self) -> Result<StatusResult, ClientError> {
        let result = self
            .request::<StatusResult>(|id| EngineRequest::Status { id })
            .await?;
        result.ok_or_else(|| ClientError::new("speech-multi status reply is missing"))
    }

    pub async fn prepare(&mut self) -> Result<(), ClientError> {
        let _ = self
            .request::<Value>(|id| EngineRequest::Prepare { id })
            .await?;
        Ok(())
    }

    pub async fn cancel(&mut self) -> Result<(), ClientError> {
        let _ = self
            .request::<Value>(|id| EngineRequest::Cancel { id })
            .await?;
        Ok(())
    }

    pub async fn transcribe(
        &mut self,
        audio: &[u8],
        language: &str,
        hotwords: Option<&[String]>,
    ) -> Result<TranscribeResult, ClientError> {
        let encoded = speech_gpu::base64_encode(audio);
        let language = language.to_string();
        let hotwords = hotwords.map(|terms| terms.to_vec());
        let result = self
            .request::<TranscribeResult>(|id| EngineRequest::Transcribe {
                id,
                audio: encoded,
                language,
                hotwords,
            })
            .await?;
        result.ok_or_else(|| ClientError::new("speech-multi transcribe reply is missing"))
    }

    /// Ask an already-running backend to release its resident model.
    pub async fn unload_existing(&mut self) -> Result<bool, ClientError> {
        if self.closed {
            return Ok(false);
        }
        let had_connection = self
            .connection
            .as_ref()
            .is_some_and(|connection| !connection.closed.load(Ordering::SeqCst));
        if !had_connection && !self.connect_existing().await? {
            return Ok(false);
        }
        let result = self.request_raw(|id| EngineRequest::Unload { id }).await;
        if !had_connection {
            self.drop_connection();
        }
        match result {
            Ok(_) => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Ask the backend to shut down.
    pub async fn shutdown(&mut self) -> Result<(), ClientError> {
        if self.closed {
            return Ok(());
        }
        if self.connection.is_none()
            || self
                .connection
                .as_ref()
                .is_some_and(|c| c.closed.load(Ordering::SeqCst))
        {
            let _ = self.connect_existing().await?;
        }
        if self.connection.is_some() {
            let _ = self.request_raw(|id| EngineRequest::Shutdown { id }).await;
        }
        self.close();
        Ok(())
    }
}

fn spawn_backend(
    binary: &Path,
    data_root: &Path,
    provider_id: &str,
) -> Option<tokio::process::Child> {
    tokio::process::Command::new(binary)
        .arg("serve")
        .arg("--data-root")
        .arg(data_root)
        .arg("--provider")
        .arg(provider_id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

/// Ask an already-running provider backend to unload; never starts one.
pub async fn unload_existing_provider(data_root: &Path, provider_id: &str) -> bool {
    let mut client = EngineClient::new(data_root.to_path_buf(), provider_id.to_string());
    let result = client.unload_existing().await.unwrap_or(false);
    client.close();
    result
}

/// Parse one hello result; exposed for tests.
pub fn parse_hello(value: &Value) -> Result<HelloResult, ClientError> {
    serde_json::from_value(value.clone()).map_err(|error| ClientError::new(error.to_string()))
}
