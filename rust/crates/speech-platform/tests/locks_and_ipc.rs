use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use speech_platform::{
    acquire_file_lock, acquire_prepare_lock, check_prepare_lock_name, clear_prepare_lock,
    current_hostname, is_file_lock_held, list_prepare_locks, prepare_lock_directory,
    prepare_lock_path, read_lock_file, reclaim_stale_lock, AcquireLockOptions, IpcListener,
    IpcStream, LockError, PrepareLockError, PrepareLockOptions, StalePolicy,
};
use speech_protocol::{CancellationToken, PrepareLockRecord};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-lock-{label}-{}-{}",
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

fn owner(pid: u32) -> PrepareLockRecord {
    PrepareLockRecord {
        pid,
        host: current_hostname(),
        started_at: 1,
        token: String::from("stale-token"),
        command: None,
        purpose: Some(String::from("old")),
        extra: BTreeMap::new(),
    }
}

fn write_lock(path: &Path, value: &PrepareLockRecord) -> TestResult {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string(value)?)?;
    Ok(())
}

fn sidecar_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".oslock");
    PathBuf::from(name)
}

#[tokio::test]
async fn acquire_records_owner_and_blocks_second_acquire() -> TestResult {
    let dir = TempDir::new("basic")?;
    let path = dir.path().join("resource.lock");
    let fields = BTreeMap::from([(String::from("provider"), json!("multi-xasr"))]);
    let options = AcquireLockOptions {
        purpose: Some(String::from("unit-test")),
        fields,
        ..AcquireLockOptions::default()
    };
    let lock = acquire_file_lock(&path, options).await?;
    assert_eq!(lock.owner().pid, std::process::id());
    assert_eq!(lock.owner().purpose.as_deref(), Some("unit-test"));
    assert_eq!(
        lock.owner().extra.get("provider"),
        Some(&json!("multi-xasr"))
    );
    assert_eq!(lock.owner().host, current_hostname());
    assert!(!lock.owner().token.is_empty());
    let read = read_lock_file(&path).await;
    assert!(!read.missing && !read.invalid);
    assert_eq!(
        read.owner.as_ref().map(|item| item.token.as_str()),
        Some(lock.owner().token.as_str())
    );
    let second = acquire_file_lock(&path, AcquireLockOptions::default()).await;
    match second {
        Err(LockError::Held(error)) => {
            assert!(!error.stale);
            assert!(error.message.contains("is held by pid"));
            assert_eq!(
                error.owner.as_ref().map(|item| item.pid),
                Some(std::process::id())
            );
        }
        other => return Err(format!("expected held error, got {other:?}").into()),
    }
    lock.release().await;
    assert!(!path.exists());
    let reacquired = acquire_file_lock(
        &path,
        AcquireLockOptions {
            token: Some(String::from("tok-2")),
            ..AcquireLockOptions::default()
        },
    )
    .await?;
    assert_eq!(reacquired.owner().token, "tok-2");
    let replaced = PrepareLockRecord {
        token: String::from("other-token"),
        ..reacquired.owner().clone()
    };
    std::fs::write(&path, serde_json::to_string(&replaced)?)?;
    reacquired.release().await;
    let read = read_lock_file(&path).await;
    assert_eq!(
        read.owner.as_ref().map(|item| item.token.as_str()),
        Some("other-token")
    );
    Ok(())
}

