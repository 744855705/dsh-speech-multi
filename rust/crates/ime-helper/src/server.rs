//! Local socket server that the fcitx5 addon talks to.
//!
//! The addon only records keys and commits text; it sends trigger actions here and receives state,
//! preview/commit and error events. All engine work stays in the IME helper and provider backends.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Map, Value};
#[cfg(unix)]
use speech_platform::{acquire_file_lock, AcquireLockOptions, LockError, StalePolicy};
use speech_platform::{list_prepare_locks, FileLock, PlatformId};
use speech_protocol::encode_message;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc;

use crate::hotkey_spec::{darwin_hotkey_spec, linux_hotkey_spec, windows_hotkey_spec};
use crate::session::{ImeSession, ImeSessionEvent, TriggerSourceKind};
use crate::settings::{env_trimmed, Environment, FloatingMicPosition};
use crate::triggers::TriggerAction;

/// Default control socket path for this user.
#[must_use]
pub fn ime_server_socket_path(environment: &Environment, platform: PlatformId) -> PathBuf {
    if let Some(override_path) = env_trimmed(environment, "DSH_SPEECH_IME_SOCKET") {
        return PathBuf::from(override_path);
    }
    if platform == PlatformId::Windows {
        return PathBuf::from("\\\\.\\pipe\\dsh-speech-ime-control");
    }
    let directory = match env_trimmed(environment, "XDG_RUNTIME_DIR") {
        Some(runtime) => Path::new(&runtime).join("dsh-speech-ime"),
        None => std::env::temp_dir().join(format!("dsh-speech-ime-{}", current_uid_text())),
    };
    directory.join("control.sock")
}

fn current_uid_text() -> String {
    #[cfg(unix)]
    {
        #[allow(unsafe_code)]
        let uid = unsafe { libc::getuid() };
        uid.to_string()
    }
    #[cfg(not(unix))]
    {
        String::from("user")
    }
}

trait IoStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IoStream for T {}
type BoxStream = Box<dyn IoStream>;

enum ServerListener {
    #[cfg(unix)]
    Unix { listener: tokio::net::UnixListener },
    #[cfg(windows)]
    Pipe {
        name: String,
        server: tokio::net::windows::named_pipe::NamedPipeServer,
    },
}

impl ServerListener {
    async fn accept(&mut self) -> std::io::Result<BoxStream> {
        match self {
            #[cfg(unix)]
            ServerListener::Unix { listener, .. } => {
                let (stream, _address) = listener.accept().await?;
                Ok(Box::new(stream))
            }
            #[cfg(windows)]
            ServerListener::Pipe { name, server } => {
                let next =
                    tokio::net::windows::named_pipe::ServerOptions::new().create(name.as_str())?;
                server.connect().await?;
                let connected = std::mem::replace(server, next);
                Ok(Box::new(connected))
            }
        }
    }
}

struct ConnectionEntry {
    sender: mpsc::UnboundedSender<String>,
    abort: tokio::task::AbortHandle,
}

struct Connections {
    next_id: u64,
    entries: HashMap<u64, ConnectionEntry>,
    silent: HashSet<u64>,
    tsf_owner: Option<u64>,
}

impl Default for Connections {
    fn default() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
            silent: HashSet::new(),
            tsf_owner: None,
        }
    }
}

struct ServerShared {
    session: Arc<ImeSession>,
    on_trigger: Arc<dyn Fn(TriggerAction) + Send + Sync>,
    on_shutdown: Option<Arc<dyn Fn() + Send + Sync>>,
    connections: Mutex<Connections>,
    shutdown_requested: AtomicBool,
}

fn lock_connections(mutex: &Mutex<Connections>) -> MutexGuard<'_, Connections> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Options for the IME control server.
pub struct ImeServerOptions {
    pub session: Arc<ImeSession>,
    pub socket_path: PathBuf,
    pub on_trigger: Arc<dyn Fn(TriggerAction) + Send + Sync>,
    pub on_shutdown: Option<Arc<dyn Fn() + Send + Sync>>,
    pub environment: Environment,
    pub platform: Option<PlatformId>,
}

struct ServerRuntime {
    abort: tokio::task::AbortHandle,
    lock: Option<FileLock>,
    owns_socket_path: bool,
    #[cfg(unix)]
    path: PathBuf,
}

