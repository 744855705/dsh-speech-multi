//! Record one utterance to a 16 kHz mono PCM16 WAV with the host's own audio tool.
//!
//! Linux uses PipeWire/PulseAudio/ALSA command-line recorders (`pw-record`, `parecord`, `arecord`).
//! macOS calls the Swift InputMethodKit recorder (`--record`/`--list-devices`). Windows records
//! in-process through the native WASAPI implementation in `wasapi.rs`, so no extra recorder
//! executable is ever spawned.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use speech_platform::hidden_tokio_command;
use speech_protocol::PlatformId;
use tokio::io::AsyncWriteExt as _;
use tokio::process::{Child, ChildStdin};

use crate::settings::{env_trimmed, env_value, Environment};

/// One selectable audio input device returned to the settings UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioInputDevice {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_default: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl AudioInputDevice {
    /// Build one device record.
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, is_default: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            is_default,
        }
    }
}

/// Recorder protocol spoken by one executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderKind {
    PwRecord,
    Parecord,
    Arecord,
    Wasapi,
    Macos,
}

impl RecorderKind {
    /// Canonical name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PwRecord => "pw-record",
            Self::Parecord => "parecord",
            Self::Arecord => "arecord",
            Self::Wasapi => "wasapi",
            Self::Macos => "macos",
        }
    }

    /// Parse a recorder kind override.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pw-record" => Some(Self::PwRecord),
            "parecord" => Some(Self::Parecord),
            "arecord" => Some(Self::Arecord),
            "wasapi" => Some(Self::Wasapi),
            "macos" => Some(Self::Macos),
            _ => None,
        }
    }

    fn is_interactive(self) -> bool {
        matches!(self, Self::Wasapi | Self::Macos)
    }
}

/// Options for starting one recording.
pub struct RecorderOptions<'a> {
    /// Input source name; None uses the system default.
    pub device: Option<&'a str>,
    /// Hard ceiling; the recording stops automatically at this length.
    pub max_seconds: Option<u32>,
    /// Recorder executable or kind override.
    pub tool: Option<&'a str>,
    /// Process environment for tool discovery and child processes.
    pub environment: &'a Environment,
}

/// Live recording handle.
pub struct Recording {
    path: PathBuf,
    kind: RecordingKind,
}

enum RecordingKind {
    Child(ChildRecording),
    #[cfg(windows)]
    Native(crate::wasapi::NativeRecorder),
}

struct ChildRecording {
    child: Child,
    stdin: Option<ChildStdin>,
    interactive: bool,
    directory: PathBuf,
    stderr: Arc<Mutex<String>>,
    finished: bool,
    tool: String,
}

impl Recording {
    /// WAV file path while recording.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop politely and return the finished WAV bytes.
    pub async fn stop(self) -> Result<Vec<u8>, String> {
        let Recording { path, kind } = self;
        match kind {
            RecordingKind::Child(state) => stop_child(state, &path).await,
            #[cfg(windows)]
            RecordingKind::Native(native) => tokio::task::spawn_blocking(move || native.stop())
                .await
                .map_err(|error| error.to_string())?,
        }
    }

    /// Stop and discard the recording.
    pub async fn cancel(self) -> Result<(), String> {
        let Recording { path: _, kind } = self;
        match kind {
            RecordingKind::Child(state) => cancel_child(state).await,
            #[cfg(windows)]
            RecordingKind::Native(native) => tokio::task::spawn_blocking(move || native.cancel())
                .await
                .map_err(|error| error.to_string())?,
        }
    }
}

fn executable_exists(path: &Path) -> bool {
    path.exists()
}

