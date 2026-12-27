//! IME-owned settings.
//!
//! These live outside the shared machine configuration because they are the input method's own
//! choices: provider, language, hotwords, trigger key/mode, microphone and commit behaviour. The
//! plugin never reads or writes this file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use speech_protocol::PlatformId;

/// Process environment snapshot used by the helper.
pub type Environment = HashMap<String, String>;

/// Look up a variable, matching Windows' case-insensitive variable names.
#[must_use]
pub fn env_value<'a>(environment: &'a Environment, key: &str) -> Option<&'a str> {
    if let Some(value) = environment.get(key) {
        return Some(value.as_str());
    }
    environment
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
}

/// Trimmed non-empty variable value.
#[must_use]
pub fn env_trimmed(environment: &Environment, key: &str) -> Option<String> {
    env_value(environment, key)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// How a trigger source starts and stops one recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TriggerMode {
    Hold,
    Toggle,
}

impl TriggerMode {
    /// Parse the stored setting value; anything but `toggle` is `hold`.
    #[must_use]
    pub fn from_setting(value: Option<&Value>) -> Self {
        match value.and_then(Value::as_str) {
            Some("toggle") => Self::Toggle,
            _ => Self::Hold,
        }
    }

    /// Stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Toggle => "toggle",
        }
    }
}

/// Allowed bounds for the cross-platform floating microphone button size, in logical pixels.
pub const FLOATING_MIC_SIZE_MIN: u32 = 20;
/// Upper bound of the floating microphone button size.
pub const FLOATING_MIC_SIZE_MAX: u32 = 64;
/// Default floating microphone button size.
pub const FLOATING_MIC_SIZE_DEFAULT: u32 = 30;

/// Saved floating microphone coordinates in logical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FloatingMicPosition {
    pub x: i32,
    pub y: i32,
}

/// Settings owned by the system input method.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeSettings {
    /// Explicit provider id, or null to use the visible catalog's default CPU provider.
    pub provider_id: Option<String>,
    pub language: String,
    pub trigger_mode: TriggerMode,
    /// Key combination shown to the user; translated into platform keycodes by the helper.
    pub hotkey: String,
    /// Automatically commit the transcript; false shows a preview and waits for confirmation.
    pub auto_commit: bool,
    /// Queue a new utterance locally while the previous one is still transcribing.
    pub queue_utterances: bool,
    /// Side length of the floating microphone button, in logical pixels.
    pub floating_mic_size: u32,
    /// Show the floating status HUD alongside the floating microphone.
    pub hud_enabled: bool,
    /// Last user-dragged position of the floating microphone, or null for the default anchor.
    pub floating_mic_position: Option<FloatingMicPosition>,
    pub hotwords_enabled: bool,
    /// Extra terms appended to the built-in vocabulary; independent from the plugin list.
    pub hotwords: Vec<String>,
    /// Families that receive the hotword list; matches the plugin's default.
    pub hotwords_models: Vec<String>,
    /// Audio input device id (PulseAudio/PipeWire source, WASAPI id, or CoreAudio UID), or null.
    pub microphone: Option<String>,
    /// Longer recordings use the shared machine ceiling.
    pub max_recording_seconds: Option<f64>,
    /// Stop automatically after trailing silence.
    pub vad_auto_stop: bool,
}

impl Default for ImeSettings {
    fn default() -> Self {
        Self {
            provider_id: None,
            language: String::from("auto"),
            trigger_mode: TriggerMode::Hold,
            hotkey: String::from("Ctrl+Alt+Space"),
            auto_commit: true,
            queue_utterances: true,
            floating_mic_size: FLOATING_MIC_SIZE_DEFAULT,
            hud_enabled: true,
            floating_mic_position: None,
            hotwords_enabled: true,
            hotwords: Vec::new(),
            hotwords_models: vec![String::from("funasr")],
            microphone: None,
            max_recording_seconds: None,
            vad_auto_stop: false,
        }
    }
}

/// Default settings for a fresh IME install.
#[must_use]
pub fn default_ime_settings() -> ImeSettings {
    ImeSettings::default()
}

