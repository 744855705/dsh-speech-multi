//! IME-owned remote-control settings (`remote.json`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::actions::chord::parse_chord;
use crate::address::normalize_address;
use crate::keys::RemoteKey;

/// Schema version written by this build.
pub const REMOTE_SCHEMA_VERSION: u8 = 1;

/// Input-method commands a remote key may request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteImeCommand {
    ToggleDictation,
    CancelDictation,
    ConfirmDictation,
    PrepareProvider,
    OpenSettings,
}

impl RemoteImeCommand {
    pub const ALL: [RemoteImeCommand; 5] = [
        RemoteImeCommand::ToggleDictation,
        RemoteImeCommand::CancelDictation,
        RemoteImeCommand::ConfirmDictation,
        RemoteImeCommand::PrepareProvider,
        RemoteImeCommand::OpenSettings,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RemoteImeCommand::ToggleDictation => "toggle-dictation",
            RemoteImeCommand::CancelDictation => "cancel-dictation",
            RemoteImeCommand::ConfirmDictation => "confirm-dictation",
            RemoteImeCommand::PrepareProvider => "prepare-provider",
            RemoteImeCommand::OpenSettings => "open-settings",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|command| command.as_str() == text)
    }
}

/// Media actions a remote key may request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteMediaAction {
    PlayPause,
    Next,
    Previous,
    VolumeUp,
    VolumeDown,
    Mute,
}

impl RemoteMediaAction {
    pub const ALL: [RemoteMediaAction; 6] = [
        RemoteMediaAction::PlayPause,
        RemoteMediaAction::Next,
        RemoteMediaAction::Previous,
        RemoteMediaAction::VolumeUp,
        RemoteMediaAction::VolumeDown,
        RemoteMediaAction::Mute,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RemoteMediaAction::PlayPause => "play-pause",
            RemoteMediaAction::Next => "next",
            RemoteMediaAction::Previous => "previous",
            RemoteMediaAction::VolumeUp => "volume-up",
            RemoteMediaAction::VolumeDown => "volume-down",
            RemoteMediaAction::Mute => "mute",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.as_str() == text)
    }
}

/// What one taken-over key does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RemoteAction {
    Shortcut { chord: String },
    Launch { target: String },
    Ime { command: RemoteImeCommand },
    Command { command: String },
    Media { media: RemoteMediaAction },
}

/// One HID key's policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteKeyBinding {
    pub takeover: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<RemoteAction>,
}

/// The whole remote settings document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSettings {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u8,
    pub enabled: bool,
    pub address: Option<String>,
    pub keys: BTreeMap<RemoteKey, RemoteKeyBinding>,
}

/// Validation failure for strict settings documents.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct RemoteSettingsError(pub String);

/// Fresh settings with all keys left to the system.
pub fn default_remote_settings() -> RemoteSettings {
    RemoteSettings {
        schema_version: REMOTE_SCHEMA_VERSION,
        enabled: false,
        address: None,
        keys: BTreeMap::new(),
    }
}

fn env_value(environment: &std::collections::HashMap<String, String>, key: &str) -> Option<String> {
    environment.get(key).cloned()
}

