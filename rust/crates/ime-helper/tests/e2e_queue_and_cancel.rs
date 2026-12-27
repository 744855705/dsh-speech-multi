use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ime_helper::session::{ImeSession, ImeSessionEvent, ImeSessionOptions};
use ime_helper::settings::{Environment, ImeSettings};
use speech_engine::backend::{BackendOptions, RunningBackend};
use speech_engine::catalog::visible_providers;
use speech_engine::client::EngineClient;
use speech_engine::current_host_facts;
use speech_engine::test_support::{start_backend_with_scripted, ScriptedMode, ScriptedProvider};
use speech_protocol::{default_shared_config, write_shared_config, HostFacts, SharedConfig};

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-ime-e2e-{label}-{}-{}",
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

async fn wait_until<F>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> bool,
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

async fn start_scripted(
    root: &Path,
    mode: ScriptedMode,
) -> (RunningBackend, ScriptedProvider, String) {
    let config = base_config(root);
    write_shared_config(root, &config)
        .await
        .expect("write shared config");
    let visible = visible_providers(&current_host_facts(), &config);
    let provider_id = visible
        .default_ime_provider_id
        .expect("default IME provider must exist");
    let provider = ScriptedProvider::new(&config);
    provider.set_mode(mode);
    let running = start_backend_with_scripted(
        BackendOptions {
            data_root: root.to_path_buf(),
            provider_id: provider_id.clone(),
        },
        provider.clone(),
    )
    .await
    .expect("start scripted backend")
    .expect("backend lock acquired");
    (running, provider, provider_id)
}

async fn setup_session(
    root: &Path,
    provider_id: &str,
) -> (Arc<ImeSession>, Arc<Mutex<Vec<ImeSessionEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let session = Arc::new(ImeSession::new(ImeSessionOptions {
        environment: Environment::new(),
        data_root: Some(root.to_path_buf()),
        settings: Some(ImeSettings {
            provider_id: Some(provider_id.to_string()),
            max_recording_seconds: Some(0.0),
            ..ImeSettings::default()
        }),
        on_event: Arc::new(move |event| {
            sink.lock().expect("event lock").push(event);
        }),
    }));
    session.init().await.expect("init session");
    (session, events)
}

async fn stop_backend(mut running: RunningBackend, root: &Path) {
    running.close();
    let _ = tokio::time::timeout(Duration::from_secs(4), running.wait()).await;
    let _ = std::fs::remove_dir_all(root);
}