/// One IME control server.
pub struct ImeServer {
    socket_path: PathBuf,
    shared: Arc<ServerShared>,
    platform: PlatformId,
    runtime: Mutex<Option<ServerRuntime>>,
}

impl ImeServer {
    /// Build a server; call [`listen`](Self::listen) to start accepting connections.
    #[must_use]
    pub fn new(options: ImeServerOptions) -> Self {
        let platform = options
            .platform
            .unwrap_or_else(speech_platform::current_platform_id);
        let socket_path = if options.socket_path.as_os_str().is_empty() {
            ime_server_socket_path(&options.environment, platform)
        } else {
            options.socket_path
        };
        Self {
            socket_path,
            shared: Arc::new(ServerShared {
                session: options.session,
                on_trigger: options.on_trigger,
                on_shutdown: options.on_shutdown,
                connections: Mutex::new(Connections::default()),
                shutdown_requested: AtomicBool::new(false),
            }),
            platform,
            runtime: Mutex::new(None),
        }
    }

    /// Control socket path this server bound.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Start listening and publish session events to connected addons.
    pub async fn listen(&self) -> Result<(), String> {
        #[cfg(unix)]
        let (listener, lock, owns_socket_path) = self.bind_unix().await?;
        #[cfg(windows)]
        let (listener, lock, owns_socket_path) = self.bind_windows()?;
        let shared = Arc::clone(&self.shared);
        let abort = tokio::spawn(async move {
            let mut listener = listener;
            loop {
                match listener.accept().await {
                    Ok(stream) => spawn_connection(Arc::clone(&shared), stream),
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
        })
        .abort_handle();
        let mut guard = match self.runtime.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = Some(ServerRuntime {
            abort,
            lock,
            owns_socket_path,
            #[cfg(unix)]
            path: self.socket_path.clone(),
        });
        Ok(())
    }

    #[cfg(unix)]
    async fn bind_unix(&self) -> Result<(ServerListener, Option<FileLock>, bool), String> {
        use std::os::unix::fs::PermissionsExt as _;
        let path = &self.socket_path;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|error| error.to_string())?;
                let _ = tokio::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                    .await;
            }
        }
        if self.platform == PlatformId::Darwin {
            for _attempt in 0..2 {
                match tokio::net::UnixListener::bind(path) {
                    Ok(listener) => {
                        let _ = tokio::fs::set_permissions(
                            path,
                            std::fs::Permissions::from_mode(0o600),
                        )
                        .await;
                        return Ok((ServerListener::Unix { listener }, None, true));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                        if socket_accepts(path).await {
                            return Err(format!(
                                "speech-multi IME control server is already running at {}",
                                path.display()
                            ));
                        }
                        let _ = tokio::fs::remove_file(path).await;
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
            return Err(format!(
                "speech-multi IME control server could not bind {}",
                path.display()
            ));
        }
        let lock_path = PathBuf::from(format!("{}.lock", path.to_string_lossy()));
        let lock = match acquire_file_lock(
            &lock_path,
            AcquireLockOptions {
                purpose: Some(String::from("dsh-speech-ime-control")),
                wait_ms: Some(0),
                stale: StalePolicy::Clear,
                ..AcquireLockOptions::default()
            },
        )
        .await
        {
            Ok(lock) => lock,
            Err(LockError::Held(_)) => {
                return Err(format!(
                    "speech-multi IME control server is already running at {}",
                    path.display()
                ));
            }
            Err(error) => return Err(error.to_string()),
        };
        let _ = tokio::fs::remove_file(path).await;
        let listener = tokio::net::UnixListener::bind(path).map_err(|error| error.to_string())?;
        let _ = tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await;
        Ok((ServerListener::Unix { listener }, Some(lock), true))
    }

    #[cfg(windows)]
    fn bind_windows(&self) -> Result<(ServerListener, Option<FileLock>, bool), String> {
        let _ = self.platform;
        use tokio::net::windows::named_pipe::ServerOptions;
        let name = self.socket_path.to_string_lossy().into_owned();
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(name.as_str())
            .map_err(|error| {
                let code = error.raw_os_error();
                if code == Some(5)
                    || code == Some(231)
                    || error.kind() == std::io::ErrorKind::PermissionDenied
                    || error.kind() == std::io::ErrorKind::AlreadyExists
                {
                    format!(
                        "speech-multi IME control server is already running at {}",
                        self.socket_path.display()
                    )
                } else {
                    error.to_string()
                }
            })?;
        Ok((ServerListener::Pipe { name, server }, None, false))
    }

    /// Send one session event to every connected addon.
    pub fn broadcast(&self, event: &ImeSessionEvent) {
        let message = with_hotkey_spec(&self.shared.session, event);
        let guard = lock_connections(&self.shared.connections);
        let tsf_owner = guard.tsf_owner;
        if tsf_owner.is_none() {
            let Ok(line) = encode_message(&message) else {
                return;
            };
            for (id, entry) in &guard.entries {
                if !guard.silent.contains(id) {
                    let _ = entry.sender.send(line.clone());
                }
            }
            return;
        }
        for (id, entry) in &guard.entries {
            if guard.silent.contains(id) {
                continue;
            }
            let mut payload = message.clone();
            if let Some(object) = payload.as_object_mut() {
                if Some(*id) == tsf_owner {
                    object.insert(String::from("tsfOwner"), json!(true));
                } else {
                    object.insert(String::from("owner"), json!("tsf"));
                }
            }
            if let Ok(line) = encode_message(&payload) {
                let _ = entry.sender.send(line);
            }
        }
    }

    /// Close the listening socket and release the single-instance lock.
    pub async fn close(&self) {
        let runtime = {
            let mut guard = match self.runtime.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.take()
        };
        let Some(runtime) = runtime else {
            return;
        };
        runtime.abort.abort();
        let entries: Vec<ConnectionEntry> = {
            let mut guard = lock_connections(&self.shared.connections);
            guard.silent.clear();
            guard.tsf_owner = None;
            guard.entries.drain().map(|(_, entry)| entry).collect()
        };
        for entry in entries {
            entry.abort.abort();
        }
        #[cfg(unix)]
        {
            if runtime.owns_socket_path {
                let _ = tokio::fs::remove_file(&runtime.path).await;
            }
        }
        let _ = runtime.owns_socket_path;
        if let Some(lock) = runtime.lock {
            lock.release().await;
        }
    }
}

#[cfg(unix)]
async fn socket_accepts(path: &Path) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_millis(300),
            tokio::net::UnixStream::connect(path)
        )
        .await,
        Ok(Ok(_))
    )
}