/// Find an executable on PATH, matching Windows' `Path` spelling on any host.
#[must_use]
pub fn find_on_path(command: &str, environment: &Environment) -> Option<PathBuf> {
    let path_value = env_value(environment, "PATH")
        .map(str::to_string)
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let separator = if cfg!(windows) { ';' } else { ':' };
    for directory in path_value.split(separator) {
        if directory.is_empty() {
            continue;
        }
        let candidate = Path::new(directory).join(command);
        if executable_exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Decide which protocol a recorder executable speaks.
#[must_use]
pub fn recorder_kind(tool: &str, environment: &Environment) -> RecorderKind {
    if let Some(override_kind) = env_trimmed(environment, "DSH_SPEECH_IME_RECORDER_KIND") {
        if let Some(kind) = RecorderKind::parse(&override_kind) {
            return kind;
        }
    }
    let name = Path::new(tool)
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name.contains("wasapi") {
        RecorderKind::Wasapi
    } else if name.contains("macos") {
        RecorderKind::Macos
    } else if name.contains("parecord") {
        RecorderKind::Parecord
    } else if name.contains("arecord") {
        RecorderKind::Arecord
    } else {
        RecorderKind::PwRecord
    }
}

/// Arguments for one recorder protocol.
#[must_use]
pub fn recorder_arguments(kind: RecorderKind, file: &str, device: Option<&str>) -> Vec<String> {
    match kind {
        RecorderKind::PwRecord => {
            let mut args = vec![
                "--rate",
                "16000",
                "--channels",
                "1",
                "--format",
                "s16",
                "--latency",
                "20ms",
                "--container",
                "wav",
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
            if let Some(device) = device {
                args.push(String::from("--target"));
                args.push(device.to_string());
            }
            args.push(file.to_string());
            args
        }
        RecorderKind::Parecord => {
            let mut args = vec![
                format!("--device={}", device.unwrap_or("@DEFAULT_SOURCE@")),
                String::from("--rate=16000"),
                String::from("--channels=1"),
                String::from("--format=s16le"),
                String::from("--file-format=wav"),
                String::from("--client-name=dsh-speech-ime"),
                file.to_string(),
            ];
            args.shrink_to_fit();
            args
        }
        RecorderKind::Arecord => {
            let mut args = vec!["-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "wav"]
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>();
            if let Some(device) = device {
                args.push(String::from("-D"));
                args.push(device.to_string());
            }
            args.push(file.to_string());
            args
        }
        RecorderKind::Wasapi => {
            let mut args = Vec::new();
            if let Some(device) = device {
                args.push(String::from("--device"));
                args.push(device.to_string());
            }
            args.push(String::from("--output"));
            args.push(file.to_string());
            args
        }
        RecorderKind::Macos => {
            let mut args = Vec::new();
            if let Some(device) = device {
                args.push(String::from("--device"));
                args.push(device.to_string());
            }
            args.push(String::from("--record"));
            args.push(file.to_string());
            args
        }
    }
}

/// Parse the JSON device list some recorders print for `--list-devices`.
#[must_use]
pub fn parse_device_json(stdout: Option<&str>) -> Vec<AudioInputDevice> {
    let Some(text) = stdout else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(items) = parsed.as_array() else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for item in items {
        let Some(record) = item.as_object() else {
            continue;
        };
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let label = record
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id);
        devices.push(AudioInputDevice::new(
            id,
            label,
            record.get("isDefault").and_then(Value::as_bool) == Some(true),
        ));
    }
    devices
}

/// Parse the `arecord -l` card listing into selectable devices.
#[must_use]
pub fn parse_arecord_devices(stdout: &str) -> Vec<AudioInputDevice> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("card ") else {
            continue;
        };
        let Some(card_colon) = rest.find(':') else {
            continue;
        };
        let Ok(card) = rest[..card_colon].trim().parse::<u32>() else {
            continue;
        };
        let after_card = &rest[card_colon + 1..];
        let Some(card_open) = after_card.find('[') else {
            continue;
        };
        let Some(card_close_rel) = after_card[card_open..].find(']') else {
            continue;
        };
        let card_name = &after_card[card_open + 1..card_open + card_close_rel];
        let after_card_name = &after_card[card_open + card_close_rel + 1..];
        let Some(device_pos) = after_card_name.find("device ") else {
            continue;
        };
        let device_rest = &after_card_name[device_pos + "device ".len()..];
        let Some(device_colon) = device_rest.find(':') else {
            continue;
        };
        let Ok(device_number) = device_rest[..device_colon].trim().parse::<u32>() else {
            continue;
        };
        let after_device = &device_rest[device_colon + 1..];
        let Some(dev_open) = after_device.find('[') else {
            continue;
        };
        let Some(dev_close_rel) = after_device[dev_open..].find(']') else {
            continue;
        };
        let device_name = &after_device[dev_open + 1..dev_open + dev_close_rel];
        let id = format!("plughw:{card},{device_number}");
        devices.push(AudioInputDevice::new(
            id.clone(),
            format!("{card_name} — {device_name} ({id})"),
            false,
        ));
    }
    devices
}

async fn run_command_output(
    command: &Path,
    args: &[&str],
    environment: &Environment,
    timeout_ms: u64,
) -> Option<String> {
    let mut child = hidden_tokio_command(command);
    child
        .args(args)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let child = child.spawn().ok()?;
    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

/// Enumerate available microphone input devices on the current host.
pub async fn list_audio_input_devices(
    environment: &Environment,
    platform: PlatformId,
) -> Vec<AudioInputDevice> {
    match platform {
        PlatformId::Windows => {
            #[cfg(windows)]
            {
                crate::wasapi::list_capture_devices()
                    .into_iter()
                    .map(|(id, label, is_default)| AudioInputDevice::new(id, label, is_default))
                    .collect()
            }
            #[cfg(not(windows))]
            {
                let _ = environment;
                Vec::new()
            }
        }
        PlatformId::Darwin => {
            let tool = env_trimmed(environment, "DSH_SPEECH_IME_RECORDER")
                .or_else(|| env_trimmed(environment, "DSH_SPEECH_IME_MACOS_HELPER"));
            let Some(tool) = tool else {
                return Vec::new();
            };
            let path = PathBuf::from(&tool);
            if !executable_exists(&path) {
                return Vec::new();
            }
            let output = run_command_output(&path, &["--list-devices"], environment, 3_000).await;
            parse_device_json(output.as_deref())
        }
        _ => {
            if let Some(pactl) = find_on_path("pactl", environment) {
                let (sources, default) = tokio::join!(
                    run_command_output(&pactl, &["list", "short", "sources"], environment, 3_000),
                    run_command_output(&pactl, &["get-default-source"], environment, 3_000)
                );
                let default_id = default
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty());
                if let Some(sources) = sources {
                    let mut devices = Vec::new();
                    for line in sources.lines() {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let id = trimmed.split('\t').nth(1).map(str::trim).unwrap_or("");
                        if id.is_empty() || id.ends_with(".monitor") {
                            continue;
                        }
                        devices.push(AudioInputDevice::new(
                            id,
                            id,
                            default_id.as_deref() == Some(id),
                        ));
                    }
                    if !devices.is_empty() {
                        return devices;
                    }
                }
            }
            if let Some(arecord) = find_on_path("arecord", environment) {
                if let Some(output) =
                    run_command_output(&arecord, &["-l"], environment, 3_000).await
                {
                    return parse_arecord_devices(&output);
                }
            }
            Vec::new()
        }
    }
}

fn stderr_suffix(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(": {trimmed}")
    }
}

