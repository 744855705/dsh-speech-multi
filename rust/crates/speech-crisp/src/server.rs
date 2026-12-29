//! A resident CrispASR HTTP server for one model.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use reqwest::multipart::{Form, Part};
use serde_json::Value;
use speech_gpu::free_port;
use speech_platform::{
    attach_child_to_parent_death, configure_child_for_parent_death, hidden_tokio_command,
    ParentDeathGuard,
};
use speech_protocol::CancellationToken;
use tokio::io::AsyncReadExt as _;
use tokio::process::Child;

/// How long a server may take to load the model and answer health.
const START_TIMEOUT_MS: u64 = 300_000;
/// Grace before a shutdown escalates to SIGKILL.
const STOP_GRACE_MS: u64 = 5_000;
/// Slice length for long recordings.
const CHUNK_SECONDS: u32 = 30;

/// Log line callback.
pub type LogCallback = Arc<dyn Fn(&str) + Send + Sync>;
/// Server argument builder.
pub type ArgumentsCallback = Arc<dyn Fn(u16) -> Vec<String> + Send + Sync>;
/// Server stopped callback.
pub type StoppedCallback = Arc<dyn Fn() + Send + Sync>;

/// Options for one CrispASR server.
pub struct CrispServerOptions {
    pub binary: PathBuf,
    pub threads: u32,
    pub environment: BTreeMap<String, String>,
    pub on_log: Option<LogCallback>,
    pub arguments: ArgumentsCallback,
    pub chunk_seconds: Option<u32>,
    pub chunk_overlap: Option<u32>,
    pub on_stopped: Option<StoppedCallback>,
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

fn lock_inner(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|error| error.into_inner())
}

struct Inner {
    child: Option<Child>,
    death_guard: Option<ParentDeathGuard>,
    log_tasks: Vec<tokio::task::JoinHandle<()>>,
    port: Option<u16>,
    attached: bool,
}

async fn terminate_child(child: &mut Child, grace_ms: u64) {
    let Some(pid) = child.id() else {
        return;
    };
    let platform = speech_platform::host_profile(None);
    let label = format!("speech-multi crispasr {pid}");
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

async fn run_exchange<T, F>(
    exchange: F,
    cancel: &CancellationToken,
    timeout_ms: u64,
) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    tokio::select! {
        () = cancel.cancelled() => Err(String::from("speech-multi request cancelled")),
        result = async {
            if timeout_ms == 0 {
                exchange.await
            } else {
                match tokio::time::timeout(Duration::from_millis(timeout_ms), exchange).await {
                    Ok(result) => result,
                    Err(_) => Err(format!(
                        "speech-multi CrispASR server timed out after {timeout_ms} ms"
                    )),
                }
            }
        } => result,
    }
}

/// One resident CrispASR server.
pub struct CrispServer {
    options: CrispServerOptions,
    inner: Mutex<Inner>,
    start_lock: tokio::sync::Mutex<()>,
    tail: Arc<Mutex<String>>,
}

impl CrispServer {
    /// Build a server for one model.
    #[must_use]
    pub fn new(options: CrispServerOptions) -> Self {
        Self {
            options,
            inner: Mutex::new(Inner {
                child: None,
                death_guard: None,
                log_tasks: Vec::new(),
                port: None,
                attached: false,
            }),
            start_lock: tokio::sync::Mutex::new(()),
            tail: Arc::new(Mutex::new(String::new())),
        }
    }

    /// Attach to an already-listening test server without spawning a process.
    #[must_use]
    pub fn attach_for_test(
        port: u16,
        chunk_seconds: Option<u32>,
        chunk_overlap: Option<u32>,
    ) -> Self {
        let options = CrispServerOptions {
            binary: PathBuf::from("speech-crisp-test-server"),
            threads: 1,
            environment: BTreeMap::new(),
            on_log: None,
            arguments: Arc::new(|_port| Vec::new()),
            chunk_seconds,
            chunk_overlap,
            on_stopped: None,
        };
        Self {
            options,
            inner: Mutex::new(Inner {
                child: None,
                death_guard: None,
                log_tasks: Vec::new(),
                port: Some(port),
                attached: true,
            }),
            start_lock: tokio::sync::Mutex::new(()),
            tail: Arc::new(Mutex::new(String::new())),
        }
    }