fn spawn_connection(shared: Arc<ServerShared>, stream: BoxStream) {
    let (reader, writer) = tokio::io::split(stream);
    let (sender, mut receiver) = mpsc::unbounded_channel::<String>();
    let placeholder = tokio::spawn(async {}).abort_handle();
    let socket_id = {
        let mut guard = lock_connections(&shared.connections);
        let id = guard.next_id;
        guard.next_id += 1;
        guard.entries.insert(
            id,
            ConnectionEntry {
                sender,
                abort: placeholder,
            },
        );
        id
    };
    tokio::spawn(async move {
        let mut writer = writer;
        while let Some(message) = receiver.recv().await {
            if writer.write_all(message.as_bytes()).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    let reader_shared = Arc::clone(&shared);
    let reader_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
                        break;
                    };
                    let kind = parsed.get("type").and_then(Value::as_str);
                    if matches!(kind, Some("trigger") | Some("toggle-dictation")) {
                        handle_ordered_message(&reader_shared, &parsed);
                    } else {
                        let deferred_shared = Arc::clone(&reader_shared);
                        tokio::spawn(async move {
                            handle_message(deferred_shared, socket_id, parsed).await;
                        });
                    }
                }
                Err(_) => break,
            }
        }
        let mut guard = lock_connections(&reader_shared.connections);
        guard.entries.remove(&socket_id);
        guard.silent.remove(&socket_id);
        if guard.tsf_owner == Some(socket_id) {
            guard.tsf_owner = None;
        }
    });
    let abort = reader_handle.abort_handle();
    let mut guard = lock_connections(&shared.connections);
    if let Some(entry) = guard.entries.get_mut(&socket_id) {
        entry.abort = abort;
    }
}

