use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use speech_gpu::{
    cleanup_orphans_for_provider, precheck_vram, precheck_vram_for_pid, read_servers,
    read_vram_reservations, reserve_vram, update_provider_servers, VramError,
};
use speech_platform::PlatformProfile;
use speech_protocol::state_file::write_json_atomic;
use speech_protocol::ServerRecord;

#[cfg(unix)]
use speech_platform::{current_platform_id, is_file_lock_held, process_alive};
#[cfg(unix)]
use speech_protocol::engine_endpoint;
#[cfg(unix)]
use std::time::{Duration, Instant};

type TestResult = Result<(), Box<dyn std::error::Error>>;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-ledger-{label}-{}-{}",
            std::process::id(),
            speech_protocol::random_hex(4)?
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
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

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let mut child = self
            .0
            .take()
            .ok_or_else(|| std::io::Error::other("child already reaped"))?;
        child.wait()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn spawn_sleeper() -> std::io::Result<ChildGuard> {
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
    Ok(ChildGuard::new(command.spawn()?))
}

fn spawn_dead_pid() -> std::io::Result<u32> {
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
        .spawn()?;
    let pid = child.id();
    let _ = child.wait();
    Ok(pid)
}

#[cfg(unix)]
fn spawn_fake_llama_server(root: &Path) -> Result<ChildGuard, Box<dyn std::error::Error>> {
    let gpu_dir = root.join("gpu");
    std::fs::create_dir_all(&gpu_dir)?;
    let binary = gpu_dir.join("llama-server");
    let sleep = ["/bin/sleep", "/usr/bin/sleep"]
        .into_iter()
        .find(|path| Path::new(path).exists())
        .ok_or("sleep binary not found")?;
    std::os::unix::fs::symlink(sleep, &binary)?;
    let child = Command::new(&binary)
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(ChildGuard::new(child))
}

#[cfg(unix)]
#[test]
fn lock_holder_helper() -> TestResult {
    let Ok(path) = std::env::var("DSH_SPEECH_LEDGER_LOCK_PATH") else {
        return Ok(());
    };
    let ready = std::env::var("DSH_SPEECH_LEDGER_LOCK_READY")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let result: TestResult = async {
            let lock = speech_platform::acquire_file_lock(
                Path::new(&path),
                speech_platform::AcquireLockOptions::default(),
            )
            .await?;
            std::fs::write(&ready, b"ready")?;
            std::mem::forget(lock);
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
        .await;
        result
    })?;
    Ok(())
}

