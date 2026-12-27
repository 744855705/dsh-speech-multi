//! Platform contract shared by every transport implementation.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub mod darwin;
pub mod linux;
pub mod win32;

/// One parsed chord.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedChord {
    /// `KeyboardEvent.code` spelling, e.g. `Space`, `KeyA`, `ArrowUp`.
    pub code: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// The shared event shape of the host/page stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum HostEvent {
    Voice {
        episode: u64,
    },
    Transcribing {
        episode: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<TranscribingPhase>,
    },
    VoiceEmpty {
        episode: u64,
    },
    TextReady {
        episode: u64,
        seconds: f64,
    },
    TextFailed {
        episode: u64,
        reason: TranscriptFailure,
    },
    Key {
        key: String,
        edge: EdgeKind,
    },
    Ping,
    VoiceKey,
    Status {
        #[serde(skip_serializing_if = "Option::is_none")]
        connected: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        keys: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        key_path: Option<KeyPath>,
    },
}

use crate::keys::EdgeKind;

/// What a press produced no text because of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TranscriptFailure {
    Unavailable,
    NotReady,
    Empty,
    Timeout,
    Failed,
}

/// Recognizer loading vs active recognition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TranscribingPhase {
    Waking,
    Recognizing,
}

/// How a key report reached the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyPath {
    Hid,
    Log,
    Etw,
}

impl KeyPath {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyPath::Hid => "hid",
            KeyPath::Log => "log",
            KeyPath::Etw => "etw",
        }
    }
}

/// A file the settings page offers for download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessFile {
    pub href: String,
    pub name: String,
    pub hint: String,
}

/// One instruction the settings page renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessStep {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<AccessFile>,
}

/// The four answers a permission probe can give.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessStatus {
    Ready,
    Needs,
    Unsupported,
    Unknown,
}

/// What the settings page is told about this platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessState {
    pub state: AccessStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<AccessStep>>,
}

/// Nothing to do.
pub fn ready() -> AccessState {
    AccessState {
        state: AccessStatus::Ready,
        detail: None,
        steps: None,
    }
}

/// Build a state that asks the user to do something.
pub fn needs(detail: impl Into<String>, steps: Vec<AccessStep>) -> AccessState {
    AccessState {
        state: AccessStatus::Needs,
        detail: Some(detail.into()),
        steps: Some(steps),
    }
}

/// Describe a platform this build has no backend for.
pub fn unsupported(platform: &str) -> AccessState {
    let platform = canonical_platform(platform);
    let name = match platform {
        "darwin" => "macOS".to_string(),
        "win32" => "Windows".to_string(),
        "linux" => "Linux".to_string(),
        other => other.to_string(),
    };
    AccessState {
        state: AccessStatus::Unsupported,
        detail: Some(format!("the {name} backend is not implemented yet")),
        steps: None,
    }
}

/// Whether the system still hands media keys to a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKeyState {
    On,
    Off,
}

/// The state and command of a system media-key switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaKeyInfo {
    pub state: MediaKeyState,
    pub command: String,
}

#[async_trait]
pub trait MediaKeySwitch: Send + Sync {
    async fn describe(&self) -> Option<MediaKeyInfo>;
}

/// One remote that the host has seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub address: String,
    pub name: String,
    pub path: String,
}

/// Which remote actually delivered one frame or report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFrameSource {
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

impl RemoteFrameSource {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            channel: None,
        }
    }

    pub fn with_channel(address: impl Into<String>, channel: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            channel: Some(channel.into()),
        }
    }
}

/// One open ATVV conversation.
#[async_trait]
pub trait VoiceTransport: Send + Sync {
    fn write(&self, data: &[u8]) -> bool;
    async fn ended(&self);
    fn close(&self);
}

/// One open raw-report stream.
#[async_trait]
pub trait KeyTransport: Send + Sync {
    fn path(&self) -> &str;
    async fn ended(&self);
    fn close(&self);
}

/// Callback receiving notifications for a voice transport.
pub type FrameCallback = Arc<dyn Fn(&[u8], Option<&RemoteFrameSource>) + Send + Sync>;
/// Callback receiving key-path changes.
pub type PathCallback = Arc<dyn Fn(KeyPath) + Send + Sync>;
/// Callback reporting a silent key path.
pub type SilentCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// A link transition reported by a transport that reconnects in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEvent {
    Ended,
    Ready,
}