fn commit_texts(events: &Arc<Mutex<Vec<ImeSessionEvent>>>) -> Vec<String> {
    events
        .lock()
        .expect("event lock")
        .iter()
        .filter_map(|event| match event {
            ImeSessionEvent::Commit { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn error_messages(events: &Arc<Mutex<Vec<ImeSessionEvent>>>) -> Vec<String> {
    events
        .lock()
        .expect("event lock")
        .iter()
        .filter_map(|event| match event {
            ImeSessionEvent::Error { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn audio(size: usize, fill: u8) -> Vec<u8> {
    vec![fill; size]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_two_utterances_commit_in_order() {
    let root = temp_root("two-utterances");
    let (running, provider, provider_id) = start_scripted(&root, ScriptedMode::Succeed).await;
    provider.set_delay_ms(1_000);
    let (session, events) = setup_session(&root, &provider_id).await;

    assert!(
        session.start_remote_utterance(1),
        "first remote utterance must start"
    );
    session.finish_remote_utterance(1, audio(111, 1)).await;
    assert!(
        wait_until(Duration::from_secs(3), || provider.pending() == 1).await,
        "first transcription must reach the backend"
    );
    assert!(
        commit_texts(&events).is_empty(),
        "first transcription is delayed and must not commit yet"
    );
    assert!(
        session.start_remote_utterance(2),
        "second utterance must start while the first is transcribing"
    );
    assert_eq!(session.current_state(), "recording");
    session.finish_remote_utterance(2, audio(222, 2)).await;

    let mut observed_peak_pending = 0_u32;
    let deadline = Instant::now() + Duration::from_secs(10);
    while commit_texts(&events).len() < 2 && Instant::now() < deadline {
        observed_peak_pending = observed_peak_pending.max(provider.pending());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        commit_texts(&events).len() >= 2,
        "both utterances must commit, commits={:?}, errors={:?}",
        commit_texts(&events),
        error_messages(&events)
    );
    assert_eq!(
        commit_texts(&events),
        vec![
            String::from("scripted 111 bytes"),
            String::from("scripted 222 bytes"),
        ],
        "utterances must commit in spoken order"
    );
    assert_eq!(provider.calls(), 2, "both utterances must reach the backend");
    assert_eq!(
        observed_peak_pending,
        1,
        "the backend must never see more than one concurrent IME transcription"
    );
    assert!(
        wait_until(Duration::from_secs(2), || provider.pending() == 0).await,
        "provider pending must settle to zero"
    );
    assert_eq!(provider.pending(), 0);

    session.dispose().await;
    stop_backend(running, &root).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_cancel_then_transcribe_never_queue_full() {
    let root = temp_root("cancel-queue");
    let (running, provider, provider_id) = start_scripted(&root, ScriptedMode::Hang).await;
    let (session, events) = setup_session(&root, &provider_id).await;

    assert!(
        session.start_remote_utterance(1),
        "first remote utterance must start"
    );
    session.finish_remote_utterance(1, audio(128, 3)).await;
    assert!(
        wait_until(Duration::from_secs(3), || provider.pending() == 1).await,
        "first transcription must hang in the backend"
    );

    session.cancel().await;
    assert!(
        wait_until(Duration::from_secs(2), || session.current_state() == "idle").await,
        "cancel must return the session to idle"
    );
    provider.set_mode(ScriptedMode::Succeed);

    assert!(
        session.start_remote_utterance(2),
        "second utterance must start right after cancel"
    );
    session.finish_remote_utterance(2, audio(256, 4)).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            commit_texts(&events)
                .iter()
                .any(|text| text == "scripted 256 bytes")
        })
        .await,
        "second utterance must commit, commits={:?}, errors={:?}",
        commit_texts(&events),
        error_messages(&events)
    );
    assert!(
        wait_until(Duration::from_secs(2), || provider.pending() == 0).await,
        "provider pending must return to zero"
    );
    assert_eq!(provider.pending(), 0);
    assert_eq!(
        commit_texts(&events),
        vec![String::from("scripted 256 bytes")],
        "only the second utterance may commit"
    );
    assert_eq!(provider.cancelled_calls(), 1);
    assert_eq!(provider.calls(), 2);
    let errors = error_messages(&events);
    assert!(
        errors.iter().all(|message| !message.contains("is full")),
        "queue-full error must never be emitted: {errors:?}"
    );

    session.dispose().await;
    stop_backend(running, &root).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_disconnect_three_times_then_success() {
    let root = temp_root("disconnect-three");
    let (running, provider, provider_id) = start_scripted(&root, ScriptedMode::Hang).await;
    let (session, events) = setup_session(&root, &provider_id).await;

    for attempt in 0..3_u32 {
        let client = EngineClient::new(root.clone(), provider_id.clone());
        let task = tokio::spawn(async move {
            let payload = audio(64, 5);
            let _ = client.transcribe(&payload, "auto", None).await;
        });
        assert!(
            wait_until(Duration::from_secs(3), || provider.pending() == 1).await,
            "attempt {attempt} transcription must reach the backend"
        );
        task.abort();
        let joined = task.await;
        assert!(
            joined.is_err() && joined.expect_err("aborted task").is_cancelled(),
            "attempt {attempt} client task must be dropped"
        );
        assert!(
            wait_until(Duration::from_millis(500), || provider.pending() == 0).await,
            "dropping the client must release provider pending within 500ms"
        );
    }
    assert_eq!(provider.cancelled_calls(), 3);
    assert_eq!(provider.calls(), 3);

    provider.set_mode(ScriptedMode::Succeed);
    assert!(
        session.start_remote_utterance(4),
        "fourth utterance through IME must start"
    );
    session.finish_remote_utterance(4, audio(192, 6)).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            commit_texts(&events)
                .iter()
                .any(|text| text == "scripted 192 bytes")
        })
        .await,
        "fourth utterance must commit through the IME, commits={:?}, errors={:?}",
        commit_texts(&events),
        error_messages(&events)
    );
    assert_eq!(provider.calls(), 4);
    assert!(
        wait_until(Duration::from_secs(2), || provider.pending() == 0).await,
        "provider pending must settle to zero"
    );
    assert_eq!(provider.pending(), 0);
    let errors = error_messages(&events);
    assert!(
        errors.iter().all(|message| !message.contains("is full")),
        "queue-full error must never be emitted: {errors:?}"
    );

    session.dispose().await;
    stop_backend(running, &root).await;
}