    #[must_use]
    pub fn port(&self) -> Option<u16> {
        lock_inner(&self.inner).port
    }

    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        lock_inner(&self.inner).child.as_ref().and_then(Child::id)
    }

    /// Recent non-empty log lines from stdout/stderr, joined for diagnostics.
    #[must_use]
    pub fn log_tail(&self, max_lines: usize) -> String {
        let joined = self
            .tail
            .lock()
            .map(|guard| {
                guard
                    .trim()
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .rev()
                    .take(max_lines)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default();
        joined
            .chars()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    #[must_use]
    pub fn running(&self) -> bool {
        let mut inner = lock_inner(&self.inner);
        if inner.attached {
            return inner.port.is_some();
        }
        let alive = match inner.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        };
        alive && inner.port.is_some()
    }

    async fn http_health(url: &str, cancel: &CancellationToken) -> Option<bool> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1000))
            .build()
            .ok()?;
        let future = client.get(url).send();
        tokio::select! {
            _ = cancel.cancelled() => None,
            result = future => result.ok().map(|response| response.status().is_success()),
        }
    }

    /// Start the server and wait until it accepts requests.
    pub async fn start(&self, cancel: &CancellationToken) -> Result<u16, String> {
        let _guard = self.start_lock.lock().await;
        if cancel.is_cancelled() {
            return Err(String::from(
                "speech-multi CrispASR server startup cancelled",
            ));
        }
        {
            let mut inner = lock_inner(&self.inner);
            if inner.attached && inner.port.is_some() {
                if let Some(port) = inner.port {
                    return Ok(port);
                }
            }
            if let Some(port) = inner.port {
                if let Some(child) = inner.child.as_mut() {
                    if matches!(child.try_wait(), Ok(None)) {
                        return Ok(port);
                    }
                }
            }
            inner.child = None;
            inner.death_guard = None;
            for task in inner.log_tasks.drain(..) {
                task.abort();
            }
            inner.port = None;
        }
        if let Ok(mut guard) = self.tail.lock() {
            guard.clear();
        }
        let port = free_port().await?;
        let args = (self.options.arguments)(port);
        let mut environment = self.options.environment.clone();
        environment.insert(String::from("GGML_VK_DISABLE_F16"), String::from("1"));
        let mut command = hidden_tokio_command(&self.options.binary);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .envs(&environment)
            .kill_on_drop(true);
        configure_child_for_parent_death(&mut command);
        let mut child = command.spawn().map_err(|error| {
            format!(
                "speech-multi could not start crispasr {}: {error}",
                self.options.binary.display()
            )
        })?;
        let death_guard = attach_child_to_parent_death(&child);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut log_tasks = Vec::new();
        if let Some(reader) = stdout {
            let tail = Arc::clone(&self.tail);
            let on_log = self.options.on_log.clone();
            log_tasks.push(tokio::spawn(async move {
                drain_log(reader, &tail, &on_log).await;
            }));
        }
        if let Some(reader) = stderr {
            let tail = Arc::clone(&self.tail);
            let on_log = self.options.on_log.clone();
            log_tasks.push(tokio::spawn(async move {
                drain_log(reader, &tail, &on_log).await;
            }));
        }
        {
            let mut inner = lock_inner(&self.inner);
            inner.child = Some(child);
            inner.death_guard = death_guard;
            inner.log_tasks = log_tasks;
        }
        let deadline = now_millis() + START_TIMEOUT_MS;
        let url = format!("http://127.0.0.1:{port}/health");
        let mut ready = false;
        while now_millis() < deadline && !cancel.is_cancelled() {
            {
                let mut inner = lock_inner(&self.inner);
                if let Some(child) = inner.child.as_mut() {
                    if let Ok(Some(_)) = child.try_wait() {
                        break;
                    }
                }
            }
            if Self::http_health(&url, cancel).await == Some(true) {
                ready = true;
                break;
            }
            if cancel.is_cancelled() {
                break;
            }
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
        if !ready {
            let suffix = self.log_tail(4);
            self.stop().await;
            if cancel.is_cancelled() {
                return Err(String::from(
                    "speech-multi CrispASR server startup cancelled",
                ));
            }
            return Err(format!(
                "speech-multi CrispASR server did not become ready: {suffix}"
            ));
        }
        lock_inner(&self.inner).port = Some(port);
        Ok(port)
    }

    /// Transcribe one recording over the OpenAI-compatible endpoint.
    pub async fn transcribe(
        &self,
        audio: &[u8],
        cancel: &CancellationToken,
        language: &str,
    ) -> Result<String, String> {
        self.transcribe_with_timeout(audio, cancel, language, 0)
            .await
    }

    /// Transcribe one recording with a bound on the HTTP exchange; 0 disables the timeout.
    pub async fn transcribe_with_timeout(
        &self,
        audio: &[u8],
        cancel: &CancellationToken,
        language: &str,
        timeout_ms: u64,
    ) -> Result<String, String> {
        let port = lock_inner(&self.inner).port;
        let Some(port) = port else {
            return Err(String::from("speech-multi CrispASR server is not running"));
        };
        if !self.running() {
            return Err(String::from("speech-multi CrispASR server is not running"));
        }
        let part = Part::bytes(audio.to_vec())
            .file_name("recording.wav")
            .mime_str("audio/wav")
            .map_err(|error| error.to_string())?;
        let form = Form::new()
            .part("file", part)
            .text("language", language.to_string())
            .text("response_format", "json")
            .text(
                "chunk_seconds",
                self.options
                    .chunk_seconds
                    .unwrap_or(CHUNK_SECONDS)
                    .to_string(),
            )
            .text(
                "chunk_overlap",
                self.options.chunk_overlap.unwrap_or(0).to_string(),
            );
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/v1/audio/transcriptions");
        let exchange = async move {
            let response = client
                .post(&url)
                .multipart(form)
                .send()
                .await
                .map_err(|error| error.to_string())?;
            let status = response.status();
            let text = response.text().await.map_err(|error| error.to_string())?;
            if !status.is_success() {
                let excerpt: String = text.chars().take(200).collect();
                return Err(format!(
                    "speech-multi CrispASR server answered {}: {excerpt}",
                    status.as_u16()
                ));
            }
            let payload: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
            transcript_text(&payload)
        };
        run_exchange(exchange, cancel, timeout_ms).await
    }

    /// Probe the server without running a transcription.
    pub async fn ping(&self, cancel: &CancellationToken) -> Result<(), String> {
        let port = lock_inner(&self.inner).port;
        let Some(port) = port else {
            return Err(String::from("speech-multi CrispASR server is not running"));
        };
        if !self.running() {
            return Err(String::from("speech-multi CrispASR server is not running"));
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| error.to_string())?;
        let future = client.get(format!("http://127.0.0.1:{port}/health")).send();
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(String::from("speech-multi keepalive cancelled")),
            result = future => result.map_err(|error| error.to_string())?,
        };
        if !response.status().is_success() {
            return Err(format!(
                "speech-multi CrispASR server answered {} to a keepalive",
                response.status().as_u16()
            ));
        }
        Ok(())
    }

    /// Stop the process and release its memory.
    pub async fn stop(&self) {
        let (child, death_guard, log_tasks) = {
            let mut inner = lock_inner(&self.inner);
            inner.port = None;
            inner.attached = false;
            (
                inner.child.take(),
                inner.death_guard.take(),
                std::mem::take(&mut inner.log_tasks),
            )
        };
        if let Some(mut child) = child {
            terminate_child(&mut child, STOP_GRACE_MS).await;
        }
        for task in log_tasks {
            task.abort();
        }
        drop(death_guard);
        if let Some(callback) = &self.options.on_stopped {
            callback();
        }
    }
}

/// Extract the transcript from an OpenAI-compatible JSON response.
pub fn transcript_text(payload: &Value) -> Result<String, String> {
    let Some(object) = payload.as_object() else {
        return Err(String::from(
            "speech-multi CrispASR server returned a non-object response",
        ));
    };
    match object.get("text") {
        None => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(String::from(
            "speech-multi CrispASR server returned a non-string text field",
        )),
    }
}

async fn drain_log<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    tail: &Arc<Mutex<String>>,
    on_log: &Option<LogCallback>,
) {
    let mut buffer = [0u8; 2048];
    while let Ok(count) = reader.read(&mut buffer).await {
        if count == 0 {
            break;
        }
        let chunk = String::from_utf8_lossy(&buffer[..count]).into_owned();
        if let Ok(mut guard) = tail.lock() {
            guard.push_str(&chunk);
            if guard.len() > 4000 {
                let mut cut = guard.len() - 4000;
                while !guard.is_char_boundary(cut) {
                    cut += 1;
                }
                let trimmed = guard[cut..].to_string();
                *guard = trimmed;
            }
        }
        if let Some(callback) = on_log {
            for line in chunk.lines() {
                if !line.trim().is_empty() {
                    callback(line.trim_end());
                }
            }
        }
    }
}