fn send_to(shared: &ServerShared, socket_id: u64, value: &Value) {
    let Ok(line) = encode_message(value) else {
        return;
    };
    let guard = lock_connections(&shared.connections);
    if let Some(entry) = guard.entries.get(&socket_id) {
        let _ = entry.sender.send(line);
    }
}

fn send_error(shared: &ServerShared, socket_id: u64, message: &str, expires_ms: Option<u64>) {
    let mut map = Map::new();
    map.insert(String::from("type"), json!("error"));
    map.insert(String::from("message"), json!(message));
    if let Some(expires) = expires_ms {
        map.insert(String::from("expiresMs"), json!(expires));
    }
    send_to(shared, socket_id, &Value::Object(map));
}

fn round_i32(value: f64) -> i32 {
    let rounded = value.round();
    if rounded > f64::from(i32::MAX) {
        i32::MAX
    } else if rounded < f64::from(i32::MIN) {
        i32::MIN
    } else {
        rounded as i32
    }
}

fn hotkey_spec_json(hotkey: &str) -> (Value, Value, Value) {
    (
        serde_json::to_value(windows_hotkey_spec(hotkey)).unwrap_or(Value::Null),
        serde_json::to_value(darwin_hotkey_spec(hotkey)).unwrap_or(Value::Null),
        serde_json::to_value(linux_hotkey_spec(hotkey)).unwrap_or(Value::Null),
    )
}

fn build_hello(session: &Arc<ImeSession>) -> Value {
    let settings = session.current_settings();
    let (windows_spec, darwin_spec, linux_spec) = hotkey_spec_json(&settings.hotkey);
    let mut settings_map = Map::new();
    settings_map.insert(String::from("hotkey"), json!(settings.hotkey));
    settings_map.insert(
        String::from("triggerMode"),
        json!(settings.trigger_mode.as_str()),
    );
    settings_map.insert(String::from("autoCommit"), json!(settings.auto_commit));
    settings_map.insert(String::from("language"), json!(settings.language));
    settings_map.insert(
        String::from("floatingMicSize"),
        json!(settings.floating_mic_size),
    );
    settings_map.insert(String::from("hudEnabled"), json!(settings.hud_enabled));
    settings_map.insert(
        String::from("floatingMicPosition"),
        json!(settings.floating_mic_position),
    );
    settings_map.insert(String::from("hotkeySpec"), windows_spec);
    settings_map.insert(String::from("darwinHotkeySpec"), darwin_spec);
    settings_map.insert(String::from("linuxHotkeySpec"), linux_spec);
    let mut map = Map::new();
    map.insert(String::from("type"), json!("hello"));
    map.insert(String::from("protocol"), json!(1));
    map.insert(String::from("providerId"), json!(session.provider_id()));
    map.insert(String::from("providerName"), json!(session.provider_name()));
    map.insert(String::from("settings"), Value::Object(settings_map));
    map.insert(
        String::from("providers"),
        serde_json::to_value(session.provider_options()).unwrap_or_else(|_| json!([])),
    );
    map.insert(String::from("state"), json!(session.current_state()));
    map.insert(
        String::from("floatingMicSize"),
        json!(settings.floating_mic_size),
    );
    if let Some(error) = session.unavailable_error() {
        map.insert(String::from("unavailable"), json!(error));
    }
    Value::Object(map)
}

fn with_hotkey_spec(session: &Arc<ImeSession>, event: &ImeSessionEvent) -> Value {
    let mut value = serde_json::to_value(event).unwrap_or(Value::Null);
    if let ImeSessionEvent::Settings { settings } = event {
        let current = session.current_settings();
        let hotkey = settings
            .get("hotkey")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| current.hotkey.clone());
        let (windows_spec, darwin_spec, linux_spec) = hotkey_spec_json(&hotkey);
        if let Some(object) = value.get_mut("settings").and_then(Value::as_object_mut) {
            let hud = object
                .get("hudEnabled")
                .and_then(Value::as_bool)
                .unwrap_or(current.hud_enabled);
            object.insert(String::from("hudEnabled"), json!(hud));
            if !object.contains_key("floatingMicPosition") {
                object.insert(
                    String::from("floatingMicPosition"),
                    json!(current.floating_mic_position),
                );
            }
            object.insert(String::from("hotkeySpec"), windows_spec);
            object.insert(String::from("darwinHotkeySpec"), darwin_spec);
            object.insert(String::from("linuxHotkeySpec"), linux_spec);
        }
    }
    value
}

