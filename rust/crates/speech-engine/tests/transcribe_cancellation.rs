use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use speech_engine::backend::RunningBackend;
use speech_engine::test_support::{start_backend_with_scripted, ScriptedMode, ScriptedProvider};
use speech_platform::{current_platform_id, read_lock_file, IpcStream};
use speech_protocol::{
    default_shared_config, encode_message, engine_endpoint, write_shared_config, EngineClientRole,
    EngineRequest, HostFacts, SharedConfig, ENGINE_PROTOCOL_VERSION,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, ReadHalf, WriteHalf};

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-engine-cancel-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

fn host_facts() -> HostFacts {
    HostFacts {
        cpus: 4,
        total_mem_bytes: 12 * 1024 * 1024 * 1024,
    }
}

fn base_config(root: &Path, max_pending: u32) -> SharedConfig {
    let mut shared = default_shared_config(&root.to_string_lossy(), &host_facts());
    shared.gpu_enabled = false;
    shared.mimo_enabled = false;
    shared.idle_timeout_ms = 60_000;
    shared.threads = 1;
    shared.max_log_bytes = 64 * 1024;
    shared.max_pending = max_pending;
    shared
}

async fn start_scripted(
    root: &Path,
    mode: ScriptedMode,
    max_pending: u32,
) -> (RunningBackend, ScriptedProvider) {
    let config = base_config(root, max_pending);
    write_shared_config(root, &config)
        .await
        .expect("write config");
    let provider = ScriptedProvider::new(&config);
    provider.set_mode(mode);
    let running = start_backend_with_scripted(
        speech_engine::backend::BackendOptions {
            data_root: root.to_path_buf(),
            provider_id: String::from("multi-xasr"),
        },
        provider.clone(),
    )
    .await
    .expect("start backend")
    .expect("backend lock acquired");
    (running, provider)
}

async fn stop_backend(mut running: RunningBackend, root: &Path) {
    running.close();
    let _ = tokio::time::timeout(Duration::from_secs(4), running.wait()).await;
    let _ = std::fs::remove_dir_all(root);
}

struct RawClient {
    writer: WriteHalf<IpcStream>,
    reader: BufReader<ReadHalf<IpcStream>>,
}

impl RawClient {
    async fn connect(root: &Path) -> Self {
        let endpoint = engine_endpoint(root, "multi-xasr", current_platform_id());
        let stream = IpcStream::connect(&endpoint.address)
            .await
            .expect("connect");
        let (read_half, write_half) = tokio::io::split(stream);
        Self {
            writer: write_half,
            reader: BufReader::new(read_half),
        }
    }

    async fn send(&mut self, request: &EngineRequest) {
        let line = encode_message(request).expect("encode");
        self.writer
            .write_all(line.as_bytes())
            .await
            .expect("write request");
        self.writer.flush().await.expect("flush request");
    }

    async fn read_json(&mut self, timeout: Duration) -> Option<Value> {
        let mut line = String::new();
        match tokio::time::timeout(timeout, self.reader.read_line(&mut line)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => None,
            Ok(Ok(_)) => serde_json::from_str(line.trim()).ok(),
        }
    }

    async fn handshake(&mut self, token: &str, id: u64) -> Value {
        self.send(&EngineRequest::Hello {
            id,
            token: token.to_string(),
            protocol: ENGINE_PROTOCOL_VERSION,
            client_id: Some(String::from("test:client")),
            role: Some(EngineClientRole::Test),
        })
        .await;
        let response = self
            .read_json(Duration::from_secs(2))
            .await
            .expect("hello response");
        assert_eq!(response.get("id").and_then(Value::as_u64), Some(id));
        assert_eq!(
            response.get("ok").and_then(Value::as_bool),
            Some(true),
            "handshake failed: {response}"
        );
        response
    }

    async fn request(&mut self, request: &EngineRequest) -> Value {
        self.send(request).await;
        self.read_json(Duration::from_secs(2))
            .await
            .expect("response")
    }

    async fn status(&mut self, id: u64) -> Value {
        self.request(&EngineRequest::Status { id }).await
    }
}

async fn token_for(root: &Path) -> String {
    let endpoint = engine_endpoint(root, "multi-xasr", current_platform_id());
    let read = read_lock_file(&endpoint.lock_path).await;
    read.owner.expect("lock owner").token
}

fn transcribe_request(id: u64) -> EngineRequest {
    EngineRequest::Transcribe {
        id,
        audio: String::from("aGVsbG8="),
        language: String::from("auto"),
        hotwords: None,
    }
}

