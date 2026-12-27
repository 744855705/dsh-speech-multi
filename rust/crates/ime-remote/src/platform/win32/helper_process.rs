//! The Windows helper's path and its one-shot entry points.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::actions::Environment;
use crate::link::child_transport::{
    start_child_transport, ChildTransport, ChildTransportOptions, EndHandler, MessageHandler,
};
use crate::link::line_protocol::HelperMessage;

const HELPER_NAME: &str = "g9n9n-helper.exe";
const HELPER_READY_TIMEOUT_MS: u64 = 25_000;
const HELPER_ONESHOT_TIMEOUT_MS: u64 = 15_000;

/// What one `list` answer carries, before any policy is applied.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowsCandidate {
    pub address: String,
    pub path: String,
    pub name: String,
    pub usage_page: f64,
    pub usage: f64,
    pub input_length: f64,
}

fn trimmed_env(environment: &Environment, key: &str) -> Option<String> {
    environment
        .get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn package_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut directory = exe.parent()?.to_path_buf();
    for _ in 0..8 {
        if directory.join("package.json").exists() {
            return Some(directory);
        }
        let parent = directory.parent()?.to_path_buf();
        if parent == directory {
            break;
        }
        directory = parent;
    }
    Some(directory)
}

fn helper_candidates(root: &Path) -> Vec<PathBuf> {
    vec![
        root.join("native").join(HELPER_NAME),
        root.join("app").join("native").join(HELPER_NAME),
        root.join("build").join("win32").join(HELPER_NAME),
        root.join("ime")
            .join("windows")
            .join("build")
            .join("win32")
            .join(HELPER_NAME),
    ]
}

/// Resolve the helper path against explicit environment and package root.
pub fn windows_remote_helper_path_in(
    environment: &Environment,
    root: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(override_path) = trimmed_env(environment, "DSH_SPEECH_REMOTE_HELPER") {
        let path = PathBuf::from(override_path);
        return path.exists().then_some(path);
    }
    if let Some(override_path) = trimmed_env(environment, "G9N9N_HELPER_PATH") {
        let path = PathBuf::from(override_path);
        return path.exists().then_some(path);
    }
    let root = root.map(Path::to_path_buf).or_else(package_root)?;
    helper_candidates(&root)
        .into_iter()
        .find(|candidate| candidate.exists())
}

/// Absolute path of the compiled helper, or null when it is not present.
pub fn windows_remote_helper_path(environment: &Environment) -> Option<PathBuf> {
    windows_remote_helper_path_in(environment, None)
}

/// Why the Windows helper cannot run, or null when it is present.
pub fn windows_remote_helper_problem(environment: &Environment) -> Option<String> {
    if let Some(override_path) = trimmed_env(environment, "DSH_SPEECH_REMOTE_HELPER") {
        if !Path::new(&override_path).exists() {
            return Some(format!(
                "the Windows remote helper set by DSH_SPEECH_REMOTE_HELPER was not found at {override_path}"
            ));
        }
    }
    if let Some(override_path) = trimmed_env(environment, "G9N9N_HELPER_PATH") {
        if !Path::new(&override_path).exists() {
            return Some(format!(
                "the Windows remote helper set by G9N9N_HELPER_PATH was not found at {override_path}"
            ));
        }
    }
    if windows_remote_helper_path(environment).is_none() {
        return Some(
            "the Windows remote helper is not built; run the Windows package build or set DSH_SPEECH_REMOTE_HELPER"
                .to_string(),
        );
    }
    None
}

fn invocation(environment: &Environment, args: &[String]) -> Result<(String, Vec<String>), String> {
    let helper = windows_remote_helper_path(environment).ok_or_else(|| {
        windows_remote_helper_problem(environment)
            .unwrap_or_else(|| "the Windows remote helper is unavailable".to_string())
    })?;
    let helper = helper.to_string_lossy().to_string();
    match trimmed_env(environment, "DSH_SPEECH_REMOTE_HELPER_PREFIX") {
        Some(prefix) => {
            let mut argv = vec![helper];
            argv.extend(args.iter().cloned());
            Ok((prefix, argv))
        }
        None => Ok((helper, args.to_vec())),
    }
}

