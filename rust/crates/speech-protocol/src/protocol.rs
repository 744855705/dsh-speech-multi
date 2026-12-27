//! Wire types for the provider backend's local IPC (ENGINE_PROTOCOL_VERSION = 1).

use std::path::{Path, PathBuf};

use serde::de::{DeserializeOwned, Error as DeError};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::platform::PlatformId;

/// Protocol revision; a client refuses a backend that speaks another one.
pub const ENGINE_PROTOCOL_VERSION: u32 = 1;

/// Maximum Unix domain socket path bytes before falling back to a short temp path.
const MAX_UNIX_SOCKET_BYTES: usize = 96;

/// Client role reported in the handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineClientRole {
    Plugin,
    Ime,
    Test,
}

/// Derive the socket address and lock/token paths for one provider backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineEndpoint {
    pub data_root: PathBuf,
    pub provider_id: String,
    pub hash: String,
    pub run_directory: PathBuf,
    pub address: String,
    pub lock_path: PathBuf,
    pub log_path: PathBuf,
}

/// Resolve the stable endpoint of one (dataRoot, providerId) backend.
#[must_use]
pub fn engine_endpoint(
    data_root: impl AsRef<Path>,
    provider_id: &str,
    platform: PlatformId,
) -> EngineEndpoint {
    let data_root = data_root.as_ref();
    let data_root_text = data_root.to_string_lossy();
    let mut hasher = Sha256::new();
    hasher.update(data_root_text.as_bytes());
    hasher.update([0u8]);
    hasher.update(provider_id.as_bytes());
    let digest = hasher.finalize();
    let hash = hex_prefix(&digest, 12);
    let run_directory = data_root.join("run");
    let address = if platform.is_windows() {
        format!(r"\\.\pipe\dsh-speech-{hash}")
    } else {
        unix_socket_address(&run_directory, &hash)
    };
    let lock_path = run_directory.join(format!("{hash}.lock"));
    let sanitized: String = provider_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let log_path = data_root
        .join("logs")
        .join(format!("engine-{sanitized}.log"));
    EngineEndpoint {
        data_root: data_root.to_path_buf(),
        provider_id: provider_id.to_string(),
        hash,
        run_directory,
        address,
        lock_path,
        log_path,
    }
}

fn hex_prefix(bytes: &[u8], count: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(count * 2);
    for byte in bytes.iter().take(count) {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    text
}

fn unix_socket_address(run_directory: &Path, hash: &str) -> String {
    let preferred = run_directory.join(format!("{hash}.sock"));
    let preferred_text = preferred.to_string_lossy();
    if preferred_text.len() <= MAX_UNIX_SOCKET_BYTES {
        return preferred_text.into_owned();
    }
    let uid = current_uid_text();
    let short_name = format!("{}.sock", &hash[..16]);
    let from_tmp = std::env::temp_dir()
        .join(format!("dsh-e-{uid}"))
        .join(&short_name);
    let from_tmp_text = from_tmp.to_string_lossy();
    if from_tmp_text.len() <= MAX_UNIX_SOCKET_BYTES {
        return from_tmp_text.into_owned();
    }
    Path::new("/tmp")
        .join(format!("dsh-e-{uid}"))
        .join(short_name)
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn current_uid_text() -> String {
    // SAFETY: getuid takes no pointers and always returns the calling process's real user id.
    unsafe { libc::getuid() }.to_string()
}

#[cfg(not(unix))]
fn current_uid_text() -> String {
    String::from("user")
}

/// A request after id assignment (or the hello handshake itself).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EngineRequest {
    Hello {
        id: u64,
        token: String,
        protocol: u32,
        #[serde(default, rename = "clientId", skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<EngineClientRole>,
    },
    Status {
        id: u64,
    },
    Prepare {
        id: u64,
    },
    /// Cancel in-flight model preparation; cancelling a transcription uses `Abort`.
    Cancel {
        id: u64,
    },
    /// Cancel the in-flight request whose id is `target` on this connection (idempotent).
    Abort {
        id: u64,
        target: u64,
    },
    Unload {
        id: u64,
    },
    Subscribe {
        id: u64,
    },
    Shutdown {
        id: u64,
    },
    Transcribe {
        id: u64,
        audio: String,
        language: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hotwords: Option<Vec<String>>,
    },
}

/// Error carried by a failed response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Successful or failed response to one request.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineResponse {
    Ok { id: u64, result: Option<Value> },
    Error { id: u64, error: EngineError },
}

impl Serialize for EngineResponse {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Ok { id, result } => {
                let fields = usize::from(result.is_some()) + 3;
                let mut state = serializer.serialize_struct("EngineResponse", fields)?;
                state.serialize_field("type", "response")?;
                state.serialize_field("id", id)?;
                state.serialize_field("ok", &true)?;
                if let Some(result) = result {
                    state.serialize_field("result", result)?;
                }
                state.end()
            }
            Self::Error { id, error } => {
                let mut state = serializer.serialize_struct("EngineResponse", 4)?;
                state.serialize_field("type", "response")?;
                state.serialize_field("id", id)?;
                state.serialize_field("ok", &false)?;
                state.serialize_field("error", error)?;
                state.end()
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum RawResponse {
    Response {
        id: u64,
        ok: bool,
        #[serde(default)]
        result: Option<Value>,
        #[serde(default)]
        error: Option<EngineError>,
    },
}

impl<'de> Deserialize<'de> for EngineResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match RawResponse::deserialize(deserializer)? {
            RawResponse::Response {
                id,
                ok,
                result,
                error,
            } => {
                if ok {
                    Ok(Self::Ok { id, result })
                } else {
                    let error = error.ok_or_else(|| {
                        D::Error::custom("response with ok=false is missing error")
                    })?;
                    Ok(Self::Error { id, error })
                }
            }
        }
    }
}

/// Server-pushed event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EngineEvent {
    Event { event: String, data: Value },
}

/// Handshake result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    pub protocol: u32,
    pub provider_id: String,
    pub engine_version: String,
    pub capabilities: Vec<String>,
}

/// Result of a status request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResult {
    pub provider_id: String,
    pub preparation: Value,
    pub busy: bool,
    pub preparing: bool,
}

/// Result of a transcription request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscribeResult {
    pub text: String,
    pub audio_seconds: f64,
    pub inference_seconds: f64,
}

/// Complete messages decoded from one read plus the unconsumed remainder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedMessages<T> {
    pub messages: Vec<T>,
    pub rest: String,
}

/// Encode one line-delimited message.
pub fn encode_message<T: Serialize + ?Sized>(message: &T) -> Result<String, serde_json::Error> {
    let mut line = serde_json::to_string(message)?;
    line.push('\n');
    Ok(line)
}

/// Extract complete newline-delimited messages from a growing buffer.
pub fn decode_messages<T: DeserializeOwned>(
    buffer: &str,
) -> Result<DecodedMessages<T>, serde_json::Error> {
    let mut messages = Vec::new();
    let mut start = 0usize;
    while let Some(relative) = buffer[start..].find('\n') {
        let end = start + relative;
        let line = buffer[start..end].trim();
        start = end + 1;
        if line.is_empty() {
            continue;
        }
        messages.push(serde_json::from_str(line)?);
    }
    Ok(DecodedMessages {
        messages,
        rest: buffer[start..].to_string(),
    })
}