async fn read_stderr_into(stderr: tokio::process::ChildStderr, sink: Arc<Mutex<String>>) {
    use tokio::io::AsyncReadExt as _;
    let mut reader = stderr;
    let mut buffer = [0u8; 2_048];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let text = String::from_utf8_lossy(&buffer[..count]).into_owned();
                if let Ok(mut guard) = sink.lock() {
                    guard.push_str(&text);
                    if guard.chars().count() > 4_000 {
                        let tail: String = guard
                            .chars()
                            .rev()
                            .take(4_000)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        *guard = tail;
                    }
                }
            }
        }
    }
}

fn stderr_snapshot(sink: &Arc<Mutex<String>>) -> String {
    sink.lock().map(|guard| guard.clone()).unwrap_or_default()
}

async fn wait_exit(child: &mut Child, timeout_ms: u64) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await,
        Ok(Ok(_))
    )
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn send_signal(pid: u32, signal: i32) {
    unsafe {
        libc::kill(pid as i32, signal);
    }
}

async fn terminate(child: &mut Child) -> bool {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return true;
    }
    #[cfg(unix)]
    {
        if let Some(pid) = child.id() {
            send_signal(pid, libc::SIGINT);
            if wait_exit(child, 3_000).await {
                return true;
            }
            send_signal(pid, libc::SIGTERM);
            if wait_exit(child, 1_000).await {
                return true;
            }
        }
        let _ = child.start_kill();
        wait_exit(child, 1_000).await
    }
    #[cfg(not(unix))]
    {
        let _ = child.start_kill();
        wait_exit(child, 1_000).await
    }
}