/// Callback receiving link transitions for a voice transport.
pub type LinkEventCallback = Arc<dyn Fn(LinkEvent) + Send + Sync>;

#[derive(Clone)]
pub struct VoiceHandlers {
    pub on_frame: FrameCallback,
    pub on_link_event: Option<LinkEventCallback>,
}

impl VoiceHandlers {
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(&[u8], Option<&RemoteFrameSource>) + Send + Sync + 'static,
    {
        Self {
            on_frame: Arc::new(handler),
            on_link_event: None,
        }
    }

    pub fn with_link_event<F>(mut self, handler: F) -> Self
    where
        F: Fn(LinkEvent) + Send + Sync + 'static,
    {
        self.on_link_event = Some(Arc::new(handler));
        self
    }

    pub fn emit(&self, data: &[u8], source: Option<&RemoteFrameSource>) {
        (self.on_frame)(data, source);
    }

    pub fn emit_link_event(&self, event: LinkEvent) {
        if let Some(on_link_event) = &self.on_link_event {
            on_link_event(event);
        }
    }
}

/// Callbacks for one open key stream.
#[derive(Clone)]
pub struct KeyHandlers {
    pub on_report: FrameCallback,
    pub on_path: Option<PathCallback>,
    pub on_silent: Option<SilentCallback>,
}

impl KeyHandlers {
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(&[u8], Option<&RemoteFrameSource>) + Send + Sync + 'static,
    {
        Self {
            on_report: Arc::new(handler),
            on_path: None,
            on_silent: None,
        }
    }

    pub fn with_path<F>(mut self, handler: F) -> Self
    where
        F: Fn(KeyPath) + Send + Sync + 'static,
    {
        self.on_path = Some(Arc::new(handler));
        self
    }

    pub fn with_silent<F>(mut self, handler: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.on_silent = Some(Arc::new(handler));
        self
    }

    pub fn emit_report(&self, data: &[u8], source: Option<&RemoteFrameSource>) {
        (self.on_report)(data, source);
    }

    pub fn emit_path(&self, path: KeyPath) {
        if let Some(on_path) = &self.on_path {
            on_path(path);
        }
    }

    pub fn emit_silent(&self, reason: &str) {
        if let Some(on_silent) = &self.on_silent {
            on_silent(reason);
        }
    }
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The contract every platform implements.
#[async_trait]
pub trait Backend: Send + Sync {
    fn platform(&self) -> &str;
    async fn open_voice(
        &self,
        address: &str,
        handlers: VoiceHandlers,
    ) -> Result<Arc<dyn VoiceTransport>, String>;
    async fn open_keys(
        &self,
        address: &str,
        handlers: KeyHandlers,
    ) -> Result<Arc<dyn KeyTransport>, String>;
    async fn access(&self, address: Option<&str>, options: AccessOptions) -> AccessState;
    async fn list(&self, options: ListOptions) -> Vec<Remote>;
    async fn choose(&self, chosen: Option<&str>) -> Option<String>;
    async fn firmware(&self, address: &str) -> Option<String> {
        let _ = address;
        None
    }
    fn media_keys(&self) -> Option<Arc<dyn MediaKeySwitch>> {
        None
    }
}

/// Options passed to the access probe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccessOptions {
    pub fresh: bool,
}

/// Options passed to discovery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListOptions {
    pub fresh: bool,
}

pub type BackendFuture<'a, T> = BoxFuture<'a, T>;

/// Load the backend for one platform.
pub async fn load_backend(platform: &str) -> Option<Arc<dyn Backend>> {
    match canonical_platform(platform) {
        "linux" => linux::create(platform).await.ok(),
        "win32" => win32::create(platform).await.ok(),
        "darwin" => darwin::create(platform).await.ok(),
        _ => None,
    }
}

/// The access state for a platform with no backend.
pub fn access_for(platform: &str) -> AccessState {
    unsupported(platform)
}

/// Map Node-style and Rust-style platform spellings to one canonical name.
pub fn canonical_platform(platform: &str) -> &str {
    match platform {
        "macos" | "darwin" => "darwin",
        "windows" | "win32" => "win32",
        "linux" => "linux",
        other => other,
    }
}
