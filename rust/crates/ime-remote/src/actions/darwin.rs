//! macOS system actions for the remote control via the InputMethodKit bridge.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use crate::actions::{
    chord::parse_chord, Environment, KeyboardPlatform, Launcher, PlatformActions,
};
use crate::platform::{needs, ready, unsupported, AccessState, AccessStep, ParsedChord};

/// macOS virtual key codes for canonical `KeyboardEvent.code` names.
pub static MACOS_KEY_CODES: LazyLock<HashMap<&'static str, u32>> = LazyLock::new(|| {
    HashMap::from([
        ("KeyA", 0),
        ("KeyS", 1),
        ("KeyD", 2),
        ("KeyF", 3),
        ("KeyH", 4),
        ("KeyG", 5),
        ("KeyZ", 6),
        ("KeyX", 7),
        ("KeyC", 8),
        ("KeyV", 9),
        ("KeyB", 11),
        ("KeyQ", 12),
        ("KeyW", 13),
        ("KeyE", 14),
        ("KeyR", 15),
        ("KeyY", 16),
        ("KeyT", 17),
        ("Digit1", 18),
        ("Digit2", 19),
        ("Digit3", 20),
        ("Digit4", 21),
        ("Digit6", 22),
        ("Digit5", 23),
        ("Equal", 24),
        ("Digit9", 25),
        ("Digit7", 26),
        ("Minus", 27),
        ("Digit8", 28),
        ("Digit0", 29),
        ("BracketRight", 30),
        ("KeyO", 31),
        ("KeyU", 32),
        ("BracketLeft", 33),
        ("KeyI", 34),
        ("KeyP", 35),
        ("Enter", 36),
        ("KeyL", 37),
        ("KeyJ", 38),
        ("Quote", 39),
        ("KeyK", 40),
        ("Semicolon", 41),
        ("Backslash", 42),
        ("Comma", 43),
        ("Slash", 44),
        ("KeyN", 45),
        ("KeyM", 46),
        ("Period", 47),
        ("Tab", 48),
        ("Space", 49),
        ("Backquote", 50),
        ("Backspace", 51),
        ("Escape", 53),
        ("CapsLock", 57),
        ("NumpadDecimal", 65),
        ("NumpadMultiply", 67),
        ("NumpadAdd", 69),
        ("NumpadDivide", 75),
        ("NumpadEnter", 76),
        ("NumpadSubtract", 78),
        ("Numpad0", 82),
        ("Numpad1", 83),
        ("Numpad2", 84),
        ("Numpad3", 85),
        ("Numpad4", 86),
        ("Numpad5", 87),
        ("Numpad6", 88),
        ("Numpad7", 89),
        ("Numpad8", 91),
        ("Numpad9", 92),
        ("F1", 122),
        ("F2", 120),
        ("F3", 99),
        ("F4", 118),
        ("F5", 96),
        ("F6", 97),
        ("F7", 98),
        ("F8", 100),
        ("F9", 101),
        ("F10", 109),
        ("F11", 103),
        ("F12", 111),
        ("F13", 105),
        ("F14", 107),
        ("F15", 113),
        ("F16", 106),
        ("F17", 64),
        ("F18", 79),
        ("F19", 80),
        ("F20", 90),
        ("PrintScreen", 105),
        ("Insert", 114),
        ("Home", 115),
        ("PageUp", 116),
        ("Delete", 117),
        ("End", 119),
        ("PageDown", 121),
        ("ArrowLeft", 123),
        ("ArrowRight", 124),
        ("ArrowDown", 125),
        ("ArrowUp", 126),
    ])
});

const MODIFIER_SHIFT: u32 = 0x0002_0000;
const MODIFIER_CTRL: u32 = 0x0004_0000;
const MODIFIER_ALT: u32 = 0x0008_0000;
const MODIFIER_META: u32 = 0x0010_0000;

/// Media keys handled by the native bridge.
pub static MACOS_MEDIA_CODES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
        ("MediaPlayPause", "MediaPlayPause"),
        ("MediaTrackNext", "MediaTrackNext"),
        ("MediaTrackPrevious", "MediaTrackPrevious"),
        ("MediaStop", "MediaStop"),
        ("AudioVolumeUp", "AudioVolumeUp"),
        ("AudioVolumeDown", "AudioVolumeDown"),
        ("AudioVolumeMute", "AudioVolumeMute"),
    ])
});

/// What the native bridge has to do for one chord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacOsKeyMapping {
    Key { key_code: u32, flags: u32 },
    Media { name: String },
}

/// Translate one parsed chord into the arguments understood by the macOS bridge.
pub fn macos_key_mapping(chord: &ParsedChord) -> Result<MacOsKeyMapping, String> {
    if let Some(name) = MACOS_MEDIA_CODES.get(chord.code.as_str()) {
        if chord.ctrl || chord.alt || chord.shift || chord.meta {
            return Err(format!(
                "macOS media keys do not take modifiers: {}",
                chord.code
            ));
        }
        return Ok(MacOsKeyMapping::Media {
            name: (*name).to_string(),
        });
    }
    let key_code = MACOS_KEY_CODES
        .get(chord.code.as_str())
        .copied()
        .ok_or_else(|| format!("the macOS injector does not support {}", chord.code))?;
    let mut flags = 0u32;
    if chord.shift {
        flags |= MODIFIER_SHIFT;
    }
    if chord.ctrl {
        flags |= MODIFIER_CTRL;
    }
    if chord.alt {
        flags |= MODIFIER_ALT;
    }
    if chord.meta {
        flags |= MODIFIER_META;
    }
    Ok(MacOsKeyMapping::Key { key_code, flags })
}

