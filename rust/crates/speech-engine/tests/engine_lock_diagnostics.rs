use std::path::{Path, PathBuf};
use std::time::Duration;

use speech_engine::backend::{start_backend, BackendOptions};
use speech_platform::{
    current_platform_id, is_file_lock_held, read_lock_file, IpcListener, IpcStream,
};
use speech_protocol::{
    default_shared_config, engine_endpoint, write_shared_config, HostFacts, SharedConfig,
};

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-engine-lockdiag-{label}-{}-{}",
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

#[tokio::test]
async fn second_backend_lock_conflict_logs_holder_pid_and_returns_none() {
    let root = temp_root("held");
    write_shared_config(&root, &base_config(&root, 60_000))
        .await
        .expect("write config");
    let mut running = start_backend(BackendOptions {
        data_root: root.clone(),
        provider_id: String::from("multi-xasr"),
    })
    .await
    .expect("start backend")
    .expect("backend lock acquired");

    let holder_pid = std::process::id();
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

    let log_path = root.join("logs").join("engine-multi-xasr.log");
    let text = tokio::fs::read_to_string(&log_path)
        .await
        .expect("backend log");
    assert!(
        text.contains(&format!("starting backend for multi-xasr pid={holder_pid} host=")),
        "startup log must include current pid and host: {text}"
    );
    assert!(
        text.contains("lock held"),
        "held lock must be diagnosed: {text}"
    );
    assert!(
        text.contains("provider_id=multi-xasr"),
        "held lock log must name the provider: {text}"
    );
    assert!(
        text.contains(&format!("owner_pid={holder_pid}")),
        "held lock log must include the holder pid: {text}"
    );
    assert!(
        text.contains("owner_host="),
        "held lock log must include the holder host: {text}"
    );

    running.close();
    let _ = tokio::time::timeout(Duration::from_secs(4), running.wait()).await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ipc_endpoint_conflict_logs_and_releases_lock() {
    let root = temp_root("addr-in-use");
    write_shared_config(&root, &base_config(&root, 60_000))
        .await
        .expect("write config");
    let provider = "multi-xasr";
    let endpoint = engine_endpoint(&root, provider, current_platform_id());
    tokio::fs::create_dir_all(&endpoint.run_directory)
        .await
        .expect("run directory");
    // A live IPC endpoint without the engine lock simulates a stale lock file whose
    // listener is still owned by another process.
    let listener = match IpcListener::bind(&endpoint.address) {
        Ok(listener) => listener,
        Err(error) => panic!("pre-bind endpoint {}: {error}", endpoint.address),
    };
    let duplicate = start_backend(BackendOptions {
        data_root: root.clone(),
        provider_id: provider.to_string(),
    })
    .await
    .expect("start backend");
    assert!(
        duplicate.is_none(),
        "an already bound endpoint must return Ok(None)"
    );
    let text = tokio::fs::read_to_string(&endpoint.log_path)
        .await
        .expect("backend log");
    assert!(
        text.contains("endpoint already in use; exiting"),
        "endpoint contention must be diagnosed: {text}"
    );
    assert!(
        !is_file_lock_held(&endpoint.lock_path),
        "the new lock must be released after an endpoint conflict"
    );
    let read = read_lock_file(&endpoint.lock_path).await;
    assert!(
        read.owner.is_none(),
        "no lock owner may remain after an endpoint conflict"
    );
    // Keep the listener alive until the assertions above complete.
    let _ = IpcStream::connect(&endpoint.address).await;
    drop(listener);
    let _ = std::fs::remove_dir_all(&root);
}
