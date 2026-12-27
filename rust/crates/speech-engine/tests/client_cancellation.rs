use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use speech_engine::backend::RunningBackend;
use speech_engine::client::{EngineClient, EngineClientOptions};
use speech_engine::test_support::{start_backend_with_scripted, ScriptedMode, ScriptedProvider};
use speech_platform::{
    acquire_file_lock, current_platform_id, AcquireLockOptions, FileLock, IpcListener, IpcStream,
};
use speech_protocol::{
    default_shared_config, engine_endpoint, write_shared_config, CancellationToken,
    EngineClientRole, HostFacts, SharedConfig,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-cc-{label}-{}-{}",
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

fn client_for(root: &Path) -> EngineClient {
    EngineClient::with_options(EngineClientOptions {
        data_root: root.to_path_buf(),
        provider_id: String::from("multi-xasr"),
        role: Some(EngineClientRole::Test),
        client_id: Some(String::from("test:client")),
        binary_path: None,
        start_timeout_ms: Some(3_000),
        platform: None,
    })
}

async fn wait_until<F>(timeout: Duration, condition: F) -> bool
where
    F: Fn() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[derive(Default)]
struct FakeOldState {
    transcribe_ids: Mutex<Vec<u64>>,
    abort_targets: Mutex<Vec<u64>>,
    disconnected: AtomicBool,
}

struct FakeOldBackend {
    root: PathBuf,
    lock: FileLock,
    state: Arc<FakeOldState>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeOldBackend {
    async fn start() -> Self {
        let root = temp_root("old-backend");
        let endpoint = engine_endpoint(&root, "multi-xasr", current_platform_id());
        std::fs::create_dir_all(&endpoint.run_directory).expect("run directory");
        let listener = IpcListener::bind(&endpoint.address).expect("bind fake backend");
        let lock = acquire_file_lock(
            &endpoint.lock_path,
            AcquireLockOptions {
                token: Some(String::from("fake-old-backend")),
                ..AcquireLockOptions::default()
            },
        )
        .await
        .expect("fake backend lock");
        let state = Arc::new(FakeOldState::default());
        let task_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let mut listener = listener;
            while let Ok(stream) = listener.accept().await {
                let state = Arc::clone(&task_state);
                tokio::spawn(async move {
                    serve_old_backend(stream, state).await;
                });
            }
        });
        Self {
            root,
            lock,
            state,
            task,
        }
    }

    fn transcribe_ids(&self) -> Vec<u64> {
        self.state
            .transcribe_ids
            .lock()
            .expect("fake state lock")
            .clone()
    }

    fn abort_targets(&self) -> Vec<u64> {
        self.state
            .abort_targets
            .lock()
            .expect("fake state lock")
            .clone()
    }

    fn disconnected(&self) -> bool {
        self.state.disconnected.load(Ordering::SeqCst)
    }

    async fn shutdown(self) {
        self.task.abort();
        self.lock.release().await;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn serve_old_backend(stream: IpcStream, state: Arc<FakeOldState>) {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => {
                state.disconnected.store(true, Ordering::SeqCst);
                return;
            }
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = message.get("id").and_then(Value::as_u64).unwrap_or(0);
        let kind = message.get("type").and_then(Value::as_str).unwrap_or("");
        let response = match kind {
            "hello" => Some(json!({
                "type": "response",
                "id": id,
                "ok": true,
                "result": {
                    "protocol": 1,
                    "providerId": "multi-xasr",
                    "engineVersion": "fake",
                    "capabilities": []
                }
            })),
            "subscribe" => Some(json!({"type": "response", "id": id, "ok": true})),
            "transcribe" => {
                state
                    .transcribe_ids
                    .lock()
                    .expect("fake state lock")
                    .push(id);
                None
            }
            "abort" => {
                let target = message.get("target").and_then(Value::as_u64).unwrap_or(0);
                state
                    .abort_targets
                    .lock()
                    .expect("fake state lock")
                    .push(target);
                Some(json!({
                    "type": "response",
                    "id": id,
                    "ok": false,
                    "error": {
                        "message": "unsupported request type abort",
                        "code": "protocol-error"
                    }
                }))
            }
            _ => Some(json!({
                "type": "response",
                "id": id,
                "ok": false,
                "error": { "message": "unsupported", "code": "protocol-error" }
            })),
        };
        if let Some(response) = response {
            let mut text = response.to_string();
            text.push('\n');
            if write_half.write_all(text.as_bytes()).await.is_err() {
                state.disconnected.store(true, Ordering::SeqCst);
                return;
            }
            if write_half.flush().await.is_err() {
                state.disconnected.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

#[tokio::test]
async fn cancelled_transcribe_sends_abort_and_clears_pending() {
    let root = temp_root("cancel-abort");
    let (running, provider) = start_scripted(&root, ScriptedMode::Hang, 2).await;
    let client = Arc::new(client_for(&root));
    client.connect().await.expect("connect");
    let cancel = CancellationToken::new();
    let transcribe_client = Arc::clone(&client);
    let transcribe_cancel = cancel.clone();
    let handle = tokio::spawn(async move {
        transcribe_client
            .transcribe_cancellable(&[1_u8, 2, 3, 4], "auto", None, &transcribe_cancel)
            .await
    });
    assert!(
        wait_until(Duration::from_secs(2), || provider.pending() == 1).await,
        "transcribe must reach the provider"
    );
    let cancelled_at = Instant::now();
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("cancel must resolve the transcribe task")
        .expect("transcribe task must not panic");
    let elapsed = cancelled_at.elapsed();
    let error = result.expect_err("cancelled transcribe must fail");
    assert_eq!(error.code.as_deref(), Some("cancelled"));
    assert!(
        elapsed <= Duration::from_millis(200),
        "cancel took {elapsed:?}"
    );
    assert!(
        wait_until(Duration::from_secs(1), || provider.pending() == 0).await,
        "abort must clear provider pending"
    );
    assert_eq!(provider.cancelled_calls(), 1);
    assert_eq!(client.pending_count(), 0, "client pending must be empty");
    client.close();
    stop_backend(running, &root).await;
}

#[tokio::test]
async fn status_not_blocked_by_inflight_transcribe() {
    let root = temp_root("status");
    let (running, provider) = start_scripted(&root, ScriptedMode::Hang, 2).await;
    let client = Arc::new(client_for(&root));
    client.connect().await.expect("connect");
    let cancel = CancellationToken::new();
    let transcribe_client = Arc::clone(&client);
    let transcribe_cancel = cancel.clone();
    let handle = tokio::spawn(async move {
        transcribe_client
            .transcribe_cancellable(&[9_u8; 32], "auto", None, &transcribe_cancel)
            .await
    });
    assert!(
        wait_until(Duration::from_secs(2), || provider.pending() == 1).await,
        "transcribe must reach the provider"
    );
    let status_client = Arc::clone(&client);
    let started = Instant::now();
    let status = tokio::time::timeout(Duration::from_millis(500), async move {
        status_client.status().await
    })
    .await
    .expect("status must answer while transcribe is in flight")
    .expect("status must succeed");
    let elapsed = started.elapsed();
    assert_eq!(status.provider_id, "multi-xasr");
    assert!(
        elapsed <= Duration::from_millis(500),
        "status took {elapsed:?}"
    );
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("transcribe must resolve")
        .expect("transcribe task must not panic");
    assert_eq!(
        result.expect_err("cancelled").code.as_deref(),
        Some("cancelled")
    );
    assert!(
        wait_until(Duration::from_secs(1), || provider.pending() == 0).await,
        "abort must clear provider pending"
    );
    client.close();
    stop_backend(running, &root).await;
}

#[tokio::test]
async fn falls_back_to_disconnect_when_abort_unsupported() {
    let backend = FakeOldBackend::start().await;
    let client = Arc::new(client_for(&backend.root));
    client.connect().await.expect("connect");
    let cancel = CancellationToken::new();
    let transcribe_client = Arc::clone(&client);
    let transcribe_cancel = cancel.clone();
    let handle = tokio::spawn(async move {
        transcribe_client
            .transcribe_cancellable(&[7_u8; 16], "auto", None, &transcribe_cancel)
            .await
    });
    assert!(
        wait_until(Duration::from_secs(2), || !backend.transcribe_ids().is_empty()).await,
        "transcribe must reach the fake backend"
    );
    let transcribe_id = backend.transcribe_ids()[0];
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("cancelled transcribe must resolve")
        .expect("transcribe task must not panic");
    let error = result.expect_err("cancelled transcribe must fail");
    assert_eq!(error.code.as_deref(), Some("cancelled"));
    assert_eq!(backend.abort_targets(), vec![transcribe_id]);
    assert!(
        wait_until(Duration::from_secs(1), || backend.disconnected()).await,
        "client must disconnect after protocol-error on abort"
    );
    assert_eq!(client.pending_count(), 0);
    client.close();
    backend.shutdown().await;
}
