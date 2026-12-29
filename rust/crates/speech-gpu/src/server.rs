//! A resident llama.cpp server for one GPU model.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use speech_platform::{
    attach_child_to_parent_death, configure_child_for_parent_death, hidden_tokio_command,
    ParentDeathGuard, ServerTuning,
};
use speech_protocol::state_file::random_hex;
use speech_protocol::CancellationToken;
use tokio::io::AsyncReadExt as _;
use tokio::process::Child;

use crate::files::GpuFilePaths;
use crate::spec::{context_for, GpuInferenceProtocol, CONTEXT_LONG};

/// How long the server may take to answer its health endpoint.
const START_TIMEOUT_MS: u64 = 120_000;
/// Grace before a shutdown escalates to SIGKILL.
const STOP_GRACE_MS: u64 = 5_000;
/// OpenAI-compatible transcription endpoint llama.cpp serves.
const TRANSCRIPTION_ENDPOINT: &str = "/v1/audio/transcriptions";

/// Log line callback.
pub type LogCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// Where a resident server listens and what it serves.
pub struct ServerOptions {
    /// Path to `llama-server`.
    pub binary: PathBuf,
    /// Model and audio tower.
    pub files: GpuFilePaths,
    /// Wire protocol the runtime serves.
    pub protocol: GpuInferenceProtocol,
    /// CPU threads for the audio tower and prompt work.
    pub threads: u32,
    /// Library path the runtime needs.
    pub environment: BTreeMap<String, String>,
    /// Diagnostic lines.
    pub on_log: Option<LogCallback>,
    /// Terms to bias towards.
    pub hotwords: Vec<String>,
    /// Driver-specific arguments.
    pub tuning: ServerTuning,
    /// Called after the process is gone.
    pub on_stopped: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Build the prompt that carries a recording.
#[must_use]
pub fn audio_prompt(marker: &str, hotwords: &[String]) -> String {
    let terms: Vec<&str> = hotwords
        .iter()
        .map(String::as_str)
        .filter(|term| !term.trim().is_empty())
        .collect();
    let system = if terms.is_empty() {
        String::new()
    } else {
        format!(
            "<|im_start|>system\n音频中可能出现以下词语：{}\n<|im_end|>",
            terms.join("、")
        )
    };
    format!("{system}<|im_start|>user\n{marker}<|im_end|><|im_start|>assistant\n")
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

/// Ask the kernel for a free loopback port.
pub async fn free_port() -> Result<u16, String> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|error| format!("speech-multi could not bind a loopback port: {error}"))?;
    let address = listener
        .local_addr()
        .map_err(|error| format!("speech-multi could not inspect a loopback port: {error}"))?;
    Ok(address.port())
}

async fn http_get_status(
    client: &reqwest::Client,
    url: &str,
    cancel: &CancellationToken,
) -> Option<u16> {
    let future = client.get(url).send();
    tokio::select! {
        _ = cancel.cancelled() => None,
        result = future => result.ok().map(|response| response.status().as_u16()),
    }
}

/// Wait until the server reports itself healthy, cancelling immediately when asked.
pub async fn wait_server_ready(port: u16, deadline: u64, cancel: &CancellationToken) -> bool {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(1000))
        .build()
    {
        Ok(client) => client,
        Err(_) => return false,
    };
    let url = format!("http://127.0.0.1:{port}/health");
    while now_millis() < deadline && !cancel.is_cancelled() {
        if let Some(status) = http_get_status(&client, &url, cancel).await {
            if (200..300).contains(&status) {
                return true;
            }
        }
        if cancel.is_cancelled() {
            return false;
        }
        tokio::select! {
            () = cancel.cancelled() => return false,
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
    false
}

async fn terminate_child(child: &mut Child, grace_ms: u64) {
    let Some(pid) = child.id() else {
        return;
    };
    let platform = speech_platform::host_profile(None);
    let label = format!("speech-multi llama-server {pid}");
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
                        "speech-multi llama-server timed out after {timeout_ms} ms"
                    )),
                }
            }
        } => result,
    }
}