fn handle_ordered_message(shared: &ServerShared, raw: &Value) {
    let Some(message) = raw.as_object() else {
        return;
    };
    match message.get("type").and_then(Value::as_str).unwrap_or("") {
        "trigger" => {
            if let Some(action) = message
                .get("action")
                .and_then(Value::as_str)
                .and_then(TriggerAction::parse)
            {
                (shared.on_trigger)(action);
            }
        }
        "toggle-dictation" => {
            let source = if message.get("source").and_then(Value::as_str) == Some("remote") {
                TriggerSourceKind::Remote
            } else {
                TriggerSourceKind::FloatingMic
            };
            shared.session.toggle_dictation_from_control(source);
        }
        _ => {}
    }
}

async fn handle_message(shared: Arc<ServerShared>, socket_id: u64, raw: Value) {
    let Some(message) = raw.as_object() else {
        return;
    };
    let kind = message.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "writer" => {
            lock_connections(&shared.connections)
                .silent
                .insert(socket_id);
        }
        "hello" => {
            let hello = build_hello(&shared.session);
            send_to(&shared, socket_id, &hello);
        }
        "trigger" | "toggle-dictation" => handle_ordered_message(&shared, &raw),
        "tsf-focus" => {
            let mut guard = lock_connections(&shared.connections);
            if message.get("focused") == Some(&Value::Bool(true)) {
                guard.tsf_owner = Some(socket_id);
            } else if guard.tsf_owner == Some(socket_id) {
                guard.tsf_owner = None;
            }
        }
        "prepare" => {
            let provider_id = message
                .get("providerId")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Err(error) = shared.session.prepare(provider_id).await {
                send_error(&shared, socket_id, &error, Some(5_000));
            }
        }
        "cancel-prepare" => {
            shared.session.cancel_prepare().await;
        }
        "set-mic-position" => {
            let x = message.get("x").and_then(Value::as_f64);
            let y = message.get("y").and_then(Value::as_f64);
            if let (Some(x), Some(y)) = (x, y) {
                if x.is_finite() && y.is_finite() {
                    let position = FloatingMicPosition {
                        x: round_i32(x),
                        y: round_i32(y),
                    };
                    if let Err(error) = shared
                        .session
                        .set_floating_mic_position(Some(position))
                        .await
                    {
                        send_error(&shared, socket_id, &error, Some(5_000));
                    }
                }
            }
        }
        "reset-mic-position" => {
            if let Err(error) = shared.session.set_floating_mic_position(None).await {
                send_error(&shared, socket_id, &error, Some(5_000));
            }
        }
        "shutdown" => {
            if shared.shutdown_requested.swap(true, Ordering::SeqCst) {
                return;
            }
            send_to(&shared, socket_id, &json!({"type": "shutdown", "ok": true}));
            if let Some(callback) = &shared.on_shutdown {
                callback();
            }
        }
        "reload" => {
            if let Err(error) = shared.session.reload_settings().await {
                send_error(&shared, socket_id, &error, Some(5_000));
            }
        }
        "locks" => {
            let data_root = shared.session.root();
            match list_prepare_locks(&data_root).await {
                Ok(locks) => {
                    let items: Vec<Value> = locks
                        .iter()
                        .map(|lock| {
                            let mut map = Map::new();
                            map.insert(String::from("name"), json!(lock.name));
                            map.insert(String::from("path"), json!(lock.path));
                            if let Some(owner) = &lock.owner {
                                let mut owner_map = Map::new();
                                owner_map.insert(String::from("pid"), json!(owner.pid));
                                owner_map.insert(String::from("host"), json!(owner.host));
                                owner_map
                                    .insert(String::from("startedAt"), json!(owner.started_at));
                                if let Some(purpose) = &owner.purpose {
                                    owner_map.insert(String::from("purpose"), json!(purpose));
                                }
                                map.insert(String::from("owner"), Value::Object(owner_map));
                            }
                            map.insert(String::from("stale"), json!(lock.stale));
                            if let Some(purpose) = &lock.purpose {
                                map.insert(String::from("purpose"), json!(purpose));
                            }
                            Value::Object(map)
                        })
                        .collect();
                    send_to(
                        &shared,
                        socket_id,
                        &json!({"type": "locks", "locks": items}),
                    );
                }
                Err(error) => {
                    send_to(
                        &shared,
                        socket_id,
                        &json!({"type": "error", "message": error.to_string()}),
                    );
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use tokio::io::BufReader;

    fn test_directory(label: &str) -> PathBuf {
        let suffix = speech_protocol::random_hex(4).unwrap_or_default();
        let directory =
            std::env::temp_dir().join(format!("dsh-t07-{label}-{}-{suffix}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create test directory");
        directory
    }

    #[cfg(unix)]
    async fn read_message(
        reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    ) -> Option<Value> {
        let mut line = String::new();
        match tokio::time::timeout(Duration::from_millis(2_000), reader.read_line(&mut line)).await
        {
            Ok(Ok(count)) if count > 0 => serde_json::from_str(line.trim()).ok(),
            _ => None,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn routes_events_to_the_focused_tsf_socket_and_keeps_writers_silent() {
        let directory = test_directory("server-owner");
        let socket_path = directory.join("control.sock");
        let events = Arc::new(Mutex::new(Vec::<ImeSessionEvent>::new()));
        let sink = Arc::clone(&events);
        let session = Arc::new(ImeSession::new(crate::session::ImeSessionOptions {
            environment: Environment::new(),
            data_root: Some(directory.clone()),
            settings: None,
            on_event: Arc::new(move |event| {
                if let Ok(mut guard) = sink.lock() {
                    guard.push(event);
                }
            }),
        }));
        let server = ImeServer::new(ImeServerOptions {
            session: Arc::clone(&session),
            socket_path: socket_path.clone(),
            on_trigger: Arc::new(|_action| {}),
            on_shutdown: None,
            environment: Environment::new(),
            platform: Some(PlatformId::Linux),
        });
        server.listen().await.expect("listen");
        let tray = tokio::net::UnixStream::connect(&socket_path)
            .await
            .expect("connect tray");
        let tsf = tokio::net::UnixStream::connect(&socket_path)
            .await
            .expect("connect tsf");
        let writer = tokio::net::UnixStream::connect(&socket_path)
            .await
            .expect("connect writer");
        let (tray_read, mut tray_write) = tray.into_split();
        let (tsf_read, mut tsf_write) = tsf.into_split();
        let (writer_read, mut writer_write) = writer.into_split();
        let mut tray_reader = BufReader::new(tray_read);
        let mut tsf_reader = BufReader::new(tsf_read);
        let mut writer_reader = BufReader::new(writer_read);
        tray_write
            .write_all(b"{\"type\":\"hello\"}\n")
            .await
            .expect("write hello");
        let hello = read_message(&mut tray_reader).await.expect("hello reply");
        assert_eq!(hello["type"].as_str(), Some("hello"));
        assert_eq!(hello["settings"]["floatingMicSize"].as_u64(), Some(30));
        assert_eq!(hello["settings"]["hotkeySpec"]["vk"].as_u64(), Some(0x20));
        writer_write
            .write_all(b"{\"type\":\"writer\"}\n")
            .await
            .expect("write writer");
        tokio::time::sleep(Duration::from_millis(60)).await;
        server.broadcast(&ImeSessionEvent::Commit {
            text: String::from("before"),
        });
        let before = read_message(&mut tray_reader).await.expect("before commit");
        assert_eq!(before["text"].as_str(), Some("before"));
        assert!(before.get("owner").is_none());
        assert!(before.get("tsfOwner").is_none());
        let before_tsf = read_message(&mut tsf_reader).await.expect("before tsf");
        assert_eq!(before_tsf["text"].as_str(), Some("before"));
        assert!(before_tsf.get("tsfOwner").is_none());
        tsf_write
            .write_all(b"{\"type\":\"tsf-focus\",\"focused\":true}\n")
            .await
            .expect("write tsf focus");
        tokio::time::sleep(Duration::from_millis(60)).await;
        server.broadcast(&ImeSessionEvent::Commit {
            text: String::from("claimed"),
        });
        let tray_claim = read_message(&mut tray_reader).await.expect("tray claimed");
        let tsf_claim = read_message(&mut tsf_reader).await.expect("tsf claimed");
        assert_eq!(tray_claim["owner"].as_str(), Some("tsf"));
        assert!(tray_claim.get("tsfOwner").is_none());
        assert_eq!(tsf_claim["tsfOwner"].as_bool(), Some(true));
        assert!(tsf_claim.get("owner").is_none());
        let mut line = String::new();
        let writer_result = tokio::time::timeout(
            Duration::from_millis(120),
            writer_reader.read_line(&mut line),
        )
        .await;
        assert!(writer_result.is_err(), "writer socket must stay silent");
        tsf_write
            .write_all(b"{\"type\":\"tsf-focus\",\"focused\":false}\n")
            .await
            .expect("write tsf blur");
        tokio::time::sleep(Duration::from_millis(60)).await;
        server.broadcast(&ImeSessionEvent::Commit {
            text: String::from("released"),
        });
        let released_tray = read_message(&mut tray_reader).await.expect("released tray");
        let released_tsf = read_message(&mut tsf_reader).await.expect("released tsf");
        assert!(released_tray.get("owner").is_none());
        assert!(released_tsf.get("tsfOwner").is_none());
        server.close().await;
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn server_preserves_trigger_order_per_socket() {
        use crate::triggers::{IpcTriggerSource, TriggerEvent, TriggerHub};

        let directory = test_directory("server-trigger-order");
        let socket_path = directory.join("control.sock");
        let session = Arc::new(ImeSession::new(crate::session::ImeSessionOptions {
            environment: Environment::new(),
            data_root: Some(directory.clone()),
            settings: None,
            on_event: Arc::new(|_event| {}),
        }));
        let hub = Arc::new(TriggerHub::new());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        let detach = hub.subscribe(Arc::new(move |event: TriggerEvent| {
            if let Ok(mut guard) = sink.lock() {
                guard.push(format!("{}:{}", event.source, event.action.as_str()));
            }
        }));
        let keyboard = IpcTriggerSource::new("keyboard", Arc::clone(&hub));
        let server = ImeServer::new(ImeServerOptions {
            session,
            socket_path: socket_path.clone(),
            on_trigger: Arc::new(move |action| keyboard.feed(action)),
            on_shutdown: None,
            environment: Environment::new(),
            platform: Some(PlatformId::Linux),
        });
        server.listen().await.expect("listen");
        let mut stream = tokio::net::UnixStream::connect(&socket_path)
            .await
            .expect("connect");
        let mut payload = String::new();
        for _ in 0..200 {
            payload.push_str("{\"type\":\"trigger\",\"action\":\"press\"}\n");
            payload.push_str("{\"type\":\"trigger\",\"action\":\"release\"}\n");
        }
        stream
            .write_all(payload.as_bytes())
            .await
            .expect("write triggers");
        stream.flush().await.expect("flush");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let count = seen.lock().map(|guard| guard.len()).unwrap_or(0);
            if count == 400 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "received {count}/400 triggers"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let events = seen.lock().map(|guard| guard.clone()).unwrap_or_default();
        let expected: Vec<String> = (0..200)
            .flat_map(|_| {
                [
                    String::from("keyboard:press"),
                    String::from("keyboard:release"),
                ]
            })
            .collect();
        assert_eq!(events, expected);
        hub.unsubscribe(detach);
        server.close().await;
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn computes_the_default_control_socket_path() {
        let mut environment = Environment::new();
        environment.insert(
            String::from("XDG_RUNTIME_DIR"),
            String::from("/run/user/1000"),
        );
        assert_eq!(
            ime_server_socket_path(&environment, PlatformId::Linux),
            PathBuf::from("/run/user/1000/dsh-speech-ime/control.sock")
        );
        environment.insert(
            String::from("DSH_SPEECH_IME_SOCKET"),
            String::from("/tmp/custom.sock"),
        );
        assert_eq!(
            ime_server_socket_path(&environment, PlatformId::Linux),
            PathBuf::from("/tmp/custom.sock")
        );
        environment.remove("XDG_RUNTIME_DIR");
        environment.remove("DSH_SPEECH_IME_SOCKET");
        let path = ime_server_socket_path(&environment, PlatformId::Windows);
        assert_eq!(
            path.to_string_lossy(),
            "\\\\.\\pipe\\dsh-speech-ime-control"
        );
    }
}
