//! End-to-end regression coverage across the shared engine, OS locks, orphan cleanup and VRAM ledger.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use speech_engine::backend::{start_backend, BackendOptions, RunningBackend};
use speech_engine::client::{EngineClient, EngineClientOptions};
use speech_engine::gpu_ledger::{precheck_vram, read_vram_reservations, reserve_vram, VramError};
use speech_engine::test_support::{start_backend_with_scripted, ScriptedMode, ScriptedProvider};
use speech_gpu::{cleanup_orphans_for_provider, precheck_vram_for_pid};
use speech_platform::{
    current_hostname, current_platform_id, is_file_lock_held, process_alive, read_lock_file,
    PlatformProfile,
};
use speech_protocol::state_file::write_json_atomic;
use speech_protocol::{
    default_shared_config, engine_endpoint, write_shared_config, EngineClientRole, HostFacts,
    ServerRecord, SharedConfig,
};

const PROVIDER: &str = "multi-xasr";
const GPU_PROVIDER: &str = "multi-gpu-qwen3-06b-q8";
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

async fn bounded<F>(label: &str, future: F) -> F::Output
where
    F: std::future::Future,
{
    match tokio::time::timeout(TEST_TIMEOUT, future).await {
        Ok(value) => value,
        Err(_) => panic!("{label} exceeded {TEST_TIMEOUT:?}"),
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("dsh-t05-{label}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp root");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct BackendGuard(Option<RunningBackend>);

impl BackendGuard {
    fn new(running: RunningBackend) -> Self {
        Self(Some(running))
    }

    async fn shutdown(mut self, root: &Path) {
        if let Some(mut running) = self.0.take() {
            running.close();
            let stopped = tokio::time::timeout(Duration::from_secs(4), running.wait()).await;
            assert!(stopped.is_ok(), "backend must stop within 4 seconds");
        }
        let endpoint = engine_endpoint(root, PROVIDER, current_platform_id());
        assert!(
            !is_file_lock_held(&endpoint.lock_path),
            "backend OS lock must be released after shutdown"
        );
    }
}

impl Drop for BackendGuard {
    fn drop(&mut self) {
        if let Some(running) = self.0.take() {
            running.close();
        }
    }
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
    shared
}

async fn start_scripted(root: &Path, mode: ScriptedMode) -> BackendGuard {
    let config = base_config(root);
    write_shared_config(root, &config)
        .await
        .expect("write shared config");
    let provider = ScriptedProvider::new(&config);
    provider.set_mode(mode);
    let running = start_backend_with_scripted(
        BackendOptions {
            data_root: root.to_path_buf(),
            provider_id: String::from(PROVIDER),
        },
        provider,
    )
    .await
    .expect("start backend")
    .expect("backend must own the provider lock");
    BackendGuard::new(running)
}

fn client_for(root: &Path, role: EngineClientRole, client_id: &str) -> EngineClient {
    EngineClient::with_options(EngineClientOptions {
        data_root: root.to_path_buf(),
        provider_id: String::from(PROVIDER),
        role: Some(role),
        client_id: Some(client_id.to_string()),
        binary_path: None,
        start_timeout_ms: Some(3_000),
        platform: None,
    })
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn pid(&self) -> u32 {
        self.0.as_ref().map_or(0, Child::id)
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn spawn_sleeper() -> ChildGuard {
    let mut command;
    #[cfg(unix)]
    {
        command = Command::new("sh");
        command.arg("-c").arg("exec sleep 60");
    }
    #[cfg(windows)]
    {
        command = Command::new("cmd");
        command.args(["/C", "ping", "-n", "60", "127.0.0.1"]);
    }
    #[cfg(not(any(unix, windows)))]
    {
        command = Command::new("sleep");
        command.arg("60");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ChildGuard::new(command.spawn().expect("spawn sleeper"))
}

fn spawn_dead_pid() -> u32 {
    let mut command;
    #[cfg(unix)]
    {
        command = Command::new("sh");
        command.arg("-c").arg("exit 0");
    }
    #[cfg(windows)]
    {
        command = Command::new("cmd");
        command.args(["/C", "exit", "0"]);
    }
    #[cfg(not(any(unix, windows)))]
    {
        command = Command::new("true");
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dead pid helper");
    let pid = child.id();
    let _ = child.wait();
    pid
}

fn spawn_fake_llama_server(root: &Path) -> ChildGuard {
    let gpu_dir = root.join("gpu");
    std::fs::create_dir_all(&gpu_dir).expect("gpu dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let binary = gpu_dir.join("llama-server");
        std::fs::write(&binary, "#!/bin/sh\nsleep 60\n").expect("write fake server");
        let mut permissions = std::fs::metadata(&binary)
            .expect("fake server metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&binary, permissions).expect("chmod fake server");
        let child = Command::new("./llama-server")
            .args(["--mmproj", "fixture", "--no-webui"])
            .current_dir(&gpu_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fake llama-server");
        return ChildGuard::new(child);
    }
    #[cfg(windows)]
    {
        let system_root =
            std::env::var("SystemRoot").unwrap_or_else(|_| String::from("C:\\Windows"));
        let source = Path::new(&system_root).join("System32").join("PING.EXE");
        let binary = gpu_dir.join("llama-server.exe");
        std::fs::copy(&source, &binary).expect("copy ping as fake server");
        let child = Command::new(&binary)
            .args(["-n", "60", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fake llama-server");
        return ChildGuard::new(child);
    }
    #[cfg(not(any(unix, windows)))]
    {
        panic!("fake llama-server is unsupported on this platform")
    }
}

#[tokio::test]
async fn multi_client_shares_single_backend_and_survives_first_client_close() {
    bounded("multi-client shared backend", async {
        let dir = TempDir::new("shared");
        let root = dir.path();
        let guard = start_scripted(root, ScriptedMode::Succeed).await;
        let endpoint = engine_endpoint(root, PROVIDER, current_platform_id());
        let owner = read_lock_file(&endpoint.lock_path)
            .await
            .owner
            .expect("backend lock owner");
        assert_eq!(owner.pid, std::process::id());

        let first = client_for(root, EngineClientRole::Plugin, "test:plugin");
        let second = client_for(root, EngineClientRole::Ime, "test:ime");
        assert_eq!(
            first.status().await.expect("first status").provider_id,
            PROVIDER
        );
        assert_eq!(
            second.status().await.expect("second status").provider_id,
            PROVIDER
        );
        assert_eq!(
            first
                .transcribe(&[1, 2, 3, 4], "auto", None)
                .await
                .expect("first transcribe")
                .text,
            "scripted 4 bytes"
        );
        assert_eq!(
            second
                .transcribe(&[5, 6], "auto", None)
                .await
                .expect("second transcribe")
                .text,
            "scripted 2 bytes"
        );

        let duplicate = start_backend(BackendOptions {
            data_root: root.to_path_buf(),
            provider_id: String::from(PROVIDER),
        })
        .await
        .expect("second backend start");
        assert!(
            duplicate.is_none(),
            "a second backend must not start while the first is alive"
        );
        assert_eq!(
            read_lock_file(&endpoint.lock_path)
                .await
                .owner
                .expect("owner after second client")
                .pid,
            owner.pid,
            "both clients must share the original backend"
        );

        first.close();
        assert_eq!(
            second
                .status()
                .await
                .expect("status after first close")
                .provider_id,
            PROVIDER
        );
        assert_eq!(
            second
                .transcribe(&[9], "auto", None)
                .await
                .expect("transcribe after first close")
                .text,
            "scripted 1 bytes"
        );
        assert!(
            is_file_lock_held(&endpoint.lock_path),
            "shared backend lock must stay held after the first client closes"
        );

        second.shutdown().await.expect("shutdown shared backend");
        guard.shutdown(root).await;
    })
    .await;
}

#[tokio::test]
async fn os_lock_prevents_second_backend_and_writes_diagnostic_log() {
    bounded("os lock diagnostic", async {
        let dir = TempDir::new("oslock");
        let root = dir.path();
        let guard = start_scripted(root, ScriptedMode::Succeed).await;
        let endpoint = engine_endpoint(root, PROVIDER, current_platform_id());
        let owner = read_lock_file(&endpoint.lock_path)
            .await
            .owner
            .expect("backend lock owner");
        assert!(
            is_file_lock_held(&endpoint.lock_path),
            "backend must hold the OS lock"
        );

        let mut drifted = owner.clone();
        drifted.host = String::from("stale-drifted-host.invalid");
        let text = serde_json::to_string(&drifted).expect("serialize drifted lock");
        tokio::fs::write(&endpoint.lock_path, text)
            .await
            .expect("write drifted lock metadata");

        let duplicate = start_backend(BackendOptions {
            data_root: root.to_path_buf(),
            provider_id: String::from(PROVIDER),
        })
        .await
        .expect("second start");
        assert!(
            duplicate.is_none(),
            "a live OS lock must not be preempted by a drifted host field"
        );
        assert!(
            is_file_lock_held(&endpoint.lock_path),
            "OS lock must remain held after the rejected second start"
        );
        let read = read_lock_file(&endpoint.lock_path).await;
        let current = read.owner.expect("lock owner stays recorded");
        assert_eq!(current.pid, owner.pid);
        assert_eq!(current.host, "stale-drifted-host.invalid");

        let log = tokio::fs::read_to_string(&endpoint.log_path)
            .await
            .expect("backend log");
        assert!(log.contains(&format!(
            "starting backend for {PROVIDER} pid={}",
            std::process::id()
        )));
        assert!(
            log.contains("lock held"),
            "lock conflict must be diagnosed: {log}"
        );
        assert!(
            log.contains(&format!("provider_id={PROVIDER}")),
            "log must name the provider: {log}"
        );
        assert!(
            log.contains(&format!("owner_pid={}", owner.pid)),
            "log must name the owner pid: {log}"
        );
        assert!(
            log.contains("owner_host=stale-drifted-host.invalid"),
            "log must name the owner host: {log}"
        );

        guard.shutdown(root).await;
    })
    .await;
}

#[tokio::test]
async fn stale_dead_pid_lock_is_reclaimed_automatically() {
    bounded("stale dead pid lock", async {
        let dir = TempDir::new("reclaim");
        let root = dir.path();
        let endpoint = engine_endpoint(root, PROVIDER, current_platform_id());
        tokio::fs::create_dir_all(&endpoint.run_directory)
            .await
            .expect("run directory");
        let dead = spawn_dead_pid();
        assert!(!process_alive(dead), "helper pid must be dead");
        write_json_atomic(
            &endpoint.lock_path,
            &json!({
                "pid": dead,
                "host": current_hostname(),
                "startedAt": 1,
                "token": "stale-dead-token",
                "purpose": format!("speech-engine:{PROVIDER}"),
            }),
        )
        .await
        .expect("write stale lock");

        let guard = start_scripted(root, ScriptedMode::Succeed).await;
        let owner = read_lock_file(&endpoint.lock_path)
            .await
            .owner
            .expect("reclaimed lock owner");
        assert_eq!(owner.pid, std::process::id());
        assert_ne!(owner.token, "stale-dead-token");
        assert_eq!(owner.host, current_hostname());
        assert!(
            is_file_lock_held(&endpoint.lock_path),
            "new owner must hold the OS lock"
        );

        let log = tokio::fs::read_to_string(&endpoint.log_path)
            .await
            .expect("backend log");
        assert!(log.contains(&format!(
            "starting backend for {PROVIDER} pid={}",
            std::process::id()
        )));

        guard.shutdown(root).await;
        let read = read_lock_file(&endpoint.lock_path).await;
        assert!(
            read.missing || read.owner.is_none(),
            "released lock must be removed"
        );
    })
    .await;
}

#[tokio::test]
async fn orphan_cleanup_preserves_live_owner_server_and_reaps_dead_owner() {
    bounded("orphan cleanup", async {
        let dir = TempDir::new("orphans");
        let root = dir.path();
        std::fs::create_dir_all(root.join("gpu")).expect("gpu dir");
        let live_owner = spawn_sleeper();
        let dead_owner = spawn_dead_pid();
        assert!(process_alive(live_owner.pid()));
        assert!(!process_alive(dead_owner));
        let mut live_server = spawn_fake_llama_server(root);
        let mut dead_server = spawn_fake_llama_server(root);
        let live_record = ServerRecord {
            pid: live_server.pid(),
            port: 18080,
            provider_id: String::from(GPU_PROVIDER),
            owner_pid: Some(live_owner.pid()),
            owner_token: None,
            owner_host: Some(current_hostname()),
        };
        let dead_record = ServerRecord {
            pid: dead_server.pid(),
            port: 18081,
            provider_id: String::from(GPU_PROVIDER),
            owner_pid: Some(dead_owner),
            owner_token: None,
            owner_host: Some(current_hostname()),
        };
        write_json_atomic(
            &root.join("gpu").join("servers.json"),
            &json!({ "servers": [live_record.clone(), dead_record] }),
        )
        .await
        .expect("write servers ledger");

        let stopped =
            cleanup_orphans_for_provider(root, GPU_PROVIDER, &PlatformProfile::detect()).await;
        assert_eq!(
            stopped,
            vec![dead_server.pid()],
            "only the dead-owner orphan may be stopped"
        );
        assert!(
            process_alive(live_server.pid()),
            "live owner's server must survive"
        );
        assert!(
            !process_alive(dead_server.pid()),
            "dead owner's server must be reaped"
        );
        dead_server.wait();
        assert_eq!(
            speech_gpu::read_servers(root).await,
            vec![live_record],
            "live owner record must remain and the dead record must be pruned"
        );

        let _ = PlatformProfile::detect()
            .terminate_tree(live_server.pid(), 2_000)
            .await;
        live_server.wait();
    })
    .await;
}

#[tokio::test]
async fn cross_pid_vram_precheck_and_dead_pid_pruning_are_consistent() {
    bounded("cross pid vram", async {
        let dir = TempDir::new("vram");
        let root = dir.path();
        std::fs::create_dir_all(root.join("gpu")).expect("gpu dir");
        let mut live_other = spawn_sleeper();
        let dead_other = spawn_dead_pid();
        assert!(process_alive(live_other.pid()));
        assert!(!process_alive(dead_other));
        let ledger = json!({
            "version": 1,
            "entries": [
                {
                    "id": "vram-live-other",
                    "providerId": GPU_PROVIDER,
                    "bytes": 600,
                    "pid": live_other.pid(),
                    "startedAt": 1,
                    "instanceId": "instance-other"
                },
                {
                    "id": "vram-dead-other",
                    "providerId": GPU_PROVIDER,
                    "bytes": 900,
                    "pid": dead_other,
                    "startedAt": 1,
                    "instanceId": "instance-dead"
                }
            ]
        });
        write_json_atomic(&root.join("gpu").join("vram-ledger.json"), &ledger)
            .await
            .expect("write vram ledger");

        let live_entries = read_vram_reservations(root).await;
        assert_eq!(
            live_entries.len(),
            1,
            "dead pid entries must be pruned from the live view"
        );
        assert_eq!(live_entries[0].pid, live_other.pid());

        let self_pid = std::process::id();
        let precheck = precheck_vram_for_pid(root, GPU_PROVIDER, Some(self_pid), 500, 1000).await;
        assert!(
            !precheck.fits,
            "a same-provider live pid must count against the caller"
        );
        assert_eq!(precheck.needed_bytes, 500);
        assert_eq!(precheck.available_bytes, 400);
        assert_eq!(precheck.holders.len(), 1);
        assert_eq!(precheck.holders[0].pid, live_other.pid());
        assert!(precheck
            .holders
            .iter()
            .all(|holder| holder.pid != dead_other));

        let shared = precheck_vram(root, GPU_PROVIDER, 500, 1000).await;
        assert!(
            shared.fits,
            "selection precheck keeps same-provider sharing without a pid"
        );
        assert!(shared.holders.is_empty());

        match reserve_vram(root, GPU_PROVIDER, 500, 1000, "instance-self").await {
            Err(VramError::Insufficient(insufficient)) => {
                assert_eq!(insufficient.provider_id, GPU_PROVIDER);
                assert_eq!(insufficient.needed_bytes, 500);
                assert_eq!(insufficient.available_bytes, 400);
                assert_eq!(insufficient.holders.len(), 1);
                assert_eq!(insufficient.holders[0].pid, live_other.pid());
            }
            other => panic!("reserve against a live same-provider pid must fail: {other:?}"),
        }

        live_other.kill_and_wait();
        let reservation = reserve_vram(root, GPU_PROVIDER, 900, 1000, "instance-self")
            .await
            .expect("dead pid reservations must be pruned so the reservation fits");
        assert!(!reservation.reused);
        assert_eq!(reservation.entry.pid, self_pid);
        assert_eq!(reservation.entry.provider_id, GPU_PROVIDER);
        assert_eq!(reservation.entry.bytes, 900);
        assert_eq!(
            reservation.entry.instance_id.as_deref(),
            Some("instance-self")
        );

        let reservations = read_vram_reservations(root).await;
        assert_eq!(reservations.len(), 1);
        assert_eq!(reservations[0].id, reservation.entry.id);
        assert_eq!(reservations[0].pid, self_pid);
        let raw = tokio::fs::read_to_string(root.join("gpu").join("vram-ledger.json"))
            .await
            .expect("raw vram ledger");
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("ledger json");
        let entries = parsed
            .get("entries")
            .and_then(serde_json::Value::as_array)
            .expect("entries");
        assert_eq!(
            entries.len(),
            1,
            "dead pid entries must be removed when the ledger is rewritten"
        );
        assert_eq!(
            entries[0].get("pid").and_then(serde_json::Value::as_u64),
            Some(u64::from(self_pid))
        );
        assert!(entries.iter().all(|entry| {
            entry.get("pid").and_then(serde_json::Value::as_u64) != Some(u64::from(dead_other))
        }));
    })
    .await;
}