#[cfg(unix)]
async fn spawn_lock_holder(
    root: &Path,
    provider: &str,
) -> Result<(ChildGuard, PathBuf), Box<dyn std::error::Error>> {
    let endpoint = engine_endpoint(root, provider, current_platform_id());
    std::fs::create_dir_all(&endpoint.run_directory)?;
    let ready = root.join("lock-ready");
    let exe = std::env::current_exe()?;
    let child = Command::new(exe)
        .arg("--exact")
        .arg("lock_holder_helper")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env("DSH_SPEECH_LEDGER_LOCK_PATH", &endpoint.lock_path)
        .env("DSH_SPEECH_LEDGER_LOCK_READY", &ready)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut guard = ChildGuard::new(child);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready.exists() {
        if Instant::now() >= deadline {
            guard.kill_and_wait();
            return Err("lock holder helper did not become ready".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok((guard, endpoint.lock_path))
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_skips_live_owner_and_keeps_record() -> TestResult {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("cleanup-live-owner")?;
    let root = dir.path();
    std::fs::create_dir_all(root.join("gpu"))?;
    let provider = "multi-gpu-qwen3-06b-q8";
    let owner = spawn_sleeper()?;
    let mut fake = spawn_fake_llama_server(root)?;
    let record = ServerRecord {
        pid: fake.pid(),
        port: 18080,
        provider_id: provider.to_string(),
        owner_pid: Some(owner.pid()),
        owner_token: None,
        owner_host: Some(speech_platform::current_hostname()),
    };
    write_json_atomic(
        &root.join("gpu").join("servers.json"),
        &serde_json::json!({ "servers": [record.clone()] }),
    )
    .await?;
    let stopped = cleanup_orphans_for_provider(root, provider, &PlatformProfile::detect()).await;
    assert!(
        stopped.is_empty(),
        "live owner engine must be protected, stopped={stopped:?}"
    );
    assert!(process_alive(fake.pid()), "fake server must remain alive");
    assert_eq!(
        read_servers(root).await,
        vec![record],
        "live owner record must stay in servers.json"
    );
    let _ = PlatformProfile::detect()
        .terminate_tree(fake.pid(), 500)
        .await;
    let _ = fake.wait();
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_terminates_dead_owner_orphan_and_prunes_record() -> TestResult {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("cleanup-dead-owner")?;
    let root = dir.path();
    std::fs::create_dir_all(root.join("gpu"))?;
    let provider = "multi-gpu-qwen3-06b-q8";
    let dead_owner = spawn_dead_pid()?;
    assert!(!process_alive(dead_owner));
    let mut fake = spawn_fake_llama_server(root)?;
    let record = ServerRecord {
        pid: fake.pid(),
        port: 18081,
        provider_id: provider.to_string(),
        owner_pid: Some(dead_owner),
        owner_token: None,
        owner_host: Some(speech_platform::current_hostname()),
    };
    write_json_atomic(
        &root.join("gpu").join("servers.json"),
        &serde_json::json!({ "servers": [record] }),
    )
    .await?;
    assert!(process_alive(fake.pid()));
    let stopped = cleanup_orphans_for_provider(root, provider, &PlatformProfile::detect()).await;
    assert_eq!(stopped, vec![fake.pid()]);
    let _ = fake.wait();
    assert!(!process_alive(fake.pid()));
    assert!(
        read_servers(root).await.is_empty(),
        "orphan record must be removed"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_owner_less_record_is_protected_by_live_provider_lock() -> TestResult {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("legacy-provider-lock")?;
    let root = dir.path();
    std::fs::create_dir_all(root.join("gpu"))?;
    let provider = "multi-gpu-qwen3-06b-q8";
    let mut fake = spawn_fake_llama_server(root)?;
    let record = ServerRecord {
        pid: fake.pid(),
        port: 18084,
        provider_id: provider.to_string(),
        owner_pid: None,
        owner_token: None,
        owner_host: None,
    };
    write_json_atomic(
        &root.join("gpu").join("servers.json"),
        &serde_json::json!({ "servers": [record.clone()] }),
    )
    .await?;
    let (mut holder, lock_path) = spawn_lock_holder(root, provider).await?;
    assert!(
        is_file_lock_held(&lock_path),
        "helper must hold the provider lock"
    );
    let stopped = cleanup_orphans_for_provider(root, provider, &PlatformProfile::detect()).await;
    assert!(
        stopped.is_empty(),
        "legacy record guarded by a live provider lock must not be killed: {stopped:?}"
    );
    assert!(process_alive(fake.pid()));
    assert_eq!(read_servers(root).await, vec![record]);
    holder.kill_and_wait();
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_file_lock_held(&lock_path) {
        if Instant::now() >= deadline {
            return Err("provider lock stayed held after helper exit".into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let stopped = cleanup_orphans_for_provider(root, provider, &PlatformProfile::detect()).await;
    assert_eq!(stopped, vec![fake.pid()]);
    let _ = fake.wait();
    assert!(!process_alive(fake.pid()));
    assert!(read_servers(root).await.is_empty());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn hostname_drift_cannot_bypass_live_provider_lock_protection() -> TestResult {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("hostname-drift-provider-lock")?;
    let root = dir.path();
    std::fs::create_dir_all(root.join("gpu"))?;
    let provider = "multi-gpu-qwen3-06b-q8";
    let mut fake = spawn_fake_llama_server(root)?;
    let (mut holder, lock_path) = spawn_lock_holder(root, provider).await?;
    let record = ServerRecord {
        pid: fake.pid(),
        port: 18085,
        provider_id: provider.to_string(),
        owner_pid: Some(holder.pid()),
        owner_token: None,
        owner_host: Some(String::from("stale-hostname.local")),
    };
    write_json_atomic(
        &root.join("gpu").join("servers.json"),
        &serde_json::json!({ "servers": [record.clone()] }),
    )
    .await?;
    let stopped = cleanup_orphans_for_provider(root, provider, &PlatformProfile::detect()).await;
    assert!(
        stopped.is_empty(),
        "hostname drift must not bypass a live provider OS lock: {stopped:?}"
    );
    assert!(process_alive(fake.pid()));
    assert_eq!(read_servers(root).await, vec![record]);
    holder.kill_and_wait();
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_file_lock_held(&lock_path) {
        if Instant::now() >= deadline {
            return Err("provider lock stayed held after helper exit".into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let stopped = cleanup_orphans_for_provider(root, provider, &PlatformProfile::detect()).await;
    assert_eq!(stopped, vec![fake.pid()]);
    let _ = fake.wait();
    assert!(read_servers(root).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn precheck_and_reserve_agree_across_same_provider_pids() -> TestResult {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("vram-cross-pid")?;
    let root = dir.path();
    let provider = "multi-gpu-qwen3-06b-q8";
    let other = spawn_sleeper()?;
    let ledger = serde_json::json!({
        "version": 1,
        "entries": [{
            "id": "vram-other",
            "providerId": provider,
            "bytes": 600,
            "pid": other.pid(),
            "startedAt": 1,
            "instanceId": "instance-other"
        }]
    });
    write_json_atomic(&root.join("gpu").join("vram-ledger.json"), &ledger).await?;
    let precheck = precheck_vram_for_pid(root, provider, Some(std::process::id()), 500, 1000).await;
    assert!(
        !precheck.fits,
        "another live pid of the same provider must count"
    );
    assert_eq!(precheck.available_bytes, 400);
    assert!(precheck
        .holders
        .iter()
        .any(|holder| holder.pid == other.pid()));
    let shared = precheck_vram(root, provider, 500, 1000).await;
    assert!(
        shared.fits,
        "selection precheck without a pid keeps same-provider sharing"
    );
    assert!(shared.holders.is_empty());
    match reserve_vram(root, provider, 500, 1000, "instance-self").await {
        Err(VramError::Insufficient(insufficient)) => {
            assert_eq!(insufficient.needed_bytes, 500);
            assert_eq!(insufficient.available_bytes, 400);
            assert!(insufficient
                .holders
                .iter()
                .any(|holder| holder.pid == other.pid()));
        }
        other => return Err(format!("expected insufficient VRAM, got {other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn dead_pid_vram_reservations_are_pruned() -> TestResult {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("vram-dead-prune")?;
    let root = dir.path();
    let provider = "multi-gpu-qwen3-06b-q8";
    let dead = spawn_dead_pid()?;
    let ledger = serde_json::json!({
        "version": 1,
        "entries": [{
            "id": "vram-dead",
            "providerId": provider,
            "bytes": 900,
            "pid": dead,
            "startedAt": 1,
            "instanceId": "instance-dead"
        }]
    });
    write_json_atomic(&root.join("gpu").join("vram-ledger.json"), &ledger).await?;
    assert!(read_vram_reservations(root).await.is_empty());
    let precheck = precheck_vram_for_pid(root, provider, Some(std::process::id()), 900, 1000).await;
    assert!(precheck.fits, "dead pid reservations must be pruned");
    assert!(precheck.holders.is_empty());
    let reservation = reserve_vram(root, provider, 900, 1000, "instance-self").await?;
    assert!(!reservation.reused);
    let entries = read_vram_reservations(root).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].pid, std::process::id());
    assert!(entries.iter().all(|entry| entry.pid != dead));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn update_provider_servers_preserves_live_owner_and_replaces_stale() -> TestResult {
    let _serial = SERIAL.lock().await;
    let dir = TempDir::new("servers-update")?;
    let root = dir.path();
    std::fs::create_dir_all(root.join("gpu"))?;
    let provider = "multi-gpu-qwen3-06b-q8";
    let owner = spawn_sleeper()?;
    let dead_owner = spawn_dead_pid()?;
    let live_other = ServerRecord {
        pid: 11111,
        port: 18090,
        provider_id: provider.to_string(),
        owner_pid: Some(owner.pid()),
        owner_token: None,
        owner_host: Some(speech_platform::current_hostname()),
    };
    let stale_self = ServerRecord {
        pid: 22222,
        port: 18091,
        provider_id: provider.to_string(),
        owner_pid: Some(std::process::id()),
        owner_token: None,
        owner_host: Some(speech_platform::current_hostname()),
    };
    let stale_dead = ServerRecord {
        pid: 33333,
        port: 18092,
        provider_id: format!("{provider}-warmup"),
        owner_pid: Some(dead_owner),
        owner_token: None,
        owner_host: Some(speech_platform::current_hostname()),
    };
    write_json_atomic(
        &root.join("gpu").join("servers.json"),
        &serde_json::json!({
            "servers": [live_other.clone(), stale_self.clone(), stale_dead.clone()]
        }),
    )
    .await?;
    let fresh = ServerRecord {
        pid: 44444,
        port: 18093,
        provider_id: provider.to_string(),
        owner_pid: Some(std::process::id()),
        owner_token: None,
        owner_host: Some(speech_platform::current_hostname()),
    };
    update_provider_servers(root, provider, std::slice::from_ref(&fresh)).await?;
    let records = read_servers(root).await;
    assert!(
        records.contains(&live_other),
        "live foreign owner record must be preserved: {records:?}"
    );
    assert!(records.contains(&fresh), "new record must be written");
    assert!(!records.contains(&stale_self));
    assert!(!records.contains(&stale_dead));
    assert_eq!(records.len(), 2);
    Ok(())
}