#[tokio::test]
async fn stale_locks_are_reclaimed_or_reported() -> TestResult {
    let dir = TempDir::new("stale")?;
    let path = dir.path().join("stale.lock");
    let dead = owner(2_000_000_000);
    write_lock(&path, &dead)?;
    let reported = acquire_file_lock(
        &path,
        AcquireLockOptions {
            stale: StalePolicy::Error,
            ..AcquireLockOptions::default()
        },
    )
    .await;
    match reported {
        Err(LockError::Held(error)) => {
            assert!(error.stale);
            assert!(error.message.contains("is stale (owner pid"));
        }
        other => return Err(format!("expected stale error, got {other:?}").into()),
    }
    assert!(path.exists());
    let lock = acquire_file_lock(&path, AcquireLockOptions::default()).await?;
    assert_eq!(lock.owner().pid, std::process::id());
    assert_ne!(lock.owner().token, "stale-token");
    lock.release().await;

    let foreign = PrepareLockRecord {
        host: String::from("some-other-host"),
        ..owner(std::process::id())
    };
    write_lock(&path, &foreign)?;
    let lock = acquire_file_lock(&path, AcquireLockOptions::default()).await?;
    assert_eq!(lock.owner().host, current_hostname());
    lock.release().await;

    write_lock(&path, &dead)?;
    assert!(!reclaim_stale_lock(&path, "wrong-token").await?);
    assert!(path.exists());
    assert!(reclaim_stale_lock(&path, "stale-token").await?);
    assert!(!path.exists());

    std::fs::write(&path, "{broken")?;
    let started = Instant::now();
    let reported = acquire_file_lock(
        &path,
        AcquireLockOptions {
            stale: StalePolicy::Error,
            poll_ms: Some(5),
            ..AcquireLockOptions::default()
        },
    )
    .await;
    assert!(started.elapsed() >= Duration::from_millis(900));
    match reported {
        Err(LockError::Held(error)) => {
            assert!(error.stale);
            assert!(error.message.contains("unreadable or incomplete"));
        }
        other => return Err(format!("expected unreadable error, got {other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn pid_reuse_is_detected_by_command_marker() -> TestResult {
    let dir = TempDir::new("reuse")?;
    let path = dir.path().join("reuse.lock");
    let marker = speech_platform::current_command_marker().ok_or("missing command marker")?;
    let reused = PrepareLockRecord {
        pid: std::process::id(),
        host: current_hostname(),
        started_at: 1,
        token: String::from("reused"),
        command: Some(String::from("not-the-current-process-marker")),
        purpose: None,
        extra: BTreeMap::new(),
    };
    write_lock(&path, &reused)?;
    let lock = acquire_file_lock(&path, AcquireLockOptions::default()).await?;
    assert_ne!(lock.owner().token, "reused");
    assert_eq!(lock.owner().command.as_deref(), Some(marker.as_str()));
    let held = acquire_file_lock(&path, AcquireLockOptions::default()).await;
    match held {
        Err(LockError::Held(error)) => assert!(!error.stale),
        other => return Err(format!("expected live lock error, got {other:?}").into()),
    }
    lock.release().await;
    Ok(())
}

#[tokio::test]
async fn waiting_cancellation_and_waiter_reporting() -> TestResult {
    let dir = TempDir::new("wait")?;
    let path = dir.path().join("wait.lock");
    let first = acquire_file_lock(&path, AcquireLockOptions::default()).await?;
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen);
    let options = AcquireLockOptions {
        wait_ms: Some(60),
        poll_ms: Some(10),
        on_wait: Some(Arc::new(move |_| {
            seen_clone.fetch_add(1, Ordering::Relaxed);
        })),
        ..AcquireLockOptions::default()
    };
    let started = Instant::now();
    let result = acquire_file_lock(&path, options).await;
    match result {
        Err(LockError::Held(error)) => assert!(!error.stale),
        other => return Err(format!("expected held error, got {other:?}").into()),
    }
    assert!(started.elapsed() >= Duration::from_millis(45));
    assert!(seen.load(Ordering::Relaxed) >= 1);

    let token = CancellationToken::new();
    token.cancel();
    let cancelled = acquire_file_lock(
        &path,
        AcquireLockOptions {
            wait_ms: Some(5000),
            poll_ms: Some(10),
            cancellation: Some(token),
            ..AcquireLockOptions::default()
        },
    )
    .await;
    assert!(matches!(cancelled, Err(LockError::Cancelled)));

    let token = CancellationToken::new();
    let cancel_token = token.clone();
    let cancel_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_token.cancel();
    });
    let waiting = tokio::time::timeout(
        Duration::from_secs(2),
        acquire_file_lock(
            &path,
            AcquireLockOptions {
                wait_ms: Some(5000),
                poll_ms: Some(10),
                cancellation: Some(token),
                ..AcquireLockOptions::default()
            },
        ),
    )
    .await;
    let outcome = waiting?;
    assert!(matches!(outcome, Err(LockError::Cancelled)));
    let _ = cancel_task.await;
    first.release().await;
    Ok(())
}