async fn wait_for_pending(provider: &ScriptedProvider, expected: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if provider.pending() == expected {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn disconnect_cancels_inflight_transcribe_and_releases_queue() {
    let root = temp_root("disconnect");
    let (running, provider) = start_scripted(&root, ScriptedMode::Hang, 2).await;
    let token = token_for(&root).await;
    let mut client = RawClient::connect(&root).await;
    client.handshake(&token, 1).await;
    client.send(&transcribe_request(2)).await;
    assert!(
        wait_for_pending(&provider, 1, Duration::from_secs(2)).await,
        "transcribe must reach the provider"
    );
    drop(client);
    let dropped_at = Instant::now();
    let mut status_client = RawClient::connect(&root).await;
    status_client.handshake(&token, 1).await;
    let deadline = dropped_at + Duration::from_millis(500);
    let mut released = false;
    while Instant::now() < deadline {
        if provider.pending() == 0 {
            let response = status_client.status(2).await;
            let busy = response
                .pointer("/result/busy")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if !busy {
                released = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        released,
        "provider pending and backend active_requests must reach zero within 500ms"
    );
    drop(status_client);
    stop_backend(running, &root).await;
}

#[tokio::test]
async fn abort_request_cancels_single_transcribe() {
    let root = temp_root("abort");
    let (running, provider) = start_scripted(&root, ScriptedMode::Hang, 2).await;
    let token = token_for(&root).await;
    let mut client = RawClient::connect(&root).await;
    client.handshake(&token, 1).await;
    client.send(&transcribe_request(2)).await;
    assert!(wait_for_pending(&provider, 1, Duration::from_secs(2)).await);
    client
        .send(&EngineRequest::Abort { id: 3, target: 2 })
        .await;
    let mut abort_ok = false;
    let mut cancelled_error = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !(abort_ok && cancelled_error) {
        let Some(message) = client.read_json(Duration::from_secs(1)).await else {
            break;
        };
        match message.get("id").and_then(Value::as_u64) {
            Some(3) => {
                assert_eq!(
                    message.get("ok").and_then(Value::as_bool),
                    Some(true),
                    "abort must reply ok: {message}"
                );
                abort_ok = true;
            }
            Some(2) => {
                assert_eq!(
                    message.get("ok").and_then(Value::as_bool),
                    Some(false),
                    "aborted transcribe must fail: {message}"
                );
                let code = message
                    .pointer("/error/code")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                assert_eq!(
                    code, "cancelled",
                    "aborted transcribe must end as cancelled: {message}"
                );
                cancelled_error = true;
            }
            _ => {}
        }
    }
    assert!(abort_ok, "abort request must be acknowledged");
    assert!(
        cancelled_error,
        "aborted transcribe must end with cancelled error"
    );
    let status = client.status(4).await;
    assert_eq!(status.get("id").and_then(Value::as_u64), Some(4));
    assert_eq!(
        status.get("ok").and_then(Value::as_bool),
        Some(true),
        "connection must remain usable: {status}"
    );
    drop(client);
    stop_backend(running, &root).await;
}

#[tokio::test]
async fn control_requests_answer_while_transcribe_in_flight() {
    let root = temp_root("control");
    let (running, provider) = start_scripted(&root, ScriptedMode::Hang, 2).await;
    let token = token_for(&root).await;
    let mut client = RawClient::connect(&root).await;
    client.handshake(&token, 1).await;
    client.send(&transcribe_request(2)).await;
    assert!(wait_for_pending(&provider, 1, Duration::from_secs(2)).await);
    let started = Instant::now();
    client.send(&EngineRequest::Status { id: 3 }).await;
    let mut answered = None;
    while started.elapsed() < Duration::from_secs(1) {
        let Some(message) = client.read_json(Duration::from_millis(500)).await else {
            break;
        };
        if message.get("id").and_then(Value::as_u64) == Some(3) {
            answered = Some(message);
            break;
        }
    }
    let response = answered.expect("status must be answered while transcribe is in flight");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "status took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(response.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        provider.pending(),
        1,
        "transcribe must still be in flight while status answers"
    );
    drop(client);
    stop_backend(running, &root).await;
}

#[tokio::test]
async fn third_request_succeeds_after_two_disconnected_requests() {
    let root = temp_root("third");
    let (running, provider) = start_scripted(&root, ScriptedMode::Hang, 2).await;
    let token = token_for(&root).await;
    for _ in 0..2 {
        let mut client = RawClient::connect(&root).await;
        client.handshake(&token, 1).await;
        client.send(&transcribe_request(2)).await;
        assert!(
            wait_for_pending(&provider, 1, Duration::from_secs(2)).await,
            "transcribe must reach the provider"
        );
        drop(client);
        assert!(
            wait_for_pending(&provider, 0, Duration::from_millis(500)).await,
            "disconnect must release pending within 500ms"
        );
    }
    assert_eq!(provider.calls(), 2);
    provider.set_mode(ScriptedMode::Succeed);
    let mut client = RawClient::connect(&root).await;
    client.handshake(&token, 1).await;
    let response = client.request(&transcribe_request(2)).await;
    assert_eq!(
        response.get("ok").and_then(Value::as_bool),
        Some(true),
        "third request must succeed: {response}"
    );
    let text = response
        .pointer("/result/text")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        text.contains("scripted"),
        "unexpected transcript payload: {response}"
    );
    assert!(
        !response.to_string().contains("is full"),
        "third request must not report a full queue: {response}"
    );
    drop(client);
    stop_backend(running, &root).await;
}
