//! The configuration profile that makes the dropped reports visible.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The identifier the profile declares, for reporting and for removal.
pub const PROFILE_IDENTIFIER: &str = "io.github.dsh-g9n9n-remote.bluetooth-logging";

/// How long an installed/not-installed answer stays usable.
pub const PROFILE_TTL_MS: u64 = 30_000;

const COMMAND_TIMEOUT_MS: u64 = 10_000;

/// Where the shipped profile lives.
pub fn profile_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("DSH_SPEECH_IME_REMOTE_PROFILE") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(directory) = exe.parent() {
            return directory
                .join("profiles")
                .join("bluetooth-logging.mobileconfig");
        }
    }
    PathBuf::from("profiles").join("bluetooth-logging.mobileconfig")
}

/// Whether the profile file ships with this build.
pub fn profile_problem() -> Option<String> {
    if profile_path().exists() {
        None
    } else {
        Some("the configuration profile is missing from this build".to_string())
    }
}

/// Read the shipped profile, for the settings page to serve or copy.
pub fn read_profile() -> Option<String> {
    std::fs::read_to_string(profile_path()).ok()
}

async fn run(file: &str, args: &[&str]) -> Option<String> {
    let child = speech_platform::hidden_tokio_command(file)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let output = tokio::time::timeout(
        Duration::from_millis(COMMAND_TIMEOUT_MS),
        child.wait_with_output(),
    )
    .await
    .ok()?
    .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if stdout.is_empty() {
        None
    } else {
        Some(stdout)
    }
}

static INSTALLED: Mutex<Option<(bool, Instant)>> = Mutex::new(None);

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Whether the Bluetooth logging profile is installed, at either scope.
pub async fn is_profile_installed(fresh: bool) -> bool {
    if !fresh {
        let cached = lock_recover(&INSTALLED);
        if let Some((value, at)) = cached.as_ref() {
            if at.elapsed() < Duration::from_millis(PROFILE_TTL_MS) {
                return *value;
            }
        }
    }
    let user_list = run("profiles", &["list", "-type=configuration"]).await;
    let mut value = user_list.as_deref().is_some_and(mentions_bluetooth_logging);
    if !value {
        let inventory = run("system_profiler", &["SPManagedClientDataType"]).await;
        value = inventory.as_deref().is_some_and(mentions_bluetooth_logging);
    }
    *lock_recover(&INSTALLED) = Some((value, Instant::now()));
    value
}

/// Forget the cached answer.
pub fn forget_profile_cache() {
    *lock_recover(&INSTALLED) = None;
}

/// Whether one inventory listing describes the profile this plugin ships.
pub fn mentions_bluetooth_logging(text: &str) -> bool {
    text.contains("com.apple.bluetooth") && text.contains("Enable-Private-Data")
}

/// Where the profile is served from.
pub const PROFILE_HREF: &str = "/g9n9n-remote/bluetooth-logging.mobileconfig";

/// How the user installs the profile, and how they undo it.
pub const PROFILE_HINT: &str = "Double-click the downloaded file, then approve it in System Settings → General → Device Management. Remove it there at any time, or delete the item named “G9N9N Remote - Bluetooth Key Logging”.";