async fn wait_or_terminate(
    child: &mut Child,
    cancellation: &CancellationToken,
    cancelled_message: &str,
) -> Result<std::process::ExitStatus, String> {
    let pid = child.id();
    let wait = child.wait();
    tokio::pin!(wait);
    let termination = async {
        cancellation.cancelled().await;
        if let Some(pid) = pid {
            let platform = speech_platform::host_profile(None);
            let _ = platform.terminate_tree(pid, 5_000).await;
        }
    };
    tokio::pin!(termination);
    let mut terminated = false;
    let status = loop {
        tokio::select! {
            result = &mut wait => break result.map_err(|error| error.to_string())?,
            _ = &mut termination, if !terminated => { terminated = true; }
        }
    };
    if cancellation.is_cancelled() {
        Err(cancelled_message.to_string())
    } else {
        Ok(status)
    }
}

fn lock_inner(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|error| error.into_inner())
}

struct Inner {
    child: Option<Child>,
    death_guard: Option<ParentDeathGuard>,
    log_tasks: Vec<tokio::task::JoinHandle<()>>,
    port: Option<u16>,
    marker: Option<String>,
    attached: bool,
}

/// One resident model server.
pub struct LlamaServer {
    options: ServerOptions,
    inner: Mutex<Inner>,
    start_lock: tokio::sync::Mutex<()>,
    tail: Arc<Mutex<String>>,
}

