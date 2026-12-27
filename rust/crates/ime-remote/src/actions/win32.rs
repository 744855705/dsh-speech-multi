//! Windows system actions: SendInput through the native helper and ShellExecuteW launches.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;

use crate::actions::{
    chord::parse_chord, Environment, KeyboardPlatform, Launcher, PlatformActions,
};
use crate::platform::win32::helper_process::{
    windows_remote_helper_path, windows_remote_helper_problem,
};
use crate::platform::{needs, ready, AccessState, AccessStep, ParsedChord};

/// Windows virtual-key codes for the canonical `KeyboardEvent.code` names.
pub static WINDOWS_VK_CODES: LazyLock<HashMap<&'static str, u32>> = LazyLock::new(|| {
    HashMap::from([
        ("Escape", 0x1b),
        ("Digit1", 0x31),
        ("Digit2", 0x32),
        ("Digit3", 0x33),
        ("Digit4", 0x34),
        ("Digit5", 0x35),
        ("Digit6", 0x36),
        ("Digit7", 0x37),
        ("Digit8", 0x38),
        ("Digit9", 0x39),
        ("Digit0", 0x30),
        ("Minus", 0xbd),
        ("Equal", 0xbb),
        ("Backspace", 0x08),
        ("Tab", 0x09),
        ("KeyQ", 0x51),
        ("KeyW", 0x57),
        ("KeyE", 0x45),
        ("KeyR", 0x52),
        ("KeyT", 0x54),
        ("KeyY", 0x59),
        ("KeyU", 0x55),
        ("KeyI", 0x49),
        ("KeyO", 0x4f),
        ("KeyP", 0x50),
        ("BracketLeft", 0xdb),
        ("BracketRight", 0xdd),
        ("Enter", 0x0d),
        ("ControlLeft", 0xa2),
        ("KeyA", 0x41),
        ("KeyS", 0x53),
        ("KeyD", 0x44),
        ("KeyF", 0x46),
        ("KeyG", 0x47),
        ("KeyH", 0x48),
        ("KeyJ", 0x4a),
        ("KeyK", 0x4b),
        ("KeyL", 0x4c),
        ("Semicolon", 0xba),
        ("Quote", 0xde),
        ("Backquote", 0xc0),
        ("ShiftLeft", 0xa0),
        ("Backslash", 0xdc),
        ("KeyZ", 0x5a),
        ("KeyX", 0x58),
        ("KeyC", 0x43),
        ("KeyV", 0x56),
        ("KeyB", 0x42),
        ("KeyN", 0x4e),
        ("KeyM", 0x4d),
        ("Comma", 0xbc),
        ("Period", 0xbe),
        ("Slash", 0xbf),
        ("ShiftRight", 0xa1),
        ("AltLeft", 0xa4),
        ("Space", 0x20),
        ("CapsLock", 0x14),
        ("F1", 0x70),
        ("F2", 0x71),
        ("F3", 0x72),
        ("F4", 0x73),
        ("F5", 0x74),
        ("F6", 0x75),
        ("F7", 0x76),
        ("F8", 0x77),
        ("F9", 0x78),
        ("F10", 0x79),
        ("F11", 0x7a),
        ("F12", 0x7b),
        ("F13", 0x7c),
        ("F14", 0x7d),
        ("F15", 0x7e),
        ("F16", 0x7f),
        ("F17", 0x80),
        ("F18", 0x81),
        ("F19", 0x82),
        ("F20", 0x83),
        ("F21", 0x84),
        ("F22", 0x85),
        ("F23", 0x86),
        ("F24", 0x87),
        ("Numpad0", 0x60),
        ("Numpad1", 0x61),
        ("Numpad2", 0x62),
        ("Numpad3", 0x63),
        ("Numpad4", 0x64),
        ("Numpad5", 0x65),
        ("Numpad6", 0x66),
        ("Numpad7", 0x67),
        ("Numpad8", 0x68),
        ("Numpad9", 0x69),
        ("NumpadMultiply", 0x6a),
        ("NumpadAdd", 0x6b),
        ("NumpadSubtract", 0x6d),
        ("NumpadDecimal", 0x6e),
        ("NumpadDivide", 0x6f),
        ("NumpadEnter", 0x0d),
        ("Home", 0x24),
        ("ArrowUp", 0x26),
        ("PageUp", 0x21),
        ("ArrowLeft", 0x25),
        ("ArrowRight", 0x27),
        ("End", 0x23),
        ("ArrowDown", 0x28),
        ("PageDown", 0x22),
        ("Insert", 0x2d),
        ("Delete", 0x2e),
        ("AudioVolumeMute", 0xad),
        ("AudioVolumeDown", 0xae),
        ("AudioVolumeUp", 0xaf),
        ("MediaTrackNext", 0xb0),
        ("MediaTrackPrevious", 0xb1),
        ("MediaStop", 0xb2),
        ("MediaPlayPause", 0xb3),
        ("Pause", 0x13),
        ("PrintScreen", 0x2c),
        ("MetaLeft", 0x5b),
        ("MetaRight", 0x5c),
        ("ContextMenu", 0x5d),
        ("AltRight", 0xa5),
        ("ControlRight", 0xa3),
    ])
});

fn modifier_vk(name: &str) -> Option<u32> {
    match name {
        "ctrl" => WINDOWS_VK_CODES.get("ControlLeft").copied(),
        "alt" => WINDOWS_VK_CODES.get("AltLeft").copied(),
        "shift" => WINDOWS_VK_CODES.get("ShiftLeft").copied(),
        "meta" => WINDOWS_VK_CODES.get("MetaLeft").copied(),
        _ => None,
    }
}

