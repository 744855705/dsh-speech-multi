use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use speech_engine::backend::{start_backend, BackendOptions};
use speech_engine::client::{EngineClient, EngineClientOptions};
use speech_engine::selection::{release_selection, set_selection};
use speech_protocol::{
    default_shared_config, write_shared_config, EngineClientRole, HostFacts, SharedConfig,
};

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-engine-life-{label}-{}-{}",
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

fn base_config(root: &Path, idle_timeout_ms: u64) -> SharedConfig {
    let mut shared = default_shared_config(&root.to_string_lossy(), &host_facts());
    shared.gpu_enabled = false;
    shared.mimo_enabled = false;
    shared.idle_timeout_ms = idle_timeout_ms;
    shared.threads = 1;
    shared.max_log_bytes = 64 * 1024;
    shared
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

#[tokio::test]
async fn backend_handshake_status_and_idle_exit_with_open_connection() {
    let root = temp_root("idle");
    write_shared_config(&root, &base_config(&root, 600))
        .await
        .expect("write config");
    let mut running = start_backend(BackendOptions {
        data_root: root.clone(),
        provider_id: String::from("multi-xasr"),
    })
    .await
    .expect("start backend")
    .expect("backend lock acquired");
    let duplicate = start_backend(BackendOptions {
        data_root: root.clone(),
        provider_id: String::from("multi-xasr"),
    })
    .await
    .expect("second start");
    assert!(
        duplicate.is_none(),
        "single-instance lock must reject a second backend"
    );

    let mut client = client_for(&root);
    client.connect().await.expect("connect");
    let status = client.status().await.expect("status");
    assert_eq!(status.provider_id, "multi-xasr");
    assert!(!status.busy);
    assert!(!status.preparing);
    let event = client.last_event().expect("state event after subscribe");
    assert!(matches!(event, speech_protocol::EngineEvent::Event { event, .. } if event == "state"));

    // A long-lived client connection must not block the idle exit.
    let started = Instant::now();
    let wait = tokio::time::timeout(Duration::from_secs(4), running.wait()).await;
    assert!(
        wait.is_ok(),
        "backend must idle-exit while a client stays connected"
    );
    assert!(started.elapsed() >= Duration::from_millis(400));
    client.close();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn selection_holder_blocks_idle_exit_until_released() {
    let root = temp_root("held");
    write_shared_config(&root, &base_config(&root, 250))
        .await
        .expect("write config");
    set_selection(&root, "holder:1", "plugin", "multi-xasr", 0)
        .await
        .expect("set selection");
    let mut running = start_backend(BackendOptions {
        data_root: root.clone(),
        provider_id: String::from("multi-xasr"),
    })
    .await
    .expect("start backend")
    .expect("lock");
    let wait = tokio::time::timeout(Duration::from_millis(700), running.wait()).await;
    assert!(wait.is_err(), "held provider must not idle-exit");
    release_selection(&root, "holder:1").await.expect("release");
    let wait = tokio::time::timeout(Duration::from_secs(3), running.wait()).await;
    assert!(wait.is_ok(), "provider must idle-exit once released");
    let _ = std::fs::remove_dir_all(&root);
}

async fn wait_for_log(path: &Path, needle: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if let Ok(text) = tokio::fs::read_to_string(path).await {
            if text.contains(needle) {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn config_json_hot_reload_and_idle_provider_restart() {
    let root = temp_root("reload");
    write_shared_config(&root, &base_config(&root, 60_000))
        .await
        .expect("initial config");
    let mut running = start_backend(BackendOptions {
        data_root: root.clone(),
        provider_id: String::from("multi-xasr"),
    })
    .await
    .expect("start backend")
    .expect("lock");
    let log_path = root.join("logs").join("engine-multi-xasr.log");
    let mut client = client_for(&root);
    client.connect().await.expect("connect");
    let _ = client.status().await.expect("status");

    // Hot field change: no provider restart, reload is logged.
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut hot = base_config(&root, 60_000);
    hot.max_response_bytes = 512 * 1024;
    write_shared_config(&root, &hot).await.expect("hot config");
    assert!(
        wait_for_log(&log_path, "reloaded shared configuration").await,
        "hot reload must be observed in the backend log"
    );
    let text = tokio::fs::read_to_string(&log_path).await.expect("log");
    assert!(!text.contains("reloaded provider after configuration change"));

    // Underlying provider parameter change: restart provider when idle.
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut underlying = base_config(&root, 60_000);
    underlying.threads = 2;
    write_shared_config(&root, &underlying)
        .await
        .expect("underlying config");
    assert!(
        wait_for_log(&log_path, "reloaded provider after configuration change").await,
        "provider rebuild must be observed in the backend log"
    );
    let status = client.status().await.expect("status after restart");
    assert_eq!(status.provider_id, "multi-xasr");
    client.shutdown().await.expect("shutdown");
    let wait = tokio::time::timeout(Duration::from_secs(4), running.wait()).await;
    assert!(wait.is_ok(), "shutdown request must close the backend");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn invalid_config_on_reload_keeps_previous_state() {
    let root = temp_root("badconfig");
    write_shared_config(&root, &base_config(&root, 60_000))
        .await
        .expect("initial config");
    let mut running = start_backend(BackendOptions {
        data_root: root.clone(),
        provider_id: String::from("multi-xasr"),
    })
    .await
    .expect("start backend")
    .expect("lock");
    let log_path = root.join("logs").join("engine-multi-xasr.log");
    let mut client = client_for(&root);
    client.connect().await.expect("connect");
    let _ = client.status().await.expect("status");
    std::fs::write(root.join("config.json"), b"{ broken json").expect("write broken config");
    assert!(
        wait_for_log(&log_path, "could not reload shared configuration").await,
        "broken reload must be reported without crashing the backend"
    );
    let status = client.status().await.expect("status still works");
    assert_eq!(status.provider_id, "multi-xasr");
    client.shutdown().await.expect("shutdown");
    let _ = tokio::time::timeout(Duration::from_secs(4), running.wait()).await;
    let _ = std::fs::remove_dir_all(&root);
}
