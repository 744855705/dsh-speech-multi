//! The Swift helper, driven over one newline-delimited JSON protocol.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};

use crate::actions::Environment;
use crate::link::child_transport::{
    start_child_transport, ChildTransport, ChildTransportOptions, EndHandler, MessageHandler,
};
use crate::link::line_protocol::parse_helper_line;

/// How long a helper may take to report itself ready.
pub const READY_TIMEOUT_MS: u64 = 20_000;

/// How long an `access` probe may take.
pub const PROBE_TIMEOUT_MS: u64 = 5_000;

fn trimmed_env(environment: &Environment, key: &str) -> Option<String> {
    environment
        .get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn package_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(mut directory) = exe.parent().map(Path::to_path_buf) {
            for _ in 0..8 {
                if directory.join("package.json").exists() {
                    return directory;
                }
                let Some(parent) = directory.parent().map(Path::to_path_buf) else {
                    break;
                };
                if parent == directory {
                    break;
                }
                directory = parent;
            }
            return directory;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// The path this module expects the compiled helper at.
pub fn helper_path_in(environment: &Environment, root: Option<&Path>) -> PathBuf {
    if let Some(override_path) = trimmed_env(environment, "G9N9N_HELPER_PATH") {
        return PathBuf::from(override_path);
    }
    root.map(Path::to_path_buf)
        .unwrap_or_else(package_root)
        .join("build")
        .join("darwin")
        .join("g9n9n-helper")
}

/// The path this module expects the compiled helper at.
pub fn helper_path(environment: &Environment) -> PathBuf {
    helper_path_in(environment, None)
}

/// Why the helper cannot run, in the user's terms.
pub fn helper_problem_in(environment: &Environment, root: Option<&Path>) -> Option<String> {
    let path = helper_path_in(environment, root);
    if !path.exists() {
        return Some(
            "the macOS helper is not built; run node ime/scripts/build-darwin-helper.mjs (needs the Xcode command line tools)"
                .to_string(),
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(&path) {
            if metadata.permissions().mode() & 0o111 == 0 {
                return Some(format!(
                    "{} is not executable; run node ime/scripts/build-darwin-helper.mjs to rebuild it",
                    path.display()
                ));
            }
        }
    }
    None
}

/// Describe why the helper cannot run, in the user's terms.
pub fn helper_problem(environment: &Environment) -> Option<String> {
    helper_problem_in(environment, None)
}

fn invocation(environment: &Environment, args: &[String]) -> (String, Vec<String>) {
    let path = helper_path(environment).to_string_lossy().to_string();
    match trimmed_env(environment, "G9N9N_HELPER_PREFIX") {
        Some(prefix) => {
            let mut argv = vec![path];
            argv.extend(args.iter().cloned());
            (prefix, argv)
        }
        None => (path, args.to_vec()),
    }
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Ask the helper what the system says about Input Monitoring.
pub async fn read_input_monitoring(environment: &Environment) -> &'static str {
    if helper_problem(environment).is_some() {
        return "unknown";
    }
    let (command, argv) = invocation(environment, &["access".to_string()]);
    let mut builder = speech_platform::hidden_tokio_command(command);
    builder
        .args(&argv)
        .envs(environment.iter())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = builder.spawn() else {
        return "unknown";
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return "unknown";
    };
    let answer = tokio::time::timeout(Duration::from_millis(PROBE_TIMEOUT_MS), async {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(message) = parse_helper_line(&line) {
                if let Some(value) = message.input_monitoring {
                    return Some(value);
                }
            }
        }
        None
    })
    .await
    .unwrap_or(None);
    let _ = child.kill().await;
    match answer.as_deref() {
        Some("granted") => "granted",
        Some("denied") => "denied",
        Some("undecided") => "undecided",
        _ => "unknown",
    }
}

/// Resolve the CoreBluetooth peripheral UUID for one Bluetooth address.
pub async fn resolve_remote_peripheral(
    address: &str,
    environment: &Environment,
) -> Result<String, String> {
    if let Some(missing) = helper_problem(environment) {
        return Err(missing);
    }
    let (command, argv) = invocation(environment, &["identity".to_string(), address.to_string()]);
    let mut builder = speech_platform::hidden_tokio_command(command);
    builder
        .args(&argv)
        .envs(environment.iter())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = builder
        .spawn()
        .map_err(|error| format!("the macOS helper could not start: {error}"))?;
    let stdout = child.stdout.take();
    let last_stderr = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let last = last_stderr.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    *lock_recover(&last) = trimmed.to_string();
                }
            }
        });
    }
    let outcome = tokio::time::timeout(Duration::from_millis(PROBE_TIMEOUT_MS), async {
        let Some(stdout) = stdout else {
            return Err((
                "exit",
                "the macOS helper returned no identity output".to_string(),
            ));
        };
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Some(message) = parse_helper_line(&line) else {
                continue;
            };
            if message.event == "identity" {
                let peripheral = message.peripheral.unwrap_or_default().trim().to_uppercase();
                if peripheral.is_empty() {
                    return Err((
                        "error",
                        "the macOS helper returned no CoreBluetooth identity".to_string(),
                    ));
                }
                return Ok(peripheral);
            }
            if message.event == "error" {
                return Err((
                    "error",
                    message.reason.unwrap_or_else(|| {
                        "the macOS helper could not resolve the remote identity".to_string()
                    }),
                ));
            }
        }
        Err((
            "exit",
            "the macOS helper exited before answering".to_string(),
        ))
    })
    .await;
    match outcome {
        Err(_) => {
            let _ = child.kill().await;
            Err("the macOS helper did not answer the identity query in time".to_string())
        }
        Ok(Ok(peripheral)) => {
            let _ = child.kill().await;
            Ok(peripheral)
        }
        Ok(Err(("exit", _))) => {
            let code = child.wait().await.ok().and_then(|status| status.code());
            let last = lock_recover(&last_stderr).clone();
            if !last.is_empty() {
                Err(last)
            } else {
                Err(format!(
                    "the macOS helper exited while resolving the remote identity{}",
                    code.map(|code| format!(" (code {code})"))
                        .unwrap_or_default()
                ))
            }
        }
        Ok(Err((_, reason))) => {
            let _ = child.kill().await;
            Err(reason)
        }
    }
}

/// Start the helper and wait until it says it is ready.
pub async fn start_helper(
    mode: &str,
    args: Vec<String>,
    on_message: MessageHandler,
    on_end: Option<EndHandler>,
    environment: &Environment,
) -> Result<ChildTransport, String> {
    if let Some(missing) = helper_problem(environment) {
        return Err(missing);
    }
    let mut full_args = vec![mode.to_string()];
    full_args.extend(args);
    let (command, argv) = invocation(environment, &full_args);
    start_child_transport(ChildTransportOptions {
        command,
        args: argv,
        label: "the macOS helper".to_string(),
        ready_timeout_ms: READY_TIMEOUT_MS,
        on_message: Some(on_message),
        on_end,
        quit_command: Some("quit".to_string()),
    })
    .await
}

/// Helper to keep the message-handler alias reachable for callers.
pub type MessageHandlerAlias = MessageHandler;