async fn run_once(
    environment: &Environment,
    args: &[String],
    timeout_ms: u64,
) -> Result<String, String> {
    let (command, argv) = invocation(environment, args)?;
    let mut builder = speech_platform::hidden_tokio_command(command);
    builder
        .args(&argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .envs(environment.iter())
        .kill_on_drop(true);
    let child = builder
        .spawn()
        .map_err(|error| format!("cannot start the Windows helper: {error}"))?;
    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
        .await
        .map_err(|_| "the Windows helper timed out".to_string())?
        .map_err(|error| format!("the Windows helper failed: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(format!(
            "the Windows helper exited ({}): {detail}",
            output
                .status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "signal".to_string())
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Run the one-shot `list` mode and return its raw candidate lines.
pub async fn list_windows_candidates(
    environment: &Environment,
) -> Result<Vec<WindowsCandidate>, String> {
    if windows_remote_helper_problem(environment).is_some() {
        return Ok(Vec::new());
    }
    let stdout = run_once(
        environment,
        &["list".to_string()],
        HELPER_ONESHOT_TIMEOUT_MS,
    )
    .await?;
    Ok(parse_windows_candidate_lines(&stdout))
}

/// Read the helper's candidate lines, skipping malformed ones.
pub fn parse_windows_candidate_lines(text: &str) -> Vec<WindowsCandidate> {
    let mut candidates = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("event").and_then(Value::as_str) != Some("candidate") {
            continue;
        }
        let (Some(address), Some(path), Some(name)) = (
            value.get("address").and_then(Value::as_str),
            value.get("path").and_then(Value::as_str),
            value.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        let (Some(usage_page), Some(usage), Some(input_length)) = (
            value.get("usagePage").and_then(Value::as_f64),
            value.get("usage").and_then(Value::as_f64),
            value.get("inputLength").and_then(Value::as_f64),
        ) else {
            continue;
        };
        candidates.push(WindowsCandidate {
            address: address.to_string(),
            path: path.to_string(),
            name: name.to_string(),
            usage_page,
            usage,
            input_length,
        });
    }
    candidates
}

/// Ask the helper which firmware the remote reports.
pub async fn read_windows_firmware(address: &str, environment: &Environment) -> Option<String> {
    if windows_remote_helper_problem(environment).is_some() {
        return None;
    }
    let stdout = run_once(
        environment,
        &["firmware".to_string(), address.to_string()],
        HELPER_ONESHOT_TIMEOUT_MS,
    )
    .await
    .ok()?;
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("event").and_then(Value::as_str) != Some("firmware") {
            continue;
        }
        let firmware = value.get("value").and_then(Value::as_str)?;
        let firmware = firmware.trim();
        return if firmware.is_empty() {
            None
        } else {
            Some(firmware.to_string())
        };
    }
    None
}

/// Start the long-lived helper for one transport.
pub async fn start_helper(
    mode: &str,
    args: Vec<String>,
    on_message: MessageHandler,
    on_end: Option<EndHandler>,
    environment: &Environment,
) -> Result<ChildTransport, String> {
    if let Some(problem) = windows_remote_helper_problem(environment) {
        return Err(problem);
    }
    let mut full_args = vec![mode.to_string()];
    full_args.extend(args);
    let (command, argv) = invocation(environment, &full_args)?;
    start_child_transport(ChildTransportOptions {
        command,
        args: argv,
        label: "the Windows helper".to_string(),
        ready_timeout_ms: HELPER_READY_TIMEOUT_MS,
        on_message: Some(on_message),
        on_end,
        quit_command: Some("quit".to_string()),
    })
    .await
}

/// Use the shared message type where callers name it.
pub type HelperMessageHandler = Arc<dyn Fn(HelperMessage) + Send + Sync>;
