//! macOS system shortcut conflicts for the IME voice hotkey.
//!
//! macOS handles its symbolic shortcuts (System Settings -> Keyboard -> Keyboard Shortcuts, stored
//! in `com.apple.symbolichotkeys`) before an event tap or an active InputMethodKit controller sees
//! the key. The app cannot override them, so it detects a matching enabled shortcut and guides the
//! user to disable it instead of silently failing.

use serde_json::Value;

use crate::hotkey_spec::darwin_hotkey_spec;
use crate::settings::Environment;

const SHIFT: i64 = 0x0002_0000;
const CTRL: i64 = 0x0004_0000;
const ALT: i64 = 0x0008_0000;
const META: i64 = 0x0010_0000;
const MODIFIER_MASK: i64 = SHIFT | CTRL | ALT | META;

/// One enabled keyboard symbolic shortcut from macOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DarwinSystemHotkey {
    pub id: u64,
    pub name: String,
    pub key_code: i64,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// A configured IME hotkey that macOS consumes before the IME can see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DarwinHotkeyConflict {
    pub id: u64,
    pub name: String,
    pub chord: String,
}

/// Human-readable names for the symbolic shortcuts relevant to dictation.
#[must_use]
pub fn symbolic_hotkey_name(id: u64) -> String {
    match id {
        60 => String::from("选择上一个输入源"),
        61 => String::from("在输入菜单中切换到下一个输入源"),
        64 | 65 => String::from("显示聚焦搜索"),
        other => format!("系统快捷键 #{other}"),
    }
}

fn json_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn parse_integer(text: &str) -> Option<i64> {
    let value = text.trim().parse::<f64>().ok()?;
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    if value > i64::MAX as f64 || value < i64::MIN as f64 {
        return None;
    }
    Some(value as i64)
}

fn is_enabled(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(number)) => number.as_f64() == Some(1.0),
        Some(Value::String(text)) => text.trim() == "1",
        _ => false,
    }
}

/// Extract the enabled symbolic keyboard shortcuts from the parsed plist JSON.
#[must_use]
pub fn parse_darwin_symbolic_hotkeys(value: &Value) -> Vec<DarwinSystemHotkey> {
    let Some(root) = value.as_object() else {
        return Vec::new();
    };
    let raw_entries = match root.get("AppleSymbolicHotKeys") {
        Some(Value::Object(entries)) => entries,
        _ => root,
    };
    let mut entries = Vec::new();
    for (raw_id, raw_entry) in raw_entries {
        let Some(id) = parse_integer(raw_id) else {
            continue;
        };
        let Some(entry) = raw_entry.as_object() else {
            continue;
        };
        if !is_enabled(entry.get("enabled")) {
            continue;
        }
        let Some(value) = entry.get("value").and_then(Value::as_object) else {
            continue;
        };
        let Some(parameters) = value.get("parameters").and_then(Value::as_array) else {
            continue;
        };
        if parameters.len() < 3 {
            continue;
        }
        let Some(key_code) = json_number(parameters.get(1)) else {
            continue;
        };
        let Some(flags_number) = json_number(parameters.get(2)) else {
            continue;
        };
        if key_code.fract() != 0.0 || !flags_number.is_finite() {
            continue;
        }
        let flags = flags_number as i64;
        let Ok(id) = u64::try_from(id) else {
            continue;
        };
        entries.push(DarwinSystemHotkey {
            id,
            name: symbolic_hotkey_name(id),
            key_code: key_code as i64,
            shift: flags & SHIFT != 0,
            ctrl: flags & CTRL != 0,
            alt: flags & ALT != 0,
            meta: flags & META != 0,
        });
    }
    entries
}

/// Return the enabled system shortcut that consumes the configured chord, if any.
#[must_use]
pub fn darwin_system_hotkey_conflict(
    hotkey: &str,
    symbolic: Option<&Value>,
) -> Option<DarwinHotkeyConflict> {
    let spec = darwin_hotkey_spec(hotkey)?;
    let symbolic = symbolic?;
    let wanted = flags_of(spec.shift, spec.ctrl, spec.alt, spec.meta);
    for entry in parse_darwin_symbolic_hotkeys(symbolic) {
        if entry.key_code != i64::from(spec.key_code) {
            continue;
        }
        let flags = flags_of(entry.shift, entry.ctrl, entry.alt, entry.meta);
        if flags & MODIFIER_MASK != wanted {
            continue;
        }
        return Some(DarwinHotkeyConflict {
            id: entry.id,
            name: entry.name,
            chord: hotkey.trim().to_string(),
        });
    }
    None
}

fn flags_of(shift: bool, ctrl: bool, alt: bool, meta: bool) -> i64 {
    let mut flags = 0;
    if shift {
        flags |= SHIFT;
    }
    if ctrl {
        flags |= CTRL;
    }
    if alt {
        flags |= ALT;
    }
    if meta {
        flags |= META;
    }
    flags
}

/// Read the current user's symbolic shortcuts; null when the plist is unavailable.
#[must_use]
pub fn read_darwin_symbolic_hotkeys(environment: &Environment) -> Option<Value> {
    #[cfg(target_os = "macos")]
    {
        use std::path::PathBuf;
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        use crate::settings::env_trimmed;

        let home = env_trimmed(environment, "HOME")
            .or_else(|| std::env::var("HOME").ok())
            .map(PathBuf::from)?;
        let file = home
            .join("Library")
            .join("Preferences")
            .join("com.apple.symbolichotkeys.plist");
        if !file.exists() {
            return None;
        }
        let mut child = speech_platform::hidden_command("plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&file)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + Duration::from_millis(2_000);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    let output = child.wait_with_output().ok()?;
                    let text = String::from_utf8_lossy(&output.stdout).into_owned();
                    return serde_json::from_str(&text).ok();
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = environment;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_enabled_matching_symbolic_shortcut() {
        let symbolic = json!({
            "AppleSymbolicHotKeys": {
                "60": {
                    "enabled": true,
                    "value": { "parameters": [32, 49, 524288] }
                },
                "61": {
                    "enabled": 1,
                    "value": { "parameters": [32, 49, 0] }
                },
                "64": {
                    "enabled": false,
                    "value": { "parameters": [32, 49, 1048576] }
                }
            }
        });
        let entries = parse_darwin_symbolic_hotkeys(&symbolic);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "选择上一个输入源");
        assert!(entries[0].alt);
        let conflict = darwin_system_hotkey_conflict("Option+Space", Some(&symbolic));
        assert_eq!(
            conflict,
            Some(DarwinHotkeyConflict {
                id: 60,
                name: String::from("选择上一个输入源"),
                chord: String::from("Option+Space"),
            })
        );
        assert_eq!(
            darwin_system_hotkey_conflict("Ctrl+Alt+Space", Some(&symbolic)),
            None
        );
        assert_eq!(darwin_system_hotkey_conflict("Option+Space", None), None);
    }
}
