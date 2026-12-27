use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ime_helper::session::{ImeSession, ImeSessionEvent, ImeSessionOptions};
use ime_helper::settings::{Environment, ImeSettings};
use serde_json::{json, Value};
use speech_engine::catalog::visible_providers;
use speech_engine::current_host_facts;
use speech_platform::{
    acquire_file_lock, current_platform_id, AcquireLockOptions, FileLock, IpcListener, IpcStream,
};
use speech_protocol::{default_shared_config, engine_endpoint, write_shared_config, HostFacts, SharedConfig};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-ime-cancel-{label}-{}-{}",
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

fn base_config(root: &Path) -> SharedConfig {
    let mut shared = default_shared_config(&root.to_string_lossy(), &host_facts());
    shared.gpu_enabled = false;
    shared.mimo_enabled = false;
    shared.idle_timeout_ms = 60_000;
    shared.threads = 1;
    shared.max_log_bytes = 64 * 1024;
    shared.max_pending = 2;
    shared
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
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[derive(Default)]
struct FakeBackendState {
    transcribe_ids: Mutex<Vec<u64>>,
    abort_targets: Mutex<Vec<u64>>,
}

struct FakeBackend {
    lock: FileLock,
    state: Arc<FakeBackendState>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeBackend {
    async fn start(root: &Path, provider_id: &str, answer_abort: bool) -> Self {
        let endpoint = engine_endpoint(root, provider_id, current_platform_id());
        std::fs::create_dir_all(&endpoint.run_directory).expect("run directory");
        let listener = IpcListener::bind(&endpoint.address).expect("bind fake backend");
        let lock = acquire_file_lock(
            &endpoint.lock_path,
            AcquireLockOptions {
                token: Some(String::from("fake-ime-backend")),
                ..AcquireLockOptions::default()
            },
        )
        .await
        .expect("fake backend lock");
        let state = Arc::new(FakeBackendState::default());
        let task_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let mut listener = listener;
            while let Ok(stream) = listener.accept().await {
                let state = Arc::clone(&task_state);
                tokio::spawn(async move {
                    serve_fake_backend(stream, state, answer_abort).await;
                });
            }
        });
        Self { lock, state, task }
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

    async fn shutdown(self) {
        self.task.abort();
        self.lock.release().await;
    }
}

async fn serve_fake_backend(stream: IpcStream, state: Arc<FakeBackendState>, answer_abort: bool) {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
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
            "status" => Some(json!({
                "type": "response",
                "id": id,
                "ok": true,
                "result": {
                    "providerId": "multi-xasr",
                    "preparation": { "phase": "ready" },
                    "busy": false,
                    "preparing": false
                }
            })),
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
                answer_abort.then(|| json!({"type": "response", "id": id, "ok": true}))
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
                return;
            }
            if write_half.flush().await.is_err() {
                return;
            }
        }
    }
}

async fn setup_session(
    root: &Path,
    answer_abort: bool,
) -> (Arc<ImeSession>, FakeBackend, Arc<Mutex<Vec<ImeSessionEvent>>>) {
    let shared = base_config(root);
    write_shared_config(root, &shared)
        .await
        .expect("write shared config");
    let visible = visible_providers(&current_host_facts(), &shared);
    let provider_id = visible
        .default_ime_provider_id
        .expect("default IME provider must exist");
    let backend = FakeBackend::start(root, &provider_id, answer_abort).await;
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let session = Arc::new(ImeSession::new(ImeSessionOptions {
        environment: Environment::new(),
        data_root: Some(root.to_path_buf()),
        settings: Some(ImeSettings {
            provider_id: Some(provider_id),
            max_recording_seconds: Some(0.0),
            ..ImeSettings::default()
        }),
        on_event: Arc::new(move |event| {
            sink.lock().expect("event lock").push(event);
        }),
    }));
    session.init().await.expect("init session");
    (session, backend, events)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ime_cancel_aborts_backend_request() {
    let root = temp_root("cancel");
    let (session, backend, events) = setup_session(&root, true).await;
    assert!(
        session.start_remote_utterance(1),
        "remote utterance must start"
    );
    session.finish_remote_utterance(1, vec![3_u8; 128]).await;
    assert!(
        wait_until(Duration::from_secs(3), || !backend.transcribe_ids().is_empty()).await,
        "transcription must reach the fake backend"
    );
    let transcribe_id = backend.transcribe_ids()[0];
    let started = Instant::now();
    session.cancel().await;
    let idle = wait_until(Duration::from_millis(200), || session.current_state() == "idle").await;
    let elapsed = started.elapsed();
    assert!(
        idle,
        "IME must return to idle within 200ms, state={}",
        session.current_state()
    );
    assert!(elapsed <= Duration::from_millis(200), "cancel took {elapsed:?}");
    assert!(
        wait_until(Duration::from_secs(2), || backend
            .abort_targets()
            .contains(&transcribe_id))
            .await,
        "backend must receive Abort targeting {transcribe_id}"
    );
    {
        let recorded = events.lock().expect("event lock");
        assert!(
            recorded.iter().any(|event| matches!(
                event,
                ImeSessionEvent::State { state, .. } if state == "idle"
            )),
            "cancel must emit an idle event"
        );
    }
    session.dispose().await;
    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispose_returns_within_deadline_when_backend_hangs() {
    let root = temp_root("dispose");
    let (session, backend, _events) = setup_session(&root, false).await;
    assert!(
        session.start_remote_utterance(2),
        "remote utterance must start"
    );
    session.finish_remote_utterance(2, vec![4_u8; 128]).await;
    assert!(
        wait_until(Duration::from_secs(3), || !backend.transcribe_ids().is_empty()).await,
        "transcription must reach the hanging backend"
    );
    let started = Instant::now();
    session.dispose().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed <= Duration::from_millis(3500),
        "dispose took {elapsed:?}"
    );
    assert_eq!(session.current_state(), "idle");
    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