/// Translate one chord to the VK codes passed to the helper.
pub fn windows_virtual_key_codes(chord: &ParsedChord) -> Result<Vec<u32>, String> {
    let key = WINDOWS_VK_CODES
        .get(chord.code.as_str())
        .copied()
        .ok_or_else(|| format!("the Windows injector does not support {}", chord.code))?;
    let mut codes = Vec::new();
    for (name, enabled) in [
        ("ctrl", chord.ctrl),
        ("alt", chord.alt),
        ("shift", chord.shift),
        ("meta", chord.meta),
    ] {
        if enabled {
            if let Some(code) = modifier_vk(name) {
                codes.push(code);
            }
        }
    }
    codes.push(key);
    Ok(codes)
}

/// Parse one expression to Windows virtual-key codes.
pub fn parse_windows_codes(expression: &str) -> Option<Vec<u32>> {
    let chord = parse_chord(expression)?;
    windows_virtual_key_codes(&chord).ok()
}

/// Standard base64 encoder (used for the UTF-16LE PowerShell command).
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index] as u32;
        let second = bytes.get(index + 1).copied().map(u32::from);
        let third = bytes.get(index + 2).copied().map(u32::from);
        let triple = (first << 16) | (second.unwrap_or(0) << 8) | third.unwrap_or(0);
        out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if second.is_some() {
            out.push(ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if third.is_some() {
            out.push(ALPHABET[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        index += 3;
    }
    out
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Legacy encoded arguments kept for callers and tests; production paths use ShellExecuteW.
pub fn powershell_launch_args(target: &str) -> Vec<String> {
    let literal = target.replace('\'', "''");
    let script = format!("Start-Process -FilePath '{literal}'");
    let encoded = base64_encode(&utf16le(&script));
    vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-WindowStyle".to_string(),
        "Hidden".to_string(),
        "-EncodedCommand".to_string(),
        encoded,
    ]
}

/// One-shot helper keeping only the standard streams.
async fn run_injector(
    helper: &std::path::Path,
    args: &[String],
    environment: &Environment,
) -> Result<String, String> {
    let mut command = speech_platform::hidden_tokio_command(helper);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .envs(environment.iter())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|error| format!("cannot start the Windows helper: {error}"))?;
    let output = tokio::time::timeout(Duration::from_millis(5_000), child.wait_with_output())
        .await
        .map_err(|_| "the Windows injector timed out".to_string())?
        .map_err(|error| format!("the Windows injector failed: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if output.status.success() && stdout.contains("\"done\"") {
        Ok(stdout)
    } else {
        let code = output
            .status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_string());
        let detail = if !stderr.is_empty() {
            stderr
        } else {
            stdout.trim().to_string()
        };
        Err(format!("the Windows injector failed ({code}): {detail}"))
    }
}

/// Windows keyboard injector using the native helper.
pub struct WindowsKeyInjector {
    environment: Environment,
}

impl WindowsKeyInjector {
    pub fn new(environment: &Environment) -> Self {
        Self {
            environment: environment.clone(),
        }
    }
}

#[async_trait]
impl KeyboardPlatform for WindowsKeyInjector {
    async fn inject(&self, chord: &ParsedChord) -> Result<(), String> {
        let helper = windows_remote_helper_path(&self.environment).ok_or_else(|| {
            windows_remote_helper_problem(&self.environment)
                .unwrap_or_else(|| "the Windows remote helper is unavailable".to_string())
        })?;
        let codes = windows_virtual_key_codes(chord)?;
        let mut args = vec!["inject".to_string()];
        args.extend(codes.iter().map(u32::to_string));
        run_injector(&helper, &args, &self.environment)
            .await
            .map(|_| ())
    }

    async fn access(&self) -> AccessState {
        if let Some(problem) = windows_remote_helper_problem(&self.environment) {
            return needs(
                problem,
                vec![AccessStep {
                    label: "Build the g9n9n-helper CMake target on Windows, then check again"
                        .to_string(),
                    command: None,
                    file: None,
                }],
            );
        }
        ready()
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn shell_open_target(target: &str) -> Result<(), String> {
    use std::ffi::c_void;

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            window: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }

    let wide = |text: &str| -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    };
    let operation = wide("open");
    let file = wide(target);
    // SAFETY: both wide strings are null-terminated and outlive this call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if result > 32 {
        Ok(())
    } else {
        Err(format!(
            "ShellExecuteW could not open the target (code {result})"
        ))
    }
}

#[cfg(not(windows))]
fn shell_open_target(_target: &str) -> Result<(), String> {
    Err(String::from(
        "opening a Windows target is only available on Windows",
    ))
}

/// Launcher opening targets through ShellExecuteW on Windows.
pub struct WindowsLauncher {
    environment: Environment,
}

impl WindowsLauncher {
    pub fn new(environment: &Environment) -> Self {
        Self {
            environment: environment.clone(),
        }
    }
}

#[async_trait]
impl Launcher for WindowsLauncher {
    async fn open(&self, target: &str) -> Result<(), String> {
        // ShellExecuteW inherits the current process environment.
        let _ = &self.environment;
        shell_open_target(target)
    }
}

/// Build the Windows action backend.
pub fn create_actions(environment: &Environment) -> PlatformActions {
    PlatformActions {
        platform: "win32".to_string(),
        keyboard: Arc::new(WindowsKeyInjector::new(environment)),
        launcher: Arc::new(WindowsLauncher::new(environment)),
    }
}
