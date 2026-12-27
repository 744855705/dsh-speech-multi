use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_dsh-speech-engine")
}

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-cli-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(binary())
        .args(args)
        .output()
        .expect("run engine binary")
}

fn parse_stdout(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("json stdout")
}

#[test]
fn catalog_inspect_select_release_and_locks_work() {
    let root = temp_root("cli");
    let root_text = root.to_string_lossy().into_owned();
    let catalog = parse_stdout(&run(&["catalog", "--data-root", &root_text]));
    assert!(catalog["all"].is_array());
    assert!(!catalog["all"].as_array().expect("all").is_empty());
    assert!(catalog["all"]
        .as_array()
        .expect("all")
        .iter()
        .any(|item| item["descriptor"]["id"] == "multi-xasr"));
    assert_eq!(catalog["defaultImeProviderId"], "multi-xasr");
    assert!(catalog["maxRecordingSeconds"].as_u64().is_some());

    let inspect = parse_stdout(&run(&[
        "inspect",
        "--data-root",
        &root_text,
        "--provider",
        "multi-xasr",
    ]));
    assert_eq!(inspect["phase"], "unprepared");

    let select = parse_stdout(&run(&[
        "select",
        "--data-root",
        &root_text,
        "--client-id",
        "verify:1",
        "--role",
        "plugin",
        "--provider",
        "multi-xasr",
    ]));
    assert_eq!(select["ok"], true);
    let raw =
        std::fs::read_to_string(root.join("gpu").join("selections.json")).expect("selections");
    let selections: Value = serde_json::from_str(&raw).expect("selection json");
    assert_eq!(selections["entries"][0]["providerId"], "multi-xasr");
    assert_eq!(selections["entries"][0]["expectedGpuBytes"], 0);

    let released = parse_stdout(&run(&[
        "release-selection",
        "--data-root",
        &root_text,
        "--client-id",
        "verify:1",
    ]));
    assert_eq!(released["ok"], true);
    let locks = parse_stdout(&run(&["locks", "list", "--data-root", &root_text]));
    assert!(locks.is_array());
    let cleared = parse_stdout(&run(&[
        "locks",
        "clear",
        "--data-root",
        &root_text,
        "--key",
        "missing-lock",
    ]));
    assert_eq!(cleared["ok"], true);
    assert_eq!(cleared["removed"], false);
    let missing = run(&[
        "catalog",
        "--data-root",
        &root_text,
        "--platform",
        "unknown",
    ]);
    assert!(!missing.status.success());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn select_unknown_provider_returns_false_json() {
    let root = temp_root("select-unknown");
    let root_text = root.to_string_lossy().into_owned();
    let output = parse_stdout(&run(&[
        "select",
        "--data-root",
        &root_text,
        "--client-id",
        "verify:1",
        "--role",
        "plugin",
        "--provider",
        "does-not-exist",
    ]));
    assert_eq!(output["ok"], false);
    assert!(output["error"].as_str().is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn select_records_the_calling_process_id_when_pid_is_provided() {
    let root = temp_root("select-pid");
    let root_text = root.to_string_lossy().into_owned();
    let selected = parse_stdout(&run(&[
        "select",
        "--data-root",
        &root_text,
        "--client-id",
        "verify:pid",
        "--role",
        "plugin",
        "--provider",
        "multi-xasr",
        "--pid",
        "424242",
    ]));
    assert_eq!(selected["ok"], true);
    let raw =
        std::fs::read_to_string(root.join("gpu").join("selections.json")).expect("selections");
    let selections: Value = serde_json::from_str(&raw).expect("selection json");
    assert_eq!(selections["entries"][0]["pid"], 424242);
    assert_eq!(selections["entries"][0]["providerId"], "multi-xasr");

    let invalid = run(&[
        "select",
        "--data-root",
        &root_text,
        "--client-id",
        "verify:pid",
        "--role",
        "plugin",
        "--provider",
        "multi-xasr",
        "--pid",
        "not-a-pid",
    ]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid pid"));
    let _ = std::fs::remove_dir_all(&root);
}

fn worker_payload(root: &Path, family: &str) -> String {
    json!({
        "modelId": "multi-xasr",
        "family": family,
        "root": root.to_string_lossy(),
        "threads": 2,
        "maxAudioBytes": 16 * 1024 * 1024,
        "chunking": {
            "blockSeconds": 34.0,
            "minBlockSeconds": 20.0,
            "hardCapSeconds": 38.0
        },
        "detection": {
            "threshold": 0.5,
            "minSilenceSeconds": 0.8,
            "minSpeechSeconds": 0.1,
            "maxSpeechSeconds": 29.45
        }
    })
    .to_string()
}

#[test]
fn worker_requires_valid_payload_and_token() {
    let root = temp_root("worker");
    let payload = worker_payload(&root, "xasr");
    let missing_token = Command::new(binary())
        .args(["worker", "--payload", &payload])
        .env_remove("DSH_SPEECH_TOKEN")
        .output()
        .expect("run worker");
    assert!(!missing_token.status.success());
    assert!(String::from_utf8_lossy(&missing_token.stderr).contains("DSH_SPEECH_TOKEN"));
    let invalid_payload = Command::new(binary())
        .args(["worker", "--payload", "{}"])
        .output()
        .expect("run worker");
    assert!(!invalid_payload.status.success());
    assert!(String::from_utf8_lossy(&invalid_payload.stderr).contains("invalid worker payload"));
    let bad_family = Command::new(binary())
        .args(["worker", "--payload", &worker_payload(&root, "unknown")])
        .env("DSH_SPEECH_TOKEN", "a".repeat(64))
        .output()
        .expect("run worker");
    assert!(!bad_family.status.success());
    assert!(String::from_utf8_lossy(&bad_family.stderr).contains("unknown family"));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn serve_speaks_ipc_v1_and_shuts_down() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixStream;

    let root = temp_root("serve");
    let root_text = root.to_string_lossy().into_owned();
    let mut child = Command::new(binary())
        .args([
            "serve",
            "--data-root",
            &root_text,
            "--provider",
            "multi-xasr",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn serve");
    let run_directory = root.join("run");
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut lock_data: Option<Value> = None;
    while Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(&run_directory) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|value| value.to_str()) == Some("lock") {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            if value["token"].as_str().is_some() {
                                lock_data = Some(value);
                            }
                        }
                    }
                }
            }
        }
        if lock_data.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let lock = lock_data.expect("lock file with token");
    let token = lock["token"].as_str().expect("token").to_string();
    let address = lock["address"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| {
            let hash = lock["hash"].as_str().unwrap_or("").to_string();
            run_directory
                .join(format!("{hash}.sock"))
                .to_string_lossy()
                .into_owned()
        });
    let mut stream = UnixStream::connect(&address).expect("connect ipc");
    let hello = json!({
        "type": "hello",
        "id": 1,
        "token": token,
        "protocol": 1,
        "role": "test",
        "clientId": "rust-test:1"
    });
    writeln!(stream, "{hello}").expect("write hello");
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("read hello response");
    let response: Value = serde_json::from_str(line.trim()).expect("hello json");
    assert_eq!(response["ok"], true);
    assert_eq!(response["result"]["protocol"], 1);
    assert_eq!(response["result"]["providerId"], "multi-xasr");
    writeln!(stream, "{{\"type\":\"shutdown\",\"id\":2}}").expect("write shutdown");
    drop(reader);
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(4);
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break child.wait().expect("reap serve");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = child.wait();
    assert!(status.success(), "serve should exit cleanly after shutdown");
    let _ = std::fs::remove_dir_all(&root);
}