impl LlamaServer {
    /// Build a server for one model.
    #[must_use]
    pub fn new(options: ServerOptions) -> Self {
        Self {
            options,
            inner: Mutex::new(Inner {
                child: None,
                death_guard: None,
                log_tasks: Vec::new(),
                port: None,
                marker: None,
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
        protocol: GpuInferenceProtocol,
        marker: Option<&str>,
        hotwords: Vec<String>,
    ) -> Self {
        let options = ServerOptions {
            binary: PathBuf::from("speech-gpu-test-server"),
            files: GpuFilePaths {
                model: PathBuf::from("model.gguf"),
                mmproj: PathBuf::from("mmproj.gguf"),
            },
            protocol,
            threads: 1,
            environment: BTreeMap::new(),
            on_log: None,
            hotwords,
            tuning: ServerTuning::default(),
            on_stopped: None,
        };
        Self {
            options,
            inner: Mutex::new(Inner {
                child: None,
                death_guard: None,
                log_tasks: Vec::new(),
                port: Some(port),
                marker: marker.map(str::to_string),
                attached: true,
            }),
            start_lock: tokio::sync::Mutex::new(()),
            tail: Arc::new(Mutex::new(String::new())),
        }
    }

    /// The wire protocol this server speaks.
    #[must_use]
    pub fn protocol(&self) -> GpuInferenceProtocol {
        self.options.protocol
    }

    /// Port it listens on, when running.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        lock_inner(&self.inner).port
    }

    /// Process id, when spawned.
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
            .map(|tail| {
                tail.trim()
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

    /// Whether the server is alive and serving.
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

    fn server_arguments(&self, port: u16) -> Vec<String> {
        let tuning = &self.options.tuning;
        let mut args = vec![
            String::from("-m"),
            self.options.files.model.to_string_lossy().into_owned(),
            String::from("--mmproj"),
            self.options.files.mmproj.to_string_lossy().into_owned(),
            String::from("--host"),
            String::from("127.0.0.1"),
            String::from("--port"),
            port.to_string(),
            String::from("-ngl"),
            String::from("99"),
            String::from("-c"),
            CONTEXT_LONG.to_string(),
            String::from("--parallel"),
            tuning.parallel.unwrap_or(2).to_string(),
            String::from("-t"),
            self.options.threads.to_string(),
            String::from("--no-webui"),
        ];
        if let Some(ubatch) = tuning.ubatch {
            args.push(String::from("-ub"));
            args.push(ubatch.to_string());
        }
        if tuning.warmup == Some(false) {
            args.push(String::from("--no-warmup"));
        }
        if tuning.mmproj_offload == Some(false) {
            args.push(String::from("--no-mmproj-offload"));
        }
        args
    }

    /// Start the process and wait until it answers requests.
    pub async fn start(&self, cancel: &CancellationToken) -> Result<u16, String> {
        let _start_guard = self.start_lock.lock().await;
        if cancel.is_cancelled() {
            return Err(String::from("speech-multi llama-server startup cancelled"));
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
            inner.marker = None;
        }
        if let Ok(mut guard) = self.tail.lock() {
            guard.clear();
        }
        let port = free_port().await?;
        let args = self.server_arguments(port);
        let mut command = hidden_tokio_command(&self.options.binary);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .envs(&self.options.environment)
            .kill_on_drop(true);
        configure_child_for_parent_death(&mut command);
        let mut child = command.spawn().map_err(|error| {
            format!(
                "speech-multi could not start llama-server {}: {error}",
                self.options.binary.display()
            )
        })?;
        let death_guard = attach_child_to_parent_death(&child);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut log_tasks = Vec::new();
        if let Some(output) = stdout {
            let tail = Arc::clone(&self.tail);
            let on_log = self.options.on_log.clone();
            log_tasks.push(tokio::spawn(async move {
                drain_log(output, &tail, &on_log).await;
            }));
        }
        if let Some(error) = stderr {
            let tail = Arc::clone(&self.tail);
            let on_log = self.options.on_log.clone();
            log_tasks.push(tokio::spawn(async move {
                drain_log(error, &tail, &on_log).await;
            }));
        }
        {
            let mut inner = lock_inner(&self.inner);
            inner.child = Some(child);
            inner.death_guard = death_guard;
            inner.log_tasks = log_tasks;
        }
        let deadline = now_millis() + START_TIMEOUT_MS;
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_millis(1000))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                self.stop().await;
                return Err(error.to_string());
            }
        };
        let health_url = format!("http://127.0.0.1:{port}/health");
        let mut ready = false;
        let mut exited = false;
        while now_millis() < deadline && !cancel.is_cancelled() {
            {
                let mut inner = lock_inner(&self.inner);
                if let Some(child) = inner.child.as_mut() {
                    if let Ok(Some(_)) = child.try_wait() {
                        exited = true;
                    }
                }
            }
            if exited {
                break;
            }
            if let Some(status) = http_get_status(&client, &health_url, cancel).await {
                if (200..300).contains(&status) {
                    ready = true;
                    break;
                }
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
            let suffix = self.log_tail(3);
            self.stop().await;
            if cancel.is_cancelled() {
                return Err(String::from("speech-multi llama-server startup cancelled"));
            }
            return Err(format!(
                "speech-multi llama-server did not become ready: {suffix}"
            ));
        }
        {
            let mut inner = lock_inner(&self.inner);
            inner.port = Some(port);
        }
        if self.options.protocol == GpuInferenceProtocol::OpenaiTranscription {
            return Ok(port);
        }
        let props_url = format!("http://127.0.0.1:{port}/props");
        let props_future = async {
            let response = client.get(&props_url).send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            response.json::<Value>().await.ok()
        };
        let props = tokio::select! {
            _ = cancel.cancelled() => None,
            value = props_future => value,
        };
        let marker = props
            .as_ref()
            .and_then(|value| value.get("media_marker"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let Some(marker) = marker else {
            self.stop().await;
            return Err(String::from(
                "speech-multi llama-server did not report a media marker",
            ));
        };
        lock_inner(&self.inner).marker = Some(marker);
        Ok(port)
    }

    async fn post_json(
        &self,
        url: &str,
        body: &Value,
        cancel: &CancellationToken,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let client = reqwest::Client::new();
        let url = url.to_string();
        let body = body.clone();
        let exchange = async move {
            let response = client
                .post(&url)
                .json(&body)
                .send()
                .await
                .map_err(|error| error.to_string())?;
            let status = response.status();
            let text = response.text().await.map_err(|error| error.to_string())?;
            if !status.is_success() {
                let excerpt: String = text.chars().take(200).collect();
                return Err(format!(
                    "speech-multi llama-server answered {}: {excerpt}",
                    status.as_u16()
                ));
            }
            serde_json::from_str(&text).map_err(|error| error.to_string())
        };
        run_exchange(exchange, cancel, timeout_ms).await
    }

    /// Transcribe one recording over the HTTP API.
    pub async fn transcribe(
        &self,
        audio: &[u8],
        cancel: &CancellationToken,
        max_tokens: u32,
        hotwords: &[String],
        language: Option<&str>,
    ) -> Result<String, String> {
        self.transcribe_with_timeout(audio, cancel, max_tokens, hotwords, language, 0)
            .await
    }

    /// Transcribe one recording with a bound on the HTTP exchange; 0 disables the timeout.
    pub async fn transcribe_with_timeout(
        &self,
        audio: &[u8],
        cancel: &CancellationToken,
        max_tokens: u32,
        hotwords: &[String],
        language: Option<&str>,
        timeout_ms: u64,
    ) -> Result<String, String> {
        let (port, marker) = {
            let inner = lock_inner(&self.inner);
            (inner.port, inner.marker.clone())
        };
        let Some(port) = port else {
            return Err(String::from("speech-multi llama-server is not running"));
        };
        if !self.running() {
            return Err(String::from("speech-multi llama-server is not running"));
        }
        if self.options.protocol == GpuInferenceProtocol::OpenaiTranscription {
            let part = Part::bytes(audio.to_vec())
                .file_name("recording.wav")
                .mime_str("audio/wav")
                .map_err(|error| error.to_string())?;
            let mut form = Form::new()
                .part("file", part)
                .text("response_format", "json");
            if let Some(language) = language {
                if !language.is_empty() && language != "auto" {
                    form = form.text("language", language.to_string());
                }
            }
            let client = reqwest::Client::new();
            let url = format!("http://127.0.0.1:{port}{TRANSCRIPTION_ENDPOINT}");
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
                        "speech-multi llama-server answered {}: {excerpt}",
                        status.as_u16()
                    ));
                }
                let payload: Value =
                    serde_json::from_str(&text).map_err(|error| error.to_string())?;
                Ok(payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string())
            };
            return run_exchange(exchange, cancel, timeout_ms).await;
        }
        let Some(marker) = marker else {
            return Err(String::from("speech-multi llama-server is not running"));
        };
        let body = json!({
            "prompt": {
                "prompt_string": audio_prompt(&marker, hotwords),
                "multimodal_data": [base64_encode(audio)],
            },
            "temperature": 0,
            "n_predict": max_tokens,
        });
        let url = format!("http://127.0.0.1:{port}/completion");
        let payload = self.post_json(&url, &body, cancel, timeout_ms).await?;
        Ok(payload
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }

    /// Send one minimal completion purely to keep the device busy.
    pub async fn ping(&self, cancel: &CancellationToken) -> Result<(), String> {
        let (port, _) = {
            let inner = lock_inner(&self.inner);
            (inner.port, inner.marker.clone())
        };
        let Some(port) = port else {
            return Err(String::from("speech-multi llama-server is not running"));
        };
        if !self.running() {
            return Err(String::from("speech-multi llama-server is not running"));
        }
        if self.options.protocol == GpuInferenceProtocol::OpenaiTranscription {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| error.to_string())?;
            let health_future = client.get(format!("http://127.0.0.1:{port}/health")).send();
            let health = tokio::select! {
                _ = cancel.cancelled() => return Err(String::from("speech-multi keepalive cancelled")),
                result = health_future => result.map_err(|error| error.to_string())?,
            };
            if !health.status().is_success() {
                return Err(format!(
                    "speech-multi llama-server answered {} to a keepalive",
                    health.status().as_u16()
                ));
            }
            // `/health` bypasses llama-server's task queue; probe `/slots` when supported so a
            // wedged queue fails keepalive instead of looking healthy.
            let slots_future = client.get(format!("http://127.0.0.1:{port}/slots")).send();
            let slots = tokio::select! {
                _ = cancel.cancelled() => return Err(String::from("speech-multi keepalive cancelled")),
                result = slots_future => result.map_err(|error| error.to_string())?,
            };
            let code = slots.status().as_u16();
            if !(slots.status().is_success() || matches!(code, 404 | 405 | 501)) {
                return Err(format!(
                    "speech-multi llama-server /slots answered {code} to a keepalive"
                ));
            }
            return Ok(());
        }
        let body = json!({
            "prompt": "a",
            "n_predict": 1,
            "temperature": 0,
            "cache_prompt": false,
        });
        let url = format!("http://127.0.0.1:{port}/completion");
        let _ = self.post_json(&url, &body, cancel, 0).await?;
        Ok(())
    }