fn home_directory(environment: &Environment) -> PathBuf {
    if let Some(home) = env_trimmed(environment, "HOME") {
        return PathBuf::from(home);
    }
    if let Some(home) = env_trimmed(environment, "USERPROFILE") {
        return PathBuf::from(home);
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(".")
}

fn platform_join(platform: PlatformId, base: &Path, parts: &[&str]) -> PathBuf {
    let separator = if platform == PlatformId::Windows {
        '\\'
    } else {
        '/'
    };
    let mut text = base.to_string_lossy().into_owned();
    let is_windows_path = platform == PlatformId::Windows;
    let trim_set: &[char] = if is_windows_path {
        &['/', '\\']
    } else {
        &['/']
    };
    while text.len() > 1 && text.ends_with(trim_set) {
        text.pop();
    }
    for part in parts {
        if text.is_empty() || text == "/" || text == "\\" {
            text.push_str(part);
        } else {
            text.push(separator);
            text.push_str(part);
        }
    }
    PathBuf::from(text)
}

/// Directory holding the IME's own configuration.
#[must_use]
pub fn ime_config_directory_with(
    environment: &Environment,
    home: &Path,
    platform: PlatformId,
) -> PathBuf {
    match platform {
        PlatformId::Windows => {
            if let Some(app_data) = env_trimmed(environment, "APPDATA") {
                return platform_join(platform, Path::new(&app_data), &["dsh-speech-ime"]);
            }
            let roaming = platform_join(platform, home, &["AppData", "Roaming"]);
            platform_join(platform, &roaming, &["dsh-speech-ime"])
        }
        PlatformId::Darwin => {
            if let Some(app_support) = env_trimmed(environment, "DSH_SPEECH_IME_APP_SUPPORT") {
                return platform_join(platform, Path::new(&app_support), &["dsh-speech-ime"]);
            }
            match env_trimmed(environment, "XDG_CONFIG_HOME") {
                Some(base) => platform_join(platform, Path::new(&base), &["dsh-speech-ime"]),
                None => {
                    let base = platform_join(platform, home, &["Library", "Application Support"]);
                    platform_join(platform, &base, &["dsh-speech-ime"])
                }
            }
        }
        _ => match env_trimmed(environment, "XDG_CONFIG_HOME") {
            Some(base) => platform_join(platform, Path::new(&base), &["dsh-speech-ime"]),
            None => {
                let base = platform_join(platform, home, &[".config"]);
                platform_join(platform, &base, &["dsh-speech-ime"])
            }
        },
    }
}

/// Directory holding the IME's own configuration for this process host.
#[must_use]
pub fn ime_config_directory(environment: &Environment) -> PathBuf {
    let platform = speech_platform::current_platform_id();
    let home = home_directory(environment);
    ime_config_directory_with(environment, &home, platform)
}

/// Absolute path of the IME settings file.
#[must_use]
pub fn ime_config_path_with(
    environment: &Environment,
    home: &Path,
    platform: PlatformId,
) -> PathBuf {
    if let Some(override_path) = env_trimmed(environment, "DSH_SPEECH_IME_CONFIG") {
        return PathBuf::from(override_path);
    }
    let directory = ime_config_directory_with(environment, home, platform);
    platform_join(platform, &directory, &["config.json"])
}

/// Absolute path of the IME settings file for this process host.
#[must_use]
pub fn ime_config_path(environment: &Environment) -> PathBuf {
    let platform = speech_platform::current_platform_id();
    let home = home_directory(environment);
    ime_config_path_with(environment, &home, platform)
}

fn boolean(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        _ => fallback,
    }
}

fn floating_mic_position(value: Option<&Value>) -> Option<FloatingMicPosition> {
    let record = value?.as_object()?;
    let x = record.get("x").and_then(Value::as_f64)?;
    let y = record.get("y").and_then(Value::as_f64)?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some(FloatingMicPosition {
        x: round_i32(x),
        y: round_i32(y),
    })
}

fn round_i32(value: f64) -> i32 {
    let rounded = value.round();
    if rounded > f64::from(i32::MAX) {
        i32::MAX
    } else if rounded < f64::from(i32::MIN) {
        i32::MIN
    } else {
        rounded as i32
    }
}