/// Locate the native executable used as the bridge.
pub fn macos_helper_path(environment: &Environment) -> Option<PathBuf> {
    for key in [
        "DSH_SPEECH_IME_MACOS_HELPER",
        "DSH_SPEECH_IME_RECORDER",
        "G9N9N_HELPER_PATH",
    ] {
        if let Some(value) = environment.get(key).map(|value| value.trim()) {
            if !value.is_empty() {
                let path = PathBuf::from(value);
                if path.exists() {
                    return Some(path);
                }
            }
        }
    }
    None
}

struct BridgeResult {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

async fn run_bridge(
    binary: &Path,
    args: &[String],
    environment: &Environment,
) -> Result<BridgeResult, String> {
    let child = speech_platform::hidden_tokio_command(binary)
        .args(args)
        .envs(environment.iter())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start the macOS action bridge: {error}"))?;
    let output = tokio::time::timeout(Duration::from_millis(5_000), child.wait_with_output())
        .await
        .map_err(|_| "the macOS action bridge timed out".to_string())?
        .map_err(|error| format!("the macOS action bridge failed: {error}"))?;
    Ok(BridgeResult {
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        code: output.status.code(),
    })
}

/// macOS keyboard injector through the IMK bridge.
pub struct MacOSKeyInjector {
    environment: Environment,
}

impl MacOSKeyInjector {
    pub fn new(environment: &Environment) -> Self {
        Self {
            environment: environment.clone(),
        }
    }

    fn helper(&self) -> Result<PathBuf, String> {
        macos_helper_path(&self.environment).ok_or_else(|| {
            "the macOS action bridge is unavailable (launch through the DSH Speech IME app)"
                .to_string()
        })
    }
}

fn default_access_step() -> AccessStep {
    AccessStep {
        label: "Grant Accessibility to DSH Speech IME in System Settings → Privacy & Security → Accessibility, then restart the input method.".to_string(),
        command: None,
        file: None,
    }
}

#[async_trait]
impl KeyboardPlatform for MacOSKeyInjector {
    async fn inject(&self, chord: &ParsedChord) -> Result<(), String> {
        let helper = self.helper()?;
        let mapping = macos_key_mapping(chord)?;
        let args = match mapping {
            MacOsKeyMapping::Key { key_code, flags } => vec![
                "--inject-key".to_string(),
                key_code.to_string(),
                flags.to_string(),
            ],
            MacOsKeyMapping::Media { name } => vec!["--inject-media".to_string(), name],
        };
        let result = run_bridge(&helper, &args, &self.environment).await?;
        if result.code != Some(0) || !result.stdout.contains("\"done\"") {
            let detail = if !result.stderr.trim().is_empty() {
                result.stderr.trim().to_string()
            } else {
                result.stdout.trim().to_string()
            };
            return Err(format!(
                "the macOS action bridge failed ({}): {detail}",
                result
                    .code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string())
            ));
        }
        Ok(())
    }

    async fn access(&self) -> AccessState {
        let Some(helper) = macos_helper_path(&self.environment) else {
            return needs(
                "the macOS action bridge is unavailable; launch through the DSH Speech IME app",
                vec![AccessStep {
                    label: "Open the InputMethodKit app from the app bundle built by ime/build-macos-package.mjs".to_string(),
                    command: None,
                    file: None,
                }],
            );
        };
        match run_bridge(&helper, &["--access".to_string()], &self.environment).await {
            Ok(result) => {
                if result.code == Some(0) {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&result.stdout) {
                        match parsed.get("state").and_then(Value::as_str) {
                            Some("ready") => return ready(),
                            Some("needs") => {
                                let steps = parsed
                                    .get("steps")
                                    .and_then(Value::as_array)
                                    .map(|steps| {
                                        steps
                                            .iter()
                                            .filter_map(|step| {
                                                step.get("label").and_then(Value::as_str).map(
                                                    |label| AccessStep {
                                                        label: label.to_string(),
                                                        command: None,
                                                        file: None,
                                                    },
                                                )
                                            })
                                            .collect::<Vec<_>>()
                                    })
                                    .filter(|steps| !steps.is_empty())
                                    .unwrap_or_else(|| vec![default_access_step()]);
                                let detail = parsed
                                    .get("detail")
                                    .and_then(Value::as_str)
                                    .unwrap_or(
                                        "macOS has not granted Accessibility to DSH Speech IME",
                                    );
                                return needs(detail, steps);
                            }
                            Some("unsupported") => return unsupported("darwin-actions"),
                            _ => {}
                        }
                    }
                }
                let suffix = if result.stderr.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", result.stderr.trim())
                };
                needs(
                    format!("the macOS Accessibility check failed{suffix}"),
                    vec![default_access_step()],
                )
            }
            Err(error) => needs(
                format!("the macOS Accessibility check could not run: {error}"),
                vec![AccessStep {
                    label: "Check the InputMethodKit bundle and its Accessibility permission, then try again.".to_string(),
                    command: None,
                    file: None,
                }],
            ),
        }
    }
}

/// Launcher using macOS `open`.
pub struct MacLauncher;

#[async_trait]
impl Launcher for MacLauncher {
    async fn open(&self, target: &str) -> Result<(), String> {
        let mut child = speech_platform::hidden_tokio_command("open")
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|error| format!("cannot start open: {error}"))?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        Ok(())
    }
}

/// Build the macOS action backend.
pub fn create_actions(environment: &Environment) -> PlatformActions {
    PlatformActions {
        platform: "darwin".to_string(),
        keyboard: Arc::new(MacOSKeyInjector::new(environment)),
        launcher: Arc::new(MacLauncher),
    }
}

/// Parse one expression to a macOS key mapping, if supported.
pub fn parse_macos_mapping(expression: &str) -> Option<MacOsKeyMapping> {
    let chord = parse_chord(expression)?;
    macos_key_mapping(&chord).ok()
}