fn temp_recording_directory() -> Result<(PathBuf, PathBuf), String> {
    let suffix = speech_protocol::random_hex(6).map_err(|error| error.to_string())?;
    let directory = std::env::temp_dir().join(format!("dsh-speech-ime-{suffix}"));
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let file = directory.join("recording.wav");
    Ok((directory, file))
}

/// Start one recording.
pub async fn start_recording(options: RecorderOptions<'_>) -> Result<Recording, String> {
    let environment = options.environment;
    let platform = speech_platform::current_platform_id();
    #[cfg(windows)]
    {
        if platform == PlatformId::Windows {
            let (directory, file) = temp_recording_directory()?;
            let native = crate::wasapi::start_native_recording(
                options.device.map(str::to_string),
                file.clone(),
                directory.clone(),
            );
            return match native {
                Ok(native) => Ok(Recording {
                    path: file,
                    kind: RecordingKind::Native(native),
                }),
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&directory);
                    Err(error)
                }
            };
        }
    }
    #[cfg(not(windows))]
    {
        let _ = platform;
    }
    let explicit = options
        .tool
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| env_trimmed(environment, "DSH_SPEECH_IME_RECORDER"));
    let tool = match explicit {
        Some(explicit) => {
            if explicit.contains('/') || explicit.contains('\\') {
                Some(PathBuf::from(&explicit))
            } else {
                Some(
                    find_on_path(&explicit, environment)
                        .unwrap_or_else(|| PathBuf::from(&explicit)),
                )
            }
        }
        None => ["pw-record", "parecord", "arecord"]
            .iter()
            .find_map(|name| find_on_path(name, environment)),
    };
    let Some(tool) = tool else {
        return Err(String::from(
            "speech-multi IME found no audio recorder (pw-record, parecord or arecord)",
        ));
    };
    if !executable_exists(&tool) {
        return Err(String::from(
            "speech-multi IME found no audio recorder (pw-record, parecord or arecord)",
        ));
    }
    let tool_text = tool.to_string_lossy().into_owned();
    let kind = recorder_kind(&tool_text, environment);
    let (directory, file) = temp_recording_directory()?;
    let file_text = file.to_string_lossy().into_owned();
    let args = recorder_arguments(kind, &file_text, options.device);
    let interactive = kind.is_interactive();
    let mut command = hidden_tokio_command(&tool);
    command
        .args(&args)
        .env_clear()
        .envs(environment)
        .stdin(if interactive {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if kind == RecorderKind::Macos {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&directory);
            return Err(format!(
                "speech-multi IME recorder {tool_text} could not start: {error}"
            ));
        }
    };
    let stderr = Arc::new(Mutex::new(String::new()));
    if let Some(stream) = child.stderr.take() {
        let sink = Arc::clone(&stderr);
        tokio::spawn(async move {
            read_stderr_into(stream, sink).await;
        });
    }
    if kind == RecorderKind::Macos {
        if let Some(stdout) = child.stdout.take() {
            use tokio::io::{AsyncBufReadExt as _, BufReader};
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let ready =
                tokio::time::timeout(Duration::from_millis(3_000), reader.read_line(&mut line))
                    .await;
            if !matches!(ready, Ok(Ok(count)) if count > 0 && line.contains("ready")) {
                let _ = terminate(&mut child).await;
                let captured = stderr_snapshot(&stderr);
                let _ = std::fs::remove_dir_all(&directory);
                return Err(format!(
                    "speech-multi IME recorder {tool_text} could not start{}",
                    stderr_suffix(&captured)
                ));
            }
        }
    } else {
        tokio::time::sleep(Duration::from_millis(120)).await;
        if matches!(child.try_wait(), Ok(Some(_))) {
            let captured = stderr_snapshot(&stderr);
            let _ = std::fs::remove_dir_all(&directory);
            return Err(format!(
                "speech-multi IME recorder {tool_text} exited immediately{}",
                stderr_suffix(&captured)
            ));
        }
    }
    let stdin = child.stdin.take();
    Ok(Recording {
        path: file,
        kind: RecordingKind::Child(ChildRecording {
            child,
            stdin,
            interactive,
            directory,
            stderr,
            finished: false,
            tool: tool_text,
        }),
    })
}