    /// Stop the process and release its memory.
    pub async fn stop(&self) {
        let (child, death_guard, log_tasks) = {
            let mut inner = lock_inner(&self.inner);
            inner.port = None;
            inner.marker = None;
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

/// Encode bytes as standard base64.
#[must_use]
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let first = chunk[0];
        output.push(TABLE[usize::from(first >> 2)] as char);
        let second = if chunk.len() > 1 { chunk[1] } else { 0 };
        output.push(TABLE[usize::from(((first & 0x03) << 4) | (second >> 4))] as char);
        if chunk.len() > 1 {
            let third = if chunk.len() > 2 { chunk[2] } else { 0 };
            output.push(TABLE[usize::from(((second & 0x0f) << 2) | (third >> 6))] as char);
            if chunk.len() > 2 {
                output.push(TABLE[usize::from(third & 0x3f)] as char);
            } else {
                output.push('=');
            }
        } else {
            output.push('=');
            output.push('=');
        }
    }
    output
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decode standard base64.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(String::from("invalid base64 length"));
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for (chunk_index, chunk) in bytes.chunks(4).enumerate() {
        let last = chunk_index + 1 == bytes.len() / 4;
        let a = base64_value(chunk[0]).ok_or_else(|| String::from("invalid base64 character"))?;
        let b = base64_value(chunk[1]).ok_or_else(|| String::from("invalid base64 character"))?;
        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        if (c_pad || d_pad) && !last {
            return Err(String::from("invalid base64 padding"));
        }
        if c_pad && !d_pad {
            return Err(String::from("invalid base64 padding"));
        }
        let c = if c_pad {
            0
        } else {
            base64_value(chunk[2]).ok_or_else(|| String::from("invalid base64 character"))?
        };
        let d = if d_pad {
            0
        } else {
            base64_value(chunk[3]).ok_or_else(|| String::from("invalid base64 character"))?
        };
        output.push((a << 2) | (b >> 4));
        if !c_pad {
            output.push(((b & 0x0f) << 4) | (c >> 2));
        }
        if !d_pad {
            output.push(((c & 0x03) << 6) | d);
        }
    }
    Ok(output)
}

/// Strip the runtime's own framing from stdout.
#[must_use]
pub fn parse_transcript(stdout: &str) -> String {
    let joined: String = stdout
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    speech_audio::health::sanitize(&joined).trim().to_string()
}

/// Arguments for one CPU batch transcription.
#[must_use]
pub fn transcribe_arguments(
    files: &GpuFilePaths,
    audio_path: &std::path::Path,
    audio_seconds: f64,
    threads: u32,
    cpu: bool,
    protocol: GpuInferenceProtocol,
    language: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        String::from("-m"),
        files.model.to_string_lossy().into_owned(),
        String::from("--mmproj"),
        files.mmproj.to_string_lossy().into_owned(),
        String::from("--audio"),
        audio_path.to_string_lossy().into_owned(),
    ];
    if protocol == GpuInferenceProtocol::OpenaiTranscription {
        if let Some(language) = language {
            if !language.is_empty() && language != "auto" {
                args.push(String::from("-sys"));
                args.push(format!("<|verbatim|><|{}|>", language.to_lowercase()));
            }
        }
        args.push(String::from("-p"));
        args.push(String::from("<__media__>"));
    } else {
        args.push(String::from("-p"));
        args.push(String::from("转写这段音频。"));
    }
    args.extend([
        String::from("-n"),
        String::from("4096"),
        String::from("--temp"),
        String::from("0"),
        String::from("-ngl"),
        if cpu {
            String::from("0")
        } else {
            String::from("99")
        },
    ]);
    if cpu {
        args.push(String::from("--no-mmproj-offload"));
    }
    args.push(String::from("-t"));
    args.push(threads.to_string());
    args.push(String::from("-c"));
    args.push(context_for(audio_seconds).to_string());
    args
}