fn non_empty_string(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(Value::as_str)
            .filter(|term| !term.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

fn parse_settings(parsed: &Value, path: &Path) -> Result<ImeSettings, String> {
    let Some(record) = parsed.as_object() else {
        return Err(format!(
            "speech-multi IME settings must be a JSON object: {}",
            path.display()
        ));
    };
    let defaults = ImeSettings::default();
    let provider_id = non_empty_string(record.get("providerId"));
    let trigger_mode = TriggerMode::from_setting(record.get("triggerMode"));
    let language =
        non_empty_string(record.get("language")).unwrap_or_else(|| defaults.language.clone());
    let hotkey = non_empty_string(record.get("hotkey")).unwrap_or_else(|| defaults.hotkey.clone());
    let auto_commit = boolean(record.get("autoCommit"), defaults.auto_commit);
    let queue_utterances = boolean(record.get("queueUtterances"), defaults.queue_utterances);
    let floating_mic_size = match record.get("floatingMicSize").and_then(Value::as_f64) {
        Some(value) if value.is_finite() => {
            let rounded = value.round();
            if rounded < f64::from(FLOATING_MIC_SIZE_MIN) {
                FLOATING_MIC_SIZE_MIN
            } else if rounded > f64::from(FLOATING_MIC_SIZE_MAX) {
                FLOATING_MIC_SIZE_MAX
            } else {
                rounded as u32
            }
        }
        _ => defaults.floating_mic_size,
    };
    let hud_enabled = boolean(record.get("hudEnabled"), defaults.hud_enabled);
    let floating_mic_position = floating_mic_position(record.get("floatingMicPosition"));
    let hotwords_enabled = boolean(record.get("hotwordsEnabled"), defaults.hotwords_enabled);
    let hotwords = string_list(record.get("hotwords")).unwrap_or_default();
    let hotwords_models = string_list(record.get("hotwordsModels"))
        .unwrap_or_else(|| defaults.hotwords_models.clone());
    let microphone = non_empty_string(record.get("microphone"));
    let max_recording_seconds = match record.get("maxRecordingSeconds").and_then(Value::as_f64) {
        Some(value) if value.is_finite() && value > 0.0 => Some(value),
        _ => None,
    };
    let vad_auto_stop = boolean(record.get("vadAutoStop"), defaults.vad_auto_stop);
    Ok(ImeSettings {
        provider_id,
        language,
        trigger_mode,
        hotkey,
        auto_commit,
        queue_utterances,
        floating_mic_size,
        hud_enabled,
        floating_mic_position,
        hotwords_enabled,
        hotwords,
        hotwords_models,
        microphone,
        max_recording_seconds,
        vad_auto_stop,
    })
}

/// Read the IME settings, merging missing fields over defaults.
pub async fn read_ime_settings(environment: &Environment) -> Result<ImeSettings, String> {
    let path = ime_config_path(environment);
    let raw = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ImeSettings::default());
        }
        Err(error) => return Err(error.to_string()),
    };
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
        format!(
            "speech-multi IME settings are not valid JSON: {}",
            path.display()
        )
    })?;
    parse_settings(&parsed, &path)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsFile<'a> {
    schema_version: u32,
    #[serde(flatten)]
    settings: &'a ImeSettings,
}

/// Write the IME settings atomically.
pub async fn write_ime_settings(
    settings: &ImeSettings,
    environment: &Environment,
) -> Result<(), String> {
    let path = ime_config_path(environment);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    let payload = SettingsFile {
        schema_version: 1,
        settings,
    };
    speech_protocol::write_json_atomic(&path, &payload)
        .await
        .map_err(|error| error.to_string())
}

/// Merge the built-in vocabulary with the IME's own additions.
#[must_use]
pub fn ime_hotwords(settings: &ImeSettings) -> Vec<String> {
    if !settings.hotwords_enabled {
        return Vec::new();
    }
    settings.hotwords.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queue_utterances_defaults_true_and_round_trips_camel_case() {
        let path = Path::new("config.json");
        let missing = parse_settings(&json!({}), path).expect("defaults parse");
        assert!(missing.queue_utterances);
        let disabled =
            parse_settings(&json!({"queueUtterances": false}), path).expect("disabled parse");
        assert!(!disabled.queue_utterances);
        let enabled =
            parse_settings(&json!({"queueUtterances": true}), path).expect("enabled parse");
        assert!(enabled.queue_utterances);
        let payload = serde_json::to_value(&disabled).expect("serialize");
        assert_eq!(payload["queueUtterances"].as_bool(), Some(false));
    }
}