async fn stop_child(mut state: ChildRecording, path: &Path) -> Result<Vec<u8>, String> {
    if state.finished {
        return Err(String::from("speech-multi IME recording already finished"));
    }
    state.finished = true;
    if state.interactive {
        if let Some(mut stdin) = state.stdin.take() {
            let _ = stdin.write_all(b"stop\n").await;
            let _ = stdin.flush().await;
            drop(stdin);
        }
        if !wait_exit(&mut state.child, 5_000).await {
            terminate(&mut state.child).await;
        }
    } else {
        terminate(&mut state.child).await;
    }
    let stderr = stderr_snapshot(&state.stderr);
    let result = match tokio::fs::read(path).await {
        Ok(audio) if audio.len() >= 46 => Ok(audio),
        Ok(_) => Err(format!(
            "speech-multi IME recorder produced no audio{}",
            stderr_suffix(&stderr)
        )),
        Err(error) => Err(format!(
            "speech-multi IME recorder produced no audio{}: {error}",
            stderr_suffix(&stderr)
        )),
    };
    let _ = tokio::fs::remove_dir_all(&state.directory).await;
    if result.is_err() {
        let _ = &state.tool;
    }
    result
}

async fn cancel_child(mut state: ChildRecording) -> Result<(), String> {
    if state.finished {
        return Ok(());
    }
    state.finished = true;
    terminate(&mut state.child).await;
    let _ = tokio::fs::remove_dir_all(&state.directory).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_an_executable_on_path_and_ignores_missing_ones() {
        let directory = std::env::temp_dir().join(format!(
            "dsh-t07-path-{}-{}",
            std::process::id(),
            speech_protocol::random_hex(4).unwrap_or_default()
        ));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        let fake = directory.join("fake-recorder");
        std::fs::write(&fake, "#!/bin/sh\n").expect("write fake recorder");
        let mut environment = Environment::new();
        environment.insert(
            String::from("PATH"),
            directory.to_string_lossy().into_owned(),
        );
        assert_eq!(find_on_path("fake-recorder", &environment), Some(fake));
        assert_eq!(find_on_path("missing-recorder", &environment), None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn forwards_explicit_microphone_device_flags() {
        assert_eq!(
            recorder_arguments(RecorderKind::Wasapi, "/tmp/a.wav", Some("mic-id")),
            vec!["--device", "mic-id", "--output", "/tmp/a.wav"]
        );
        assert_eq!(
            recorder_arguments(RecorderKind::Wasapi, "/tmp/a.wav", None),
            vec!["--output", "/tmp/a.wav"]
        );
        assert_eq!(
            recorder_arguments(RecorderKind::Macos, "/tmp/a.wav", Some("coreaudio-uid")),
            vec!["--device", "coreaudio-uid", "--record", "/tmp/a.wav"]
        );
        assert_eq!(
            recorder_arguments(RecorderKind::Macos, "/tmp/a.wav", None),
            vec!["--record", "/tmp/a.wav"]
        );
        assert_eq!(
            recorder_arguments(RecorderKind::PwRecord, "/tmp/a.wav", Some("src")),
            vec![
                "--rate",
                "16000",
                "--channels",
                "1",
                "--format",
                "s16",
                "--latency",
                "20ms",
                "--container",
                "wav",
                "--target",
                "src",
                "/tmp/a.wav"
            ]
        );
    }

    #[test]
    fn parses_device_json_and_arecord_listing() {
        let json =
            r#"[{"id":" mic-1 ","label":" USB Mic ","isDefault":true},{"id":"mic-2"},{"id":""}]"#;
        let devices = parse_device_json(Some(json));
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id, "mic-1");
        assert_eq!(devices[0].label, "USB Mic");
        assert!(devices[0].is_default);
        assert_eq!(devices[1].label, "mic-2");
        assert!(!devices[1].is_default);
        let listing = "card 0: PCH [HDA Intel PCH], device 0: ALC256 Analog [ALC256 Analog]\n";
        let parsed = parse_arecord_devices(listing);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "plughw:0,0");
        assert_eq!(
            parsed[0].label,
            "HDA Intel PCH — ALC256 Analog (plughw:0,0)"
        );
    }
}
