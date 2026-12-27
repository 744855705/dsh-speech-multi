use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use speech_platform::{
    acquire_file_lock, is_file_lock_held, process_alive, terminate_tree, AcquireLockOptions,
    LockError, StalePolicy,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-process-{label}-{}-{}",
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

#[cfg(unix)]
#[test]
fn lock_holder_child_helper() -> TestResult {
    let Ok(path) = std::env::var("DSH_SPEECH_LOCK_HOLDER_PATH") else {
        return Ok(());
    };
    let ready = std::env::var("DSH_SPEECH_LOCK_HOLDER_READY")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let lock = acquire_file_lock(
            Path::new(&path),
            AcquireLockOptions {
                token: Some(String::from("child-holder-token")),
                ..AcquireLockOptions::default()
            },
        )
        .await?;
        std::fs::write(&ready, b"ready")?;
        std::mem::forget(lock);
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    })
}

#[cfg(unix)]
#[tokio::test]
async fn os_lock_is_released_immediately_when_holder_is_killed() -> TestResult {
    let dir = TempDir::new("os-lock-kill")?;
    let path = dir.path().join("holder.lock");
    let ready = dir.path().join("holder.ready");
    let exe = std::env::current_exe()?;
    let mut child = std::process::Command::new(exe)
        .arg("--exact")
        .arg("lock_holder_child_helper")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env("DSH_SPEECH_LOCK_HOLDER_PATH", &path)
        .env("DSH_SPEECH_LOCK_HOLDER_READY", &ready)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        if Instant::now() >= ready_deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("child lock holder did not become ready".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(is_file_lock_held(&path));
    let blocked = acquire_file_lock(
        &path,
        AcquireLockOptions {
            stale: StalePolicy::Error,
            ..AcquireLockOptions::default()
        },
    )
    .await;
    match blocked {
        Err(LockError::Held(error)) => assert!(!error.stale),
        other => return Err(format!("expected held error, got {other:?}").into()),
    }
    child.kill()?;
    let status = child.wait()?;
    assert!(!status.success());
    let release_deadline = Instant::now() + Duration::from_secs(2);
    while is_file_lock_held(&path) {
        if Instant::now() >= release_deadline {
            return Err("OS lock stayed held after holder was killed".into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let reacquired = acquire_file_lock(&path, AcquireLockOptions::default()).await?;
    assert_eq!(reacquired.owner().pid, std::process::id());
    assert_ne!(reacquired.owner().token, "child-holder-token");
    reacquired.release().await;
    assert!(!path.exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn terminate_tree_kills_child_processes() -> TestResult {
    let dir = TempDir::new("tree-kill")?;
    let pid_file = dir.path().join("child.pid");
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 60 & echo $! > \"$1\"; wait")
        .arg("sh")
        .arg(&pid_file)
        .spawn()?;
    let root_pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut grandchild_pid = None;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                grandchild_pid = Some(pid);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Some(grandchild_pid) = grandchild_pid else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("grandchild pid was not reported".into());
    };
    assert!(process_alive(root_pid));
    assert!(process_alive(grandchild_pid));
    let result = tokio::time::timeout(Duration::from_secs(10), terminate_tree(root_pid, 500)).await?;
    let _ = child.wait();
    if !result {
        let _ = terminate_tree(grandchild_pid, 200).await;
    }
    assert!(result, "terminate_tree must report success for the whole tree");
    assert!(!process_alive(root_pid));
    assert!(!process_alive(grandchild_pid));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn process_alive_excludes_zombie_children() -> TestResult {
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("exit 0")
        .spawn()?;
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_alive(pid) {
        if Instant::now() >= deadline {
            let _ = child.wait();
            return Err("child did not become detectable as non-alive".into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        if let Some(end) = stat.rfind(')') {
            let state = stat[end + 1..].split_whitespace().next().unwrap_or("");
            assert_eq!(state, "Z", "an unreaped exited child should be a zombie");
        }
    }
    let status = child.wait()?;
    assert!(status.success());
    assert!(!process_alive(pid));
    Ok(())
}