fn trimmed_env(
    environment: &std::collections::HashMap<String, String>,
    key: &str,
) -> Option<String> {
    environment
        .get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Absolute path of the IME remote settings file.
pub fn remote_config_path(
    environment: &std::collections::HashMap<String, String>,
    platform: &str,
) -> PathBuf {
    let platform = crate::platform::canonical_platform(platform);
    if let Some(override_path) = trimmed_env(environment, "DSH_SPEECH_IME_REMOTE_CONFIG") {
        return PathBuf::from(override_path);
    }
    let home = env_value(environment, "HOME")
        .filter(|value| !value.trim().is_empty())
        .or_else(|| env_value(environment, "USERPROFILE").filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| ".".to_string());
    let directory = if platform == "win32" {
        match trimmed_env(environment, "APPDATA") {
            Some(app_data) => PathBuf::from(app_data).join("dsh-speech-ime"),
            None => PathBuf::from(home)
                .join("AppData")
                .join("Roaming")
                .join("dsh-speech-ime"),
        }
    } else if platform == "darwin" {
        match trimmed_env(environment, "DSH_SPEECH_IME_APP_SUPPORT") {
            Some(app_support) => PathBuf::from(app_support).join("dsh-speech-ime"),
            None => {
                let base = match trimmed_env(environment, "XDG_CONFIG_HOME") {
                    Some(base) => PathBuf::from(base),
                    None => PathBuf::from(&home)
                        .join("Library")
                        .join("Application Support"),
                };
                base.join("dsh-speech-ime")
            }
        }
    } else {
        let base = match trimmed_env(environment, "XDG_CONFIG_HOME") {
            Some(base) => PathBuf::from(base),
            None => PathBuf::from(&home).join(".config"),
        };
        base.join("dsh-speech-ime")
    };
    directory.join("remote.json")
}

fn js_display(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn normalize_action(value: &Value) -> Option<RemoteAction> {
    let object = value.as_object()?;
    match object.get("kind").and_then(Value::as_str)? {
        "shortcut" => {
            let chord = object.get("chord").and_then(Value::as_str)?;
            parse_chord(chord)?;
            Some(RemoteAction::Shortcut {
                chord: chord.trim().to_string(),
            })
        }
        "launch" => {
            let target = object.get("target").and_then(Value::as_str)?.trim();
            if target.is_empty() {
                return None;
            }
            Some(RemoteAction::Launch {
                target: target.to_string(),
            })
        }
        "ime" => {
            let command = object.get("command").and_then(Value::as_str)?;
            Some(RemoteAction::Ime {
                command: RemoteImeCommand::parse(command)?,
            })
        }
        "command" => {
            let command = object.get("command").and_then(Value::as_str)?.trim();
            if command.is_empty() {
                return None;
            }
            Some(RemoteAction::Command {
                command: command.to_string(),
            })
        }
        "media" => {
            let media = object.get("media").and_then(Value::as_str)?;
            Some(RemoteAction::Media {
                media: RemoteMediaAction::parse(media)?,
            })
        }
        _ => None,
    }
}

fn normalize_binding(
    value: &Value,
    strict: bool,
    key: &str,
) -> Result<Option<RemoteKeyBinding>, RemoteSettingsError> {
    let Some(object) = value.as_object() else {
        if strict {
            return Err(RemoteSettingsError(format!(
                "remote key {key} must be an object"
            )));
        }
        return Ok(None);
    };
    let Some(takeover) = object.get("takeover").and_then(Value::as_bool) else {
        if strict {
            return Err(RemoteSettingsError(format!(
                "remote key {key}.takeover must be a boolean"
            )));
        }
        return Ok(None);
    };
    let mut action = None;
    if let Some(raw_action) = object.get("action") {
        match normalize_action(raw_action) {
            Some(parsed) => action = Some(parsed),
            None => {
                if strict {
                    return Err(RemoteSettingsError(format!(
                        "remote key {key}.action is invalid"
                    )));
                }
                return Ok(None);
            }
        }
    }
    if takeover && action.is_none() {
        if strict {
            return Err(RemoteSettingsError(format!(
                "remote key {key} is taken over without an action"
            )));
        }
        return Ok(None);
    }
    if !takeover && action.is_none() {
        return Ok(None);
    }
    Ok(Some(RemoteKeyBinding { takeover, action }))
}

/// Normalize a settings document.
pub fn normalize_remote_settings(
    value: &Value,
    strict: bool,
) -> Result<RemoteSettings, RemoteSettingsError> {
    let Some(object) = value.as_object() else {
        if strict {
            return Err(RemoteSettingsError(
                "remote settings must be an object".to_string(),
            ));
        }
        return Ok(default_remote_settings());
    };
    if let Some(version) = object.get("schemaVersion") {
        if version.as_i64() != Some(REMOTE_SCHEMA_VERSION as i64) {
            if strict {
                return Err(RemoteSettingsError(format!(
                    "unsupported remote settings schemaVersion: {}",
                    js_display(version)
                )));
            }
            return Ok(default_remote_settings());
        }
    }
    if strict && !object.get("enabled").is_some_and(Value::is_boolean) {
        return Err(RemoteSettingsError(
            "remote settings.enabled must be a boolean".to_string(),
        ));
    }
    let enabled = object.get("enabled") == Some(&Value::Bool(true));
    if let Some(raw_address) = object.get("address") {
        if !raw_address.is_null() && !raw_address.is_string() && strict {
            return Err(RemoteSettingsError(
                "remote settings.address must be a string or null".to_string(),
            ));
        }
    }
    let raw_address = object.get("address").and_then(Value::as_str);
    let address = normalize_address(raw_address);
    if strict && raw_address.is_some() && address.is_none() {
        if let Some(raw) = raw_address {
            return Err(RemoteSettingsError(format!(
                "invalid remote address: {raw}"
            )));
        }
    }
    let mut keys = BTreeMap::new();
    if let Some(raw_keys) = object.get("keys") {
        let Some(key_map) = raw_keys.as_object() else {
            if strict {
                return Err(RemoteSettingsError(
                    "remote settings.keys must be an object".to_string(),
                ));
            }
            return Ok(RemoteSettings {
                schema_version: REMOTE_SCHEMA_VERSION,
                enabled,
                address,
                keys,
            });
        };
        for (key_name, raw_binding) in key_map {
            let Some(key) = RemoteKey::parse(key_name) else {
                if strict {
                    return Err(RemoteSettingsError(format!(
                        "unknown remote key: {key_name}"
                    )));
                }
                continue;
            };
            if let Some(binding) = normalize_binding(raw_binding, strict, key_name)? {
                keys.insert(key, binding);
            }
        }
    }
    Ok(RemoteSettings {
        schema_version: REMOTE_SCHEMA_VERSION,
        enabled,
        address,
        keys,
    })
}

/// Strictly validate settings received from the settings page.
pub fn validate_remote_settings(value: &Value) -> Result<RemoteSettings, RemoteSettingsError> {
    normalize_remote_settings(value, true)
}

/// Read the remote settings. Missing files use the disabled defaults; malformed
/// fields are ignored so a hand-edited file cannot break the IME's hotkey path.
pub async fn read_remote_settings(
    environment: &std::collections::HashMap<String, String>,
) -> Result<RemoteSettings, RemoteSettingsError> {
    let path = remote_config_path(environment, std::env::consts::OS);
    match tokio::fs::read_to_string(&path).await {
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(parsed) => normalize_remote_settings(&parsed, false),
            Err(error) => Err(RemoteSettingsError(format!(
                "remote settings are not valid JSON: {} ({error})",
                path.display()
            ))),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(default_remote_settings()),
        Err(error) => Err(RemoteSettingsError(format!(
            "cannot read remote settings {}: {error}",
            path.display()
        ))),
    }
}

/// Read settings for an explicit platform (used by tests and cross-host probes).
pub async fn read_remote_settings_for(
    environment: &std::collections::HashMap<String, String>,
    platform: &str,
) -> Result<RemoteSettings, RemoteSettingsError> {
    let path = remote_config_path(environment, platform);
    match tokio::fs::read_to_string(&path).await {
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(parsed) => normalize_remote_settings(&parsed, false),
            Err(error) => Err(RemoteSettingsError(format!(
                "remote settings are not valid JSON: {} ({error})",
                path.display()
            ))),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(default_remote_settings()),
        Err(error) => Err(RemoteSettingsError(format!(
            "cannot read remote settings {}: {error}",
            path.display()
        ))),
    }
}

/// Persist settings atomically.
pub async fn write_remote_settings(
    settings: &RemoteSettings,
    environment: &std::collections::HashMap<String, String>,
) -> Result<(), RemoteSettingsError> {
    write_remote_settings_for(settings, environment, std::env::consts::OS).await
}

/// Persist settings for an explicit platform.
pub async fn write_remote_settings_for(
    settings: &RemoteSettings,
    environment: &std::collections::HashMap<String, String>,
    platform: &str,
) -> Result<(), RemoteSettingsError> {
    let path = remote_config_path(environment, platform);
    let document = Value::Object({
        let mut map = Map::new();
        map.insert(
            "schemaVersion".to_string(),
            Value::from(REMOTE_SCHEMA_VERSION),
        );
        map.insert("enabled".to_string(), Value::from(settings.enabled));
        map.insert(
            "address".to_string(),
            match &settings.address {
                Some(address) => Value::from(address.clone()),
                None => Value::Null,
            },
        );
        let keys = serde_json::to_value(&settings.keys)
            .map_err(|error| RemoteSettingsError(error.to_string()))?;
        map.insert("keys".to_string(), keys);
        map
    });
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&document)
            .map_err(|error| RemoteSettingsError(error.to_string()))?
    );
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|error| {
            RemoteSettingsError(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), stamp));
    if let Err(error) = tokio::fs::write(&temporary, text).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(RemoteSettingsError(format!(
            "cannot write {}: {error}",
            temporary.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            tokio::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).await;
    }
    if let Err(error) = tokio::fs::rename(&temporary, &path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(RemoteSettingsError(format!(
            "cannot replace {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

/// Whether a key is taken over in a settings document.
pub fn is_taken_over(settings: &RemoteSettings, key: RemoteKey) -> bool {
    settings
        .keys
        .get(&key)
        .is_some_and(|binding| binding.takeover)
}