#[tokio::test]
async fn prepare_locks_validate_names_list_views_and_clear() -> TestResult {
    assert!(check_prepare_lock_name("model-x.tar.zst").is_ok());
    for bad in ["", ".hidden", "a..b", "a/b", "with space", "..", "-leading"] {
        assert!(
            check_prepare_lock_name(bad).is_err(),
            "name {bad} should be invalid"
        );
    }
    let dir = TempDir::new("prepare")?;
    assert_eq!(
        prepare_lock_path(dir.path(), "model-x.tar.zst")?,
        prepare_lock_directory(dir.path()).join("model-x.tar.zst.lock")
    );
    assert!(prepare_lock_path(dir.path(), "../escape").is_err());
    let fields = BTreeMap::from([(String::from("archive"), json!("x.tar.zst"))]);
    let lock = acquire_prepare_lock(
        dir.path(),
        "model-x.tar.zst",
        PrepareLockOptions {
            purpose: Some(String::from("download model x.tar.zst")),
            fields,
            ..PrepareLockOptions::default()
        },
    )
    .await?;
    assert!(lock.path().exists());
    let views = list_prepare_locks(dir.path()).await?;
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].name, "model-x.tar.zst");
    assert!(!views[0].stale);
    assert_eq!(
        views[0].purpose.as_deref(),
        Some("download model x.tar.zst")
    );
    assert_eq!(
        views[0]
            .owner
            .as_ref()
            .and_then(|item| item.extra.get("archive")),
        Some(&json!("x.tar.zst"))
    );
    let token = CancellationToken::new();
    token.cancel();
    let second = acquire_prepare_lock(
        dir.path(),
        "model-x.tar.zst",
        PrepareLockOptions {
            cancellation: Some(token),
            poll_ms: Some(10),
            ..PrepareLockOptions::default()
        },
    )
    .await;
    assert!(matches!(
        second,
        Err(PrepareLockError::Lock(LockError::Cancelled))
    ));
    lock.release().await;

    let stale_path = prepare_lock_directory(dir.path()).join("old.lock");
    write_lock(&stale_path, &owner(2_000_000_000))?;
    let views = list_prepare_locks(dir.path()).await?;
    assert_eq!(views.len(), 1);
    assert!(views[0].stale);
    assert_eq!(views[0].name, "old");
    let error = acquire_prepare_lock(dir.path(), "old", PrepareLockOptions::default()).await;
    match error {
        Err(PrepareLockError::Lock(LockError::Held(held))) => assert!(held.stale),
        other => return Err(format!("expected stale prepare lock error, got {other:?}").into()),
    }
    assert!(stale_path.exists());
    assert!(clear_prepare_lock(dir.path(), "old").await?);
    assert!(!clear_prepare_lock(dir.path(), "old").await?);
    assert!(list_prepare_locks(dir.path()).await?.is_empty());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn ipc_unix_listener_roundtrip_permissions_and_stale_cleanup() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener as StdUnixListener;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let dir = TempDir::new("ipc")?;
    let socket = dir.path().join("control.sock");
    let mut listener = IpcListener::bind(&socket)?;
    let mode = std::fs::metadata(&socket)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let server = tokio::spawn(async move {
        let mut stream = listener.accept().await?;
        let mut buffer = [0u8; 4];
        stream.read_exact(&mut buffer).await?;
        stream.write_all(&buffer).await?;
        stream.shutdown().await?;
        Ok::<(), std::io::Error>(())
    });
    let mut client = IpcStream::connect(&socket).await?;
    client.write_all(b"ping").await?;
    let mut reply = [0u8; 4];
    client.read_exact(&mut reply).await?;
    assert_eq!(&reply, b"ping");
    client.shutdown().await?;
    let joined = tokio::time::timeout(Duration::from_secs(2), server).await??;
    joined?;
    assert!(!socket.exists());

    let stale_listener = StdUnixListener::bind(&socket)?;
    drop(stale_listener);
    assert!(socket.exists());
    let cleanup_listener = IpcListener::bind(&socket)?;
    assert!(socket.exists());
    drop(cleanup_listener);
    assert!(!socket.exists());

    std::fs::write(&socket, b"keep")?;
    assert!(IpcListener::bind(&socket).is_err());
    assert_eq!(std::fs::read(&socket)?, b"keep");
    assert!(IpcStream::connect(dir.path().join("missing.sock"))
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn os_lock_prevents_forged_metadata_from_marking_stale() -> TestResult {
    let dir = TempDir::new("os-lock-forged")?;
    let path = dir.path().join("shared.lock");
    let first = acquire_file_lock(&path, AcquireLockOptions::default()).await?;
    assert!(is_file_lock_held(&path));
    assert!(sidecar_of(&path).exists());
    // Simulate hostname drift and a dead pid written by an older engine.
    write_lock(&path, &owner(2_000_000_000))?;
    let second = acquire_file_lock(
        &path,
        AcquireLockOptions {
            stale: StalePolicy::Error,
            ..AcquireLockOptions::default()
        },
    )
    .await;
    match second {
        Err(LockError::Held(error)) => {
            assert!(
                !error.stale,
                "a held OS lock must never be judged stale from JSON metadata"
            );
            assert_eq!(
                error.owner.as_ref().map(|entry| entry.pid),
                Some(2_000_000_000)
            );
        }
        other => return Err(format!("expected held error, got {other:?}").into()),
    }
    assert!(path.exists());
    // Put the original owner back so release can verify token-matched cleanup.
    write_lock(&path, first.owner())?;
    first.release().await;
    assert!(!is_file_lock_held(&path));
    assert!(!path.exists());
    assert!(
        sidecar_of(&path).exists(),
        "the persistent sidecar must not be deleted on release"
    );
    Ok(())
}

#[tokio::test]
async fn empty_lock_file_is_replaced_immediately() -> TestResult {
    let dir = TempDir::new("empty-lock")?;
    let path = dir.path().join("empty.lock");
    std::fs::write(&path, b" \n")?;
    let started = Instant::now();
    let lock = acquire_file_lock(
        &path,
        AcquireLockOptions {
            stale: StalePolicy::Error,
            ..AcquireLockOptions::default()
        },
    )
    .await?;
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(lock.owner().pid, std::process::id());
    lock.release().await;
    assert!(!path.exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn unix_live_socket_is_protected_and_drop_checks_inode() -> TestResult {
    use std::os::unix::fs::FileTypeExt as _;
    use std::os::unix::net::UnixListener as StdUnixListener;

    let dir = TempDir::new("ipc-owner")?;
    let socket = dir.path().join("owner.sock");
    let live = IpcListener::bind(&socket)?;
    assert!(socket.exists());
    let second = IpcListener::bind(&socket);
    match second {
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse),
        Ok(_) => return Err("second bind must not replace a live Unix socket".into()),
    }
    assert!(socket.exists());
    std::fs::remove_file(&socket)?;
    let replacement = StdUnixListener::bind(&socket)?;
    drop(live);
    assert!(
        socket.exists(),
        "Drop must not remove a socket replaced by a different inode"
    );
    let metadata = std::fs::symlink_metadata(&socket)?;
    assert!(metadata.file_type().is_socket());
    drop(replacement);
    assert!(socket.exists());
    std::fs::remove_file(&socket)?;
    Ok(())
}