/// Inputs for one batch CLI transcription.
pub struct LlamaRequest {
    pub binary: PathBuf,
    pub files: GpuFilePaths,
    pub audio: Vec<u8>,
    pub audio_seconds: f64,
    pub threads: u32,
    pub cancellation: CancellationToken,
    pub environment: BTreeMap<String, String>,
    pub cpu: bool,
    pub protocol: GpuInferenceProtocol,
    pub language: Option<String>,
}

/// Result of one batch transcription.
#[derive(Debug, Clone, PartialEq)]
pub struct LlamaResult {
    pub text: String,
    pub inference_seconds: f64,
}

async fn read_text<R: tokio::io::AsyncRead + Unpin>(mut reader: R) -> String {
    let mut text = String::new();
    let _ = reader.read_to_string(&mut text).await;
    text
}

/// Transcribe one recording through the batch CLI.
pub async fn transcribe_with_llama(input: &LlamaRequest) -> Result<LlamaResult, String> {
    let suffix = random_hex(6).map_err(|error| error.to_string())?;
    let directory = std::env::temp_dir().join(format!("dsh-speech-gpu-{suffix}"));
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| error.to_string())?;
    let wav = directory.join("recording.wav");
    tokio::fs::write(&wav, &input.audio)
        .await
        .map_err(|error| error.to_string())?;
    let started = Instant::now();
    let args = transcribe_arguments(
        &input.files,
        &wav,
        input.audio_seconds,
        input.threads,
        input.cpu,
        input.protocol,
        input.language.as_deref(),
    );
    let mut child = hidden_tokio_command(&input.binary)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(&input.environment)
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            format!(
                "speech-multi could not start {}: {error}",
                input.binary.display()
            )
        })?;
    let stdout_task = child
        .stdout
        .take()
        .map(|reader| tokio::spawn(read_text(reader)));
    let stderr_task = child
        .stderr
        .take()
        .map(|reader| tokio::spawn(read_text(reader)));
    let status = match wait_or_terminate(
        &mut child,
        &input.cancellation,
        "speech-multi batch transcription cancelled",
    )
    .await
    {
        Ok(status) => status,
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&directory).await;
            return Err(error);
        }
    };
    let stdout = match stdout_task {
        Some(task) => task.await.unwrap_or_default(),
        None => String::new(),
    };
    let stderr = match stderr_task {
        Some(task) => task.await.unwrap_or_default(),
        None => String::new(),
    };
    let _ = tokio::fs::remove_dir_all(&directory).await;
    if !status.success() {
        let trimmed = stderr.trim();
        let tail: String = trimmed
            .chars()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(format!(
            "speech-multi llama-mtmd-cli failed ({}): {tail}",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(LlamaResult {
        text: parse_transcript(&stdout),
        inference_seconds: started.elapsed().as_secs_f64(),
    })
}
