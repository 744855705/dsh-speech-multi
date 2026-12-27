//! The input method's session: selection, recording, transcription and commit.
//!
//! The session is the IME client of the shared engine. It holds its selected provider the same way
//! the plugin does, records through the host recorder, and sends each utterance to the selected
//! provider backend with the IME's own language and hotwords.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Map, Value};
use speech_audio::merge_hotwords;
use speech_engine::catalog::{
    visible_providers, ProviderDescriptor, ResolvedProvider, VisibleProviders,
};
use speech_engine::client::{EngineClient, EngineClientOptions};
use speech_engine::current_host_facts;
use speech_engine::local_inspect::inspect_provider_local;
use speech_engine::selection::{release_client_selection, switch_selection};
use speech_protocol::{read_shared_config, CancellationToken, EngineClientRole, EngineEvent};
use tokio::sync::mpsc;

use crate::recorder::Recording;
use crate::session_actor::{cancel_utterance_now, run_session_actor, SessionCommand};
use crate::settings::{
    env_trimmed, read_ime_settings, write_ime_settings, Environment, FloatingMicPosition,
    ImeSettings,
};
use crate::triggers::TriggerEvent;

/// How the current recording was initiated so HUDs and notifications show accurate stop hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TriggerSourceKind {
    HoldKey,
    ToggleKey,
    FloatingMic,
    Remote,
}

impl TriggerSourceKind {
    /// Wire spelling of the source kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HoldKey => "hold-key",
            Self::ToggleKey => "toggle-key",
            Self::FloatingMic => "floating-mic",
            Self::Remote => "remote",
        }
    }
}

/// One provider in the settings page selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderOption {
    pub id: String,
    pub name: String,
}

/// One provider announced to connected frontends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChoice {
    pub id: String,
    pub name: String,
    pub device: String,
}

/// Detailed provider status returned to the unified settings center.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeProviderStatus {
    pub id: String,
    pub name: String,
    pub device: String,
    pub runtime: String,
    pub expected_memory_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_disk_bytes: Option<u64>,
    pub preparation: Value,
}

/// Events the session sends to its UI (addon or CLI).
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ImeSessionEvent {
    State {
        state: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        trigger_source: Option<TriggerSourceKind>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preview_text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preserve_error: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        provider_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preparation_phase: Option<String>,
    },
    Commit {
        text: String,
    },
    Preview {
        text: String,
    },
    Error {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        expires_ms: Option<u64>,
    },
    Providers {
        selected: String,
        providers: Vec<ProviderChoice>,
    },
    Prepare {
        provider_id: String,
        preparation: Value,
    },
    Settings {
        settings: Value,
    },
}

impl ImeSessionEvent {
    pub(crate) fn idle(preserve_error: Option<bool>) -> Self {
        Self::State {
            state: String::from("idle"),
            message: None,
            trigger_source: None,
            preview_text: None,
            preserve_error,
            provider_name: None,
            preparation_phase: None,
        }
    }

    pub(crate) fn recording(source: TriggerSourceKind) -> Self {
        Self::State {
            state: String::from("recording"),
            message: None,
            trigger_source: Some(source),
            preview_text: None,
            preserve_error: None,
            provider_name: None,
            preparation_phase: None,
        }
    }

    pub(crate) fn error_event(
        message: impl Into<String>,
        code: Option<&str>,
        expires_ms: Option<u64>,
    ) -> Self {
        Self::Error {
            message: message.into(),
            code: code.map(str::to_string),
            expires_ms,
        }
    }
}

/// What one transcript does once recognition finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptOutcome {
    Empty,
    Commit(String),
    Preview(String),
}

/// Decide whether a transcript is empty, commits directly, or waits in preview.
#[must_use]
pub fn classify_transcript(text: &str, auto_commit: bool) -> TranscriptOutcome {
    if text.trim().is_empty() {
        TranscriptOutcome::Empty
    } else if auto_commit {
        TranscriptOutcome::Commit(text.to_string())
    } else {
        TranscriptOutcome::Preview(text.to_string())
    }
}

/// Settings payload carried by one settings event.
#[must_use]
pub fn settings_payload(settings: &ImeSettings) -> Value {
    json!({
        "hotkey": settings.hotkey,
        "triggerMode": settings.trigger_mode.as_str(),
        "autoCommit": settings.auto_commit,
        "queueUtterances": settings.queue_utterances,
        "language": settings.language,
        "floatingMicSize": settings.floating_mic_size,
        "hudEnabled": settings.hud_enabled,
        "floatingMicPosition": settings.floating_mic_position,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionStateKind {
    Idle,
    Recording,
    Transcribing,
    Preview,
}

impl SessionStateKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Recording => "recording",
            Self::Transcribing => "transcribing",
            Self::Preview => "preview",
        }
    }
}

/// Capture-side state: whether a microphone recording is idle, starting or active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureState {
    Idle,
    Starting { start_id: u64 },
    Recording(RecordingSource),
}

/// What owns the active capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordingSource {
    Local(TriggerSourceKind),
    Remote(u64),
}

/// One finished utterance waiting for (or running through) transcription.
#[derive(Debug, Clone)]
pub(crate) struct TranscribeJob {
    pub(crate) seq: u64,
    pub(crate) audio: Vec<u8>,
    pub(crate) source: TriggerSourceKind,
    pub(crate) settings_snapshot: ImeSettings,
    pub(crate) hotwords: Option<Vec<String>>,
}

/// A local recording still stopping its WAV before joining the FIFO.
pub(crate) struct StagedJob {
    pub(crate) job: TranscribeJob,
    pub(crate) audio_ready: bool,
}

/// The single transcription request currently in flight to the backend.
pub(crate) struct InflightJob {
    pub(crate) seq: u64,
    pub(crate) cancel: CancellationToken,
    pub(crate) auto_commit: bool,
}

type EventSink = Arc<dyn Fn(ImeSessionEvent) + Send + Sync>;

/// One live recording, real in production or simulated by the test seam.
pub(crate) enum ActiveRecording {
    Real(Box<Recording>),
    #[cfg(test)]
    Fake(TestRecording),
}

impl ActiveRecording {
    /// WAV path while recording.
    pub(crate) fn path(&self) -> PathBuf {
        match self {
            Self::Real(recording) => recording.path().to_path_buf(),
            #[cfg(test)]
            Self::Fake(_) => PathBuf::new(),
        }
    }

    /// Stop the recording and return its WAV bytes.
    pub(crate) async fn stop(self) -> Result<Vec<u8>, String> {
        match self {
            Self::Real(recording) => (*recording).stop().await,
            #[cfg(test)]
            Self::Fake(recording) => recording.stop().await,
        }
    }

    /// Stop and discard the recording.
    pub(crate) async fn cancel(self) -> Result<(), String> {
        match self {
            Self::Real(recording) => (*recording).cancel().await,
            #[cfg(test)]
            Self::Fake(recording) => recording.cancel().await,
        }
    }
}

/// Result of re-checking provider availability outside the actor.
#[derive(Debug, Clone)]
pub(crate) struct AvailabilityUpdate {
    pub(crate) available: bool,
    pub(crate) error: Option<String>,
}

#[cfg(test)]
pub(crate) struct TestRecording;

#[cfg(test)]
impl TestRecording {
    pub(crate) async fn stop(self) -> Result<Vec<u8>, String> {
        Ok(vec![0u8; 44])
    }

    pub(crate) async fn cancel(self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestTranscribeMode {
    Immediate,
    Hang,
}

#[cfg(test)]
pub(crate) struct SessionTestHooks {
    pub(crate) start_delay: std::time::Duration,
    pub(crate) transcribe_mode: TestTranscribeMode,
    pub(crate) starts_started: std::sync::atomic::AtomicUsize,
    pub(crate) transcribe_started: std::sync::atomic::AtomicUsize,
    pub(crate) pending_starts: std::sync::atomic::AtomicUsize,
    pub(crate) pending_transcriptions: std::sync::atomic::AtomicUsize,
    pub(crate) transcribe_plan: Mutex<VecDeque<(std::time::Duration, String)>>,
    pub(crate) active_transcribes: std::sync::atomic::AtomicUsize,
    pub(crate) max_concurrent_transcribes: std::sync::atomic::AtomicUsize,
    events: Mutex<Vec<ImeSessionEvent>>,
}

#[cfg(test)]
impl SessionTestHooks {
    pub(crate) fn new(
        start_delay: std::time::Duration,
        transcribe_mode: TestTranscribeMode,
    ) -> Self {
        Self {
            start_delay,
            transcribe_mode,
            starts_started: std::sync::atomic::AtomicUsize::new(0),
            transcribe_started: std::sync::atomic::AtomicUsize::new(0),
            pending_starts: std::sync::atomic::AtomicUsize::new(0),
            pending_transcriptions: std::sync::atomic::AtomicUsize::new(0),
            transcribe_plan: Mutex::new(VecDeque::new()),
            active_transcribes: std::sync::atomic::AtomicUsize::new(0),
            max_concurrent_transcribes: std::sync::atomic::AtomicUsize::new(0),
            events: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn set_transcribe_plan(&self, steps: Vec<(std::time::Duration, String)>) {
        if let Ok(mut guard) = self.transcribe_plan.lock() {
            *guard = steps.into();
        }
    }

    pub(crate) fn max_concurrent_transcribes(&self) -> usize {
        self.max_concurrent_transcribes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn record_event(&self, event: &ImeSessionEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event.clone());
        }
    }

    pub(crate) fn events(&self) -> Vec<ImeSessionEvent> {
        self.events
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct SessionTestSnapshot {
    pub(crate) state: String,
    pub(crate) starting_utterance: bool,
    pub(crate) pending_release: bool,
    pub(crate) has_recording: bool,
    pub(crate) has_transcribe_cancel: bool,
    pub(crate) queue_len: usize,
    pub(crate) staging_len: usize,
    pub(crate) preview: Option<String>,
    pub(crate) inflight_cancelled: bool,
}

pub(crate) struct SessionState {
    pub(crate) settings: ImeSettings,
    pub(crate) data_root: PathBuf,
    pub(crate) visible: VisibleProviders,
    pub(crate) descriptor: ProviderDescriptor,
    pub(crate) resolved: ResolvedProvider,
    pub(crate) capture: CaptureState,
    pub(crate) recording: Option<ActiveRecording>,
    pub(crate) recording_timer: Option<tokio::task::AbortHandle>,
    pub(crate) auto_stop_timer: Option<tokio::task::AbortHandle>,
    pub(crate) in_flight: Option<InflightJob>,
    pub(crate) queue: VecDeque<TranscribeJob>,
    pub(crate) staging: BTreeMap<u64, StagedJob>,
    pub(crate) preview: Option<String>,
    pub(crate) last_visible: SessionStateKind,
    #[cfg(test)]
    pub(crate) last_inflight_cancel: Option<CancellationToken>,
    pub(crate) stopped: bool,
    pub(crate) available: bool,
    pub(crate) availability_error: Option<String>,
    pub(crate) pending_release: bool,
    pub(crate) live_preparations: HashMap<String, Value>,
    pub(crate) next_sequence: u64,
    pub(crate) recording_id: Option<u64>,
}

impl SessionState {
    /// External state derived from the two independent dimensions.
    pub(crate) fn visible_state(&self) -> SessionStateKind {
        if matches!(self.capture, CaptureState::Recording(_)) {
            SessionStateKind::Recording
        } else if self.in_flight.is_some()
            || !self.queue.is_empty()
            || !self.staging.is_empty()
        {
            SessionStateKind::Transcribing
        } else if self.preview.is_some() {
            SessionStateKind::Preview
        } else {
            SessionStateKind::Idle
        }
    }

    /// True while any transcription work or preview exists (old busy semantics).
    pub(crate) fn pipeline_busy(&self) -> bool {
        self.in_flight.is_some()
            || !self.queue.is_empty()
            || !self.staging.is_empty()
            || self.preview.is_some()
    }
}

pub(crate) struct SessionInner {
    pub(crate) environment: Environment,
    data_root_override: Option<PathBuf>,
    on_event: EventSink,
    client_id: String,
    clients: Mutex<HashMap<String, Arc<EngineClient>>>,
    state: Mutex<Option<SessionState>>,
    #[cfg(test)]
    pub(crate) test_hooks: Option<Arc<SessionTestHooks>>,
}

/// Options for creating a session.
pub struct ImeSessionOptions {
    pub environment: Environment,
    pub data_root: Option<PathBuf>,
    pub settings: Option<ImeSettings>,
    pub on_event: EventSink,
}

/// One IME client session.
pub struct ImeSession {
    inner: Arc<SessionInner>,
    initial_settings: Mutex<Option<ImeSettings>>,
    command_tx: mpsc::UnboundedSender<SessionCommand>,
    command_rx: Mutex<Option<mpsc::UnboundedReceiver<SessionCommand>>>,
    actor_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl SessionInner {
    pub(crate) fn lock_state(&self) -> MutexGuard<'_, Option<SessionState>> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(crate) fn emit(&self, event: ImeSessionEvent) {
        (self.on_event)(event);
    }

    fn effective_data_root(&self) -> PathBuf {
        if let Some(root) = &self.data_root_override {
            return root.clone();
        }
        if let Some(root) = env_trimmed(&self.environment, "DSH_SPEECH_IME_DATA_ROOT") {
            return PathBuf::from(root);
        }
        speech_protocol::default_data_root()
    }

    pub(crate) fn root(&self) -> PathBuf {
        let guard = self.lock_state();
        match guard.as_ref() {
            Some(state) => state.data_root.clone(),
            None => self.effective_data_root(),
        }
    }

    pub(crate) fn client_for(
        self: &Arc<Self>,
        provider_id: &str,
    ) -> Arc<EngineClient> {
        if let Ok(guard) = self.clients.lock() {
            if let Some(client) = guard.get(provider_id) {
                return Arc::clone(client);
            }
        }
        let data_root = self.root();
        let client = EngineClient::with_options(EngineClientOptions {
            data_root,
            provider_id: provider_id.to_string(),
            role: Some(EngineClientRole::Ime),
            client_id: Some(format!("{}:{provider_id}", self.client_id)),
            binary_path: None,
            start_timeout_ms: None,
            platform: None,
        });
        let weak = Arc::downgrade(self);
        let provider = provider_id.to_string();
        client.on_event(move |event| {
            if let Some(inner) = weak.upgrade() {
                inner.handle_engine_event(&provider, event);
            }
        });
        let wrapped = Arc::new(client);
        if let Ok(mut guard) = self.clients.lock() {
            if let Some(existing) = guard.get(provider_id) {
                return Arc::clone(existing);
            }
            guard.insert(provider_id.to_string(), Arc::clone(&wrapped));
        }
        wrapped
    }

    pub(crate) async fn recheck_availability_result(&self) -> Option<AvailabilityUpdate> {
        let (target, data_root, client_id) = {
            let guard = self.lock_state();
            let state = guard.as_ref()?;
            (
                state.resolved.clone(),
                state.data_root.clone(),
                self.client_id.clone(),
            )
        };
        let expected = gpu_expected_bytes(&target);
        let gpu = gpu_budget(&target);
        match switch_selection(
            &data_root,
            &client_id,
            "ime",
            &target.descriptor.id,
            expected,
            gpu,
        )
        .await
        {
            Ok(outcome) => Some(AvailabilityUpdate {
                available: outcome.ok,
                error: if outcome.ok { None } else { outcome.error },
            }),
            Err(_) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_snapshot(&self) -> SessionTestSnapshot {
        let guard = self.lock_state();
        match guard.as_ref() {
            Some(state) => SessionTestSnapshot {
                state: state.visible_state().as_str().to_string(),
                starting_utterance: matches!(state.capture, CaptureState::Starting { .. }),
                pending_release: state.pending_release,
                has_recording: matches!(state.capture, CaptureState::Recording(_)),
                has_transcribe_cancel: state.in_flight.is_some(),
                queue_len: state.queue.len(),
                staging_len: state.staging.len(),
                preview: state.preview.clone(),
                inflight_cancelled: state
                    .last_inflight_cancel
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled),
            },
            None => SessionTestSnapshot {
                state: String::from("idle"),
                starting_utterance: false,
                pending_release: false,
                has_recording: false,
                has_transcribe_cancel: false,
                queue_len: 0,
                staging_len: 0,
                preview: None,
                inflight_cancelled: false,
            },
        }
    }

    fn handle_engine_event(&self, provider_id: &str, event: EngineEvent) {
        let EngineEvent::Event { event, data } = event;
        if event != "state" {
            return;
        }
        let (is_selected, provider_name, session_state) = {
            let mut guard = self.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            state
                .live_preparations
                .insert(provider_id.to_string(), data.clone());
            (
                state.descriptor.id == provider_id,
                state.descriptor.display_name.clone(),
                state.visible_state(),
            )
        };
        if !is_selected {
            return;
        }
        self.emit(ImeSessionEvent::Prepare {
            provider_id: provider_id.to_string(),
            preparation: data.clone(),
        });
        if session_state != SessionStateKind::Idle {
            return;
        }
        let phase = data.get("phase").and_then(Value::as_str).unwrap_or("");
        match phase {
            "loading" | "downloading" | "checking" | "waking" => {
                self.emit(ImeSessionEvent::State {
                    state: String::from("preparing"),
                    message: None,
                    trigger_source: None,
                    preview_text: None,
                    preserve_error: None,
                    provider_name: Some(provider_name),
                    preparation_phase: Some(phase.to_string()),
                });
            }
            "ready" | "standby" | "unprepared" => {
                self.emit(ImeSessionEvent::State {
                    state: String::from("idle"),
                    message: None,
                    trigger_source: None,
                    preview_text: None,
                    preserve_error: None,
                    provider_name: Some(provider_name),
                    preparation_phase: Some(phase.to_string()),
                });
            }
            "failed" => {
                let message = data
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("模型准备失败")
                    .to_string();
                self.emit(ImeSessionEvent::Error {
                    message,
                    code: Some(String::from("prepare-failed")),
                    expires_ms: Some(5_000),
                });
                self.emit(ImeSessionEvent::idle(Some(true)));
            }
            _ => {}
        }
    }
}

fn gpu_expected_bytes(target: &ResolvedProvider) -> u64 {
    let descriptor = &target.descriptor;
    match descriptor.kind.as_str() {
        "gpu" | "mimo" => descriptor.required_bytes.unwrap_or(0),
        "xasr" if descriptor.device == "gpu" => descriptor.required_bytes.unwrap_or(0),
        _ => 0,
    }
}

fn gpu_budget(target: &ResolvedProvider) -> Option<(u64, u64)> {
    let descriptor = &target.descriptor;
    if descriptor.device != "gpu" {
        return None;
    }
    let required = descriptor.required_bytes?;
    let device = target.device.as_ref()?;
    if device.vram_bytes > 0 {
        Some((required, device.vram_bytes))
    } else {
        None
    }
}

pub(crate) fn hotwords_for(
    descriptor: &ProviderDescriptor,
    settings: &ImeSettings,
) -> Option<Vec<String>> {
    match descriptor.kind.as_str() {
        "onnx" => {
            let family_matches = descriptor
                .model
                .as_ref()
                .and_then(|model| model.get("family"))
                .and_then(Value::as_str)
                .map(|family| settings.hotwords_models.iter().any(|name| name == family))
                .unwrap_or(false);
            if settings.hotwords_enabled && family_matches {
                Some(merge_hotwords(settings.hotwords.iter()))
            } else {
                Some(Vec::new())
            }
        }
        "gpu" => {
            if settings.hotwords_enabled {
                Some(merge_hotwords(settings.hotwords.iter()))
            } else {
                Some(Vec::new())
            }
        }
        _ => None,
    }
}

impl ImeSession {
    /// Create a session; call [`init`](Self::init) before using it.
    #[must_use]
    pub fn new(options: ImeSessionOptions) -> Self {
        let client_id = format!(
            "ime:{}:{}",
            std::process::id(),
            speech_protocol::random_hex(6).unwrap_or_else(|_| String::from("000000000000"))
        );
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        Self {
            inner: Arc::new(SessionInner {
                environment: options.environment,
                data_root_override: options.data_root,
                on_event: options.on_event,
                client_id,
                clients: Mutex::new(HashMap::new()),
                state: Mutex::new(None),
                #[cfg(test)]
                test_hooks: None,
            }),
            initial_settings: Mutex::new(options.settings),
            command_tx,
            command_rx: Mutex::new(Some(command_rx)),
            actor_task: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        settings: ImeSettings,
        hooks: Arc<SessionTestHooks>,
    ) -> Arc<Self> {
        let data_root = std::env::temp_dir().join("dsh-speech-ime-actor-test");
        let descriptor = ProviderDescriptor {
            id: String::from("test-provider"),
            kind: String::from("onnx"),
            runtime: String::from("test"),
            device: String::from("cpu"),
            hidden: false,
            display_name: String::from("Test Provider"),
            languages: Vec::new(),
            expected_memory_bytes: 0,
            required_bytes: None,
            recommended_disk_bytes: None,
            model: None,
            gpu_spec: None,
            mimo_spec: None,
            xasr_spec: None,
        };
        let resolved = ResolvedProvider {
            descriptor: descriptor.clone(),
            device: None,
            capabilities: None,
        };
        let visible = VisibleProviders {
            all: vec![resolved.clone()],
            default_ime_provider_id: Some(descriptor.id.clone()),
            tier: String::from("light"),
            max_recording_seconds: 60,
        };
        let state = SessionState {
            settings,
            data_root: data_root.clone(),
            visible,
            descriptor,
            resolved,
            capture: CaptureState::Idle,
            recording: None,
            recording_timer: None,
            auto_stop_timer: None,
            in_flight: None,
            queue: VecDeque::new(),
            staging: BTreeMap::new(),
            preview: None,
            last_visible: SessionStateKind::Idle,
            #[cfg(test)]
            last_inflight_cancel: None,
            stopped: false,
            available: true,
            availability_error: None,
            pending_release: false,
            live_preparations: HashMap::new(),
            next_sequence: 1,
            recording_id: None,
        };
        let event_hooks = Arc::clone(&hooks);
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let session = Arc::new(Self {
            inner: Arc::new(SessionInner {
                environment: Environment::new(),
                data_root_override: Some(data_root),
                on_event: Arc::new(move |event| event_hooks.record_event(&event)),
                client_id: String::from("test-client"),
                clients: Mutex::new(HashMap::new()),
                state: Mutex::new(Some(state)),
                test_hooks: Some(hooks),
            }),
            initial_settings: Mutex::new(None),
            command_tx,
            command_rx: Mutex::new(Some(command_rx)),
            actor_task: Mutex::new(None),
        });
        session.start_actor();
        session
    }

    fn start_actor(&self) {
        if let Ok(guard) = self.actor_task.lock() {
            if guard.is_some() {
                return;
            }
        }
        let receiver = match self.command_rx.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        let Some(receiver) = receiver else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            if let Ok(mut guard) = self.command_rx.lock() {
                *guard = Some(receiver);
            }
            return;
        };
        let command_tx = self.command_tx.clone();
        let inner = Arc::clone(&self.inner);
        let task = handle.spawn(run_session_actor(inner, command_tx, receiver));
        if let Ok(mut guard) = self.actor_task.lock() {
            *guard = Some(task);
        }
    }

    fn queue_command(&self, command: SessionCommand) {
        let _ = self.command_tx.send(command);
    }

    pub(crate) fn queue_trigger(&self, event: TriggerEvent) {
        self.queue_command(SessionCommand::Trigger(event));
    }

    pub(crate) fn toggle_dictation_from_control(&self, source: TriggerSourceKind) {
        if self.current_state() == "preview" {
            self.queue_command(SessionCommand::Confirm);
        } else {
            self.queue_command(SessionCommand::ToggleDictation(source));
        }
    }

    #[cfg(test)]
    pub(crate) async fn test_snapshot(&self) -> SessionTestSnapshot {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if self
            .command_tx
            .send(SessionCommand::TestBarrier(reply_tx))
            .is_err()
        {
            return self.inner.test_snapshot();
        }
        match reply_rx.await {
            Ok(snapshot) => snapshot,
            Err(_) => self.inner.test_snapshot(),
        }
    }

    /// Effective settings (available after init).
    #[must_use]
    pub fn current_settings(&self) -> ImeSettings {
        let guard = self.inner.lock_state();
        match guard.as_ref() {
            Some(state) => state.settings.clone(),
            None => ImeSettings::default(),
        }
    }

    /// Data root in use.
    #[must_use]
    pub fn root(&self) -> PathBuf {
        self.inner.root()
    }

    /// Selected provider id.
    #[must_use]
    pub fn provider_id(&self) -> String {
        let guard = self.inner.lock_state();
        guard
            .as_ref()
            .map(|state| state.descriptor.id.clone())
            .unwrap_or_default()
    }

    /// Selected provider display name.
    #[must_use]
    pub fn provider_name(&self) -> String {
        let guard = self.inner.lock_state();
        guard
            .as_ref()
            .map(|state| {
                if state.descriptor.display_name.is_empty() {
                    state.descriptor.id.clone()
                } else {
                    state.descriptor.display_name.clone()
                }
            })
            .unwrap_or_default()
    }

    /// Visible providers offered by the settings page.
    #[must_use]
    pub fn provider_options(&self) -> Vec<ProviderOption> {
        let guard = self.inner.lock_state();
        match guard.as_ref() {
            Some(state) => state
                .visible
                .all
                .iter()
                .map(|provider| ProviderOption {
                    id: provider.descriptor.id.clone(),
                    name: provider.descriptor.display_name.clone(),
                })
                .collect(),
            None => Vec::new(),
        }
    }

    /// Why the selected provider is unavailable, if it is.
    #[must_use]
    pub fn unavailable_error(&self) -> Option<String> {
        let guard = self.inner.lock_state();
        guard
            .as_ref()
            .and_then(|state| state.availability_error.clone())
    }

    /// Current session state.
    #[must_use]
    pub fn current_state(&self) -> String {
        let guard = self.inner.lock_state();
        guard
            .as_ref()
            .map(|state| state.visible_state().as_str().to_string())
            .unwrap_or_else(|| String::from("idle"))
    }

    /// Load shared configuration, resolve visible providers, and hold the IME's selection.
    pub async fn init(self: &Arc<Self>) -> Result<(), String> {
        let initial = match self.initial_settings.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        let settings = match initial {
            Some(settings) => settings,
            None => read_ime_settings(&self.inner.environment).await?,
        };
        let data_root = self.inner.effective_data_root();
        let host_facts = current_host_facts();
        let shared = read_shared_config(&data_root, &host_facts)
            .await
            .map_err(|error| error.to_string())?;
        let visible = visible_providers(&host_facts, &shared);
        let wanted = settings
            .provider_id
            .clone()
            .filter(|id| visible.all.iter().any(|p| &p.descriptor.id == id))
            .or_else(|| visible.default_ime_provider_id.clone());
        let Some(wanted) = wanted else {
            return Err(String::from(
                "speech-multi IME found no visible CPU provider to select",
            ));
        };
        let target = visible
            .all
            .iter()
            .find(|p| p.descriptor.id == wanted)
            .cloned()
            .ok_or_else(|| {
                format!("speech-multi IME provider is not visible on this host: {wanted}")
            })?;
        {
            let mut guard = self.inner.lock_state();
            *guard = Some(SessionState {
                settings,
                data_root: data_root.clone(),
                visible,
                descriptor: target.descriptor.clone(),
                resolved: target,
                capture: CaptureState::Idle,
                recording: None,
                recording_timer: None,
                auto_stop_timer: None,
                in_flight: None,
                queue: VecDeque::new(),
                staging: BTreeMap::new(),
                preview: None,
                last_visible: SessionStateKind::Idle,
                #[cfg(test)]
                last_inflight_cancel: None,
                stopped: false,
                available: true,
                availability_error: None,
                pending_release: false,
                live_preparations: HashMap::new(),
                next_sequence: 1,
                recording_id: None,
            });
        }
        self.apply_selection(&wanted, false).await?;
        self.emit_providers(&wanted);
        self.inner.emit(ImeSessionEvent::idle(None));
        self.start_actor();
        Ok(())
    }

    fn emit_providers(&self, selected: &str) {
        let providers = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => state
                    .visible
                    .all
                    .iter()
                    .map(|provider| ProviderChoice {
                        id: provider.descriptor.id.clone(),
                        name: provider.descriptor.display_name.clone(),
                        device: provider.descriptor.device.clone(),
                    })
                    .collect(),
                None => Vec::new(),
            }
        };
        self.inner.emit(ImeSessionEvent::Providers {
            selected: selected.to_string(),
            providers,
        });
    }

    fn current_client(&self) -> Result<Arc<EngineClient>, String> {
        let provider_id = {
            let guard = self.inner.lock_state();
            guard
                .as_ref()
                .map(|state| state.descriptor.id.clone())
                .ok_or_else(|| String::from("speech-multi IME session is not initialized"))?
        };
        Ok(self.inner.client_for(&provider_id))
    }

    async fn apply_selection(
        self: &Arc<Self>,
        provider_id: &str,
        persist: bool,
    ) -> Result<(), String> {
        let (target, data_root, client_id, previous_id) = {
            let guard = self.inner.lock_state();
            let Some(state) = guard.as_ref() else {
                return Err(String::from("speech-multi IME session is not initialized"));
            };
            let target = state
                .visible
                .all
                .iter()
                .find(|p| p.descriptor.id == provider_id)
                .cloned()
                .ok_or_else(|| {
                    format!("speech-multi IME provider is not visible on this host: {provider_id}")
                })?;
            (
                target,
                state.data_root.clone(),
                self.inner.client_id.clone(),
                state.descriptor.id.clone(),
            )
        };
        let expected_gpu_bytes = gpu_expected_bytes(&target);
        let gpu = gpu_budget(&target);
        let outcome = switch_selection(
            &data_root,
            &client_id,
            "ime",
            provider_id,
            expected_gpu_bytes,
            gpu,
        )
        .await
        .map_err(|error| error.to_string())?;
        if previous_id != provider_id {
            let old_client = self
                .inner
                .clients
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&previous_id));
            if let Some(client) = old_client {
                client.close();
            }
            if let Some(state) = self.inner.lock_state().as_mut() {
                state.live_preparations.remove(&previous_id);
            }
        }
        {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return Err(String::from("speech-multi IME session is not initialized"));
            };
            state.descriptor = target.descriptor.clone();
            state.resolved = target;
            state.available = outcome.ok;
            state.availability_error = if outcome.ok {
                None
            } else {
                outcome.error.clone()
            };
            if persist {
                state.settings.provider_id = Some(provider_id.to_string());
            }
        }
        let _client = self.inner.client_for(provider_id);
        if persist {
            self.write_settings().await?;
        }
        self.emit_providers(provider_id);
        if !outcome.ok {
            let message = outcome
                .error
                .clone()
                .unwrap_or_else(|| String::from("speech-multi selection failed"));
            self.inner.emit(ImeSessionEvent::error_event(
                message,
                Some("insufficient-vram"),
                Some(5_000),
            ));
        }
        Ok(())
    }

    /// Switch the IME's selected provider, releasing the old hold before pre-checking the new one.
    pub async fn select(self: &Arc<Self>, provider_id: &str, persist: bool) -> Result<(), String> {
        self.apply_selection(provider_id, persist).await
    }

    /// Re-check GPU VRAM availability for the currently selected provider.
    pub async fn recheck_availability(&self) -> bool {
        let Some(update) = self.inner.recheck_availability_result().await else {
            return false;
        };
        if let Some(state) = self.inner.lock_state().as_mut() {
            state.available = update.available;
            state.availability_error = update.error.clone();
        }
        update.available
    }

    /// Write current settings to the IME-owned file.
    pub async fn write_settings(&self) -> Result<(), String> {
        let settings = {
            let guard = self.inner.lock_state();
            guard
                .as_ref()
                .map(|state| state.settings.clone())
                .ok_or_else(|| String::from("speech-multi IME session is not initialized"))?
        };
        write_ime_settings(&settings, &self.inner.environment).await
    }

    /// Handle one trigger event.
    pub async fn handle_trigger(self: &Arc<Self>, event: TriggerEvent) {
        self.queue_trigger(event);
    }

    /// Begin a remote-microphone utterance.
    pub fn start_remote_utterance(&self, id: u64) -> bool {
        let multi_thread = match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread {
                    eprintln!("[ime-helper] remote voice start requires a multi-thread runtime");
                    return false;
                }
                true
            }
            Err(_) => false,
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if self
            .command_tx
            .send(SessionCommand::RemoteStart { id, reply: reply_tx })
            .is_err()
        {
            return false;
        }
        if multi_thread {
            tokio::task::block_in_place(|| reply_rx.blocking_recv()).unwrap_or(false)
        } else {
            reply_rx.blocking_recv().unwrap_or(false)
        }
    }

    /// Finish one remote utterance and transcribe its WAV through the current provider.
    pub async fn finish_remote_utterance(self: &Arc<Self>, id: u64, audio: Vec<u8>) {
        self.queue_command(SessionCommand::RemoteFinish {
            id,
            wav: audio,
            reply: None,
        });
    }

    /// Synchronously enqueue one finished remote capture into the local FIFO.
    pub fn enqueue_remote_utterance(&self, id: u64, audio: Vec<u8>) -> bool {
        let multi_thread = match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread {
                    eprintln!("[ime-helper] remote voice finish requires a multi-thread runtime");
                    return false;
                }
                true
            }
            Err(_) => false,
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if self
            .command_tx
            .send(SessionCommand::RemoteFinish {
                id,
                wav: audio,
                reply: Some(reply_tx),
            })
            .is_err()
        {
            return false;
        }
        if multi_thread {
            tokio::task::block_in_place(|| reply_rx.blocking_recv()).unwrap_or(false)
        } else {
            reply_rx.blocking_recv().unwrap_or(false)
        }
    }

    /// End a remote utterance that produced no usable audio.
    pub fn cancel_remote_utterance(&self, id: u64) {
        self.queue_command(SessionCommand::RemoteCancel { id });
    }

    /// End any active remote capture without touching a local recording.
    pub fn cancel_remote_capture(&self) {
        self.queue_command(SessionCommand::RemoteCancelActive);
    }

    /// Toggle the local, system-microphone dictation path.
    pub async fn toggle_local_dictation(self: &Arc<Self>, source: TriggerSourceKind) {
        self.queue_command(SessionCommand::ToggleDictation(source));
    }

    /// Cancel the current local or remote utterance.
    pub async fn cancel(self: &Arc<Self>) {
        self.queue_command(SessionCommand::Cancel);
    }

    /// Confirm the previewed transcript.
    pub async fn confirm(self: &Arc<Self>) {
        self.queue_command(SessionCommand::Confirm);
    }

    /// Surface a remote-action failure through the same channel as dictation errors.
    pub fn report_error(&self, message: &str, code: Option<&str>) {
        self.inner
            .emit(ImeSessionEvent::error_event(message, code, Some(5_000)));
    }

    /// Start preparing the selected provider; progress arrives as prepare events.
    pub async fn prepare(self: &Arc<Self>, provider_id: Option<String>) -> Result<(), String> {
        if let Some(id) = provider_id {
            if id != self.provider_id() {
                self.select(&id, true).await?;
            }
        }
        let available = {
            let guard = self.inner.lock_state();
            guard.as_ref().map(|state| state.available).unwrap_or(false)
        };
        if !available {
            let _ = self.recheck_availability().await;
        }
        let provider_name = self.provider_name();
        self.inner.emit(ImeSessionEvent::State {
            state: String::from("preparing"),
            message: None,
            trigger_source: None,
            preview_text: None,
            preserve_error: None,
            provider_name: Some(provider_name),
            preparation_phase: None,
        });
        let client = match self.current_client() {
            Ok(client) => client,
            Err(error) => {
                self.inner
                    .emit(ImeSessionEvent::error_event(error, None, Some(5_000)));
                self.inner.emit(ImeSessionEvent::idle(Some(true)));
                return Ok(());
            }
        };
        let result = client.prepare().await;
        if let Err(error) = result {
            self.inner.emit(ImeSessionEvent::error_event(
                error.message,
                error.code.as_deref(),
                Some(5_000),
            ));
            self.inner.emit(ImeSessionEvent::idle(Some(true)));
        }
        Ok(())
    }

    /// Cancel an active model preparation on the selected provider backend.
    pub async fn cancel_prepare(&self) {
        let Ok(client) = self.current_client() else {
            return;
        };
        let result = client.cancel().await;
        if let Err(error) = result {
            self.inner.emit(ImeSessionEvent::error_event(
                error.message,
                error.code.as_deref(),
                Some(5_000),
            ));
            return;
        }
        let idle = {
            let guard = self.inner.lock_state();
            guard
                .as_ref()
                .map(|state| state.visible_state() == SessionStateKind::Idle)
                .unwrap_or(false)
        };
        if idle {
            self.inner.emit(ImeSessionEvent::idle(None));
        }
    }

    /// Persist a new floating microphone position (null restores the default anchor).
    pub async fn set_floating_mic_position(
        &self,
        position: Option<FloatingMicPosition>,
    ) -> Result<(), String> {
        let settings = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return Err(String::from("speech-multi IME session is not initialized"));
            };
            state.settings.floating_mic_position = position;
            state.settings.clone()
        };
        write_ime_settings(&settings, &self.inner.environment).await?;
        self.inner.emit(ImeSessionEvent::Settings {
            settings: settings_payload(&settings),
        });
        Ok(())
    }

    /// Inspect preparation status across all visible providers for the settings page.
    pub async fn provider_statuses(&self) -> Vec<ImeProviderStatus> {
        let (data_root, visible, live) = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => (
                    state.data_root.clone(),
                    state.visible.clone(),
                    state.live_preparations.clone(),
                ),
                None => return Vec::new(),
            }
        };
        let host_facts = current_host_facts();
        let shared = match read_shared_config(&data_root, &host_facts).await {
            Ok(shared) => shared,
            Err(_) => return Vec::new(),
        };
        let mut statuses = Vec::new();
        for resolved in &visible.all {
            let preparation = match live.get(&resolved.descriptor.id) {
                Some(value) => value.clone(),
                None => inspect_provider_local(&resolved.descriptor, &shared, resolved),
            };
            statuses.push(ImeProviderStatus {
                id: resolved.descriptor.id.clone(),
                name: resolved.descriptor.display_name.clone(),
                device: resolved.descriptor.device.clone(),
                runtime: resolved.descriptor.runtime.clone(),
                expected_memory_bytes: resolved.descriptor.expected_memory_bytes,
                required_bytes: resolved.descriptor.required_bytes,
                recommended_disk_bytes: resolved.descriptor.recommended_disk_bytes,
                preparation,
            });
        }
        statuses
    }

    /// Re-read the IME settings file after the settings page changed it.
    pub async fn reload_settings(self: &Arc<Self>) -> Result<(), String> {
        let incoming = read_ime_settings(&self.inner.environment).await?;
        {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return Err(String::from("speech-multi IME session is not initialized"));
            };
            state.settings = incoming.clone();
        }
        let (visible_ids, default_id, current_id) = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => (
                    state
                        .visible
                        .all
                        .iter()
                        .map(|p| p.descriptor.id.clone())
                        .collect::<Vec<_>>(),
                    state.visible.default_ime_provider_id.clone(),
                    state.descriptor.id.clone(),
                ),
                None => return Ok(()),
            }
        };
        let wanted = incoming
            .provider_id
            .clone()
            .filter(|id| visible_ids.iter().any(|item| item == id))
            .or(default_id);
        match wanted {
            None => {
                self.inner.emit(ImeSessionEvent::error_event(
                    "speech-multi IME found no visible CPU provider to select",
                    None,
                    Some(5_000),
                ));
            }
            Some(wanted) if wanted != current_id => {
                if let Err(error) = self.select(&wanted, false).await {
                    self.inner
                        .emit(ImeSessionEvent::error_event(error, None, Some(5_000)));
                }
            }
            _ => {}
        }
        self.inner.emit(ImeSessionEvent::Settings {
            settings: settings_payload(&incoming),
        });
        Ok(())
    }

    /// Authoritative status from the selected provider's backend (starts it if needed).
    pub async fn status(&self) -> Result<Value, String> {
        let (provider_id, data_root, resolved, available, availability_error, state, settings) =
            self.status_snapshot()?;
        let client = self.inner.client_for(&provider_id);
        let status = client.status().await.map_err(|error| error.message)?;
        let host_facts = current_host_facts();
        let shared = read_shared_config(&data_root, &host_facts)
            .await
            .map_err(|error| error.to_string())?;
        let local = inspect_provider_local(&resolved.descriptor, &shared, &resolved);
        let mut map = Map::new();
        map.insert(String::from("providerId"), json!(provider_id));
        map.insert(String::from("selected"), json!(provider_id));
        map.insert(String::from("available"), json!(available));
        if let Some(error) = availability_error {
            map.insert(String::from("availabilityError"), json!(error));
        }
        map.insert(String::from("state"), json!(state));
        map.insert(String::from("preparation"), status.preparation);
        map.insert(String::from("localPreparation"), local);
        map.insert(String::from("settings"), json!(settings));
        map.insert(String::from("dataRoot"), json!(data_root));
        Ok(Value::Object(map))
    }

    /// Local (disk-only) status without starting a backend.
    pub async fn local_status(&self) -> Result<Value, String> {
        let (provider_id, data_root, resolved, available, availability_error, _state, settings) =
            self.status_snapshot()?;
        let host_facts = current_host_facts();
        let shared = read_shared_config(&data_root, &host_facts)
            .await
            .map_err(|error| error.to_string())?;
        let local = inspect_provider_local(&resolved.descriptor, &shared, &resolved);
        let mut map = Map::new();
        map.insert(String::from("providerId"), json!(provider_id));
        map.insert(String::from("available"), json!(available));
        if let Some(error) = availability_error {
            map.insert(String::from("availabilityError"), json!(error));
        }
        map.insert(String::from("preparation"), local);
        map.insert(String::from("settings"), json!(settings));
        map.insert(String::from("dataRoot"), json!(data_root));
        Ok(Value::Object(map))
    }

    #[allow(clippy::type_complexity)]
    fn status_snapshot(
        &self,
    ) -> Result<
        (
            String,
            PathBuf,
            ResolvedProvider,
            bool,
            Option<String>,
            String,
            ImeSettings,
        ),
        String,
    > {
        let guard = self.inner.lock_state();
        let Some(state) = guard.as_ref() else {
            return Err(String::from("speech-multi IME session is not initialized"));
        };
        Ok((
            state.descriptor.id.clone(),
            state.data_root.clone(),
            state.resolved.clone(),
            state.available,
            state.availability_error.clone(),
            state.visible_state().as_str().to_string(),
            state.settings.clone(),
        ))
    }

    /// Release triggers, recording, transcription and the IME's selection hold.
    pub async fn dispose(self: &Arc<Self>) {
        let already = {
            let mut guard = self.inner.lock_state();
            match guard.as_mut() {
                Some(state) => {
                    if state.stopped {
                        true
                    } else {
                        state.stopped = true;
                        false
                    }
                }
                None => true,
            }
        };
        if already {
            return;
        }
        cancel_utterance_now(&self.inner);
        let (data_root, client_id) = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => (state.data_root.clone(), self.inner.client_id.clone()),
                None => return,
            }
        };
        let cleanup = async {
            let clients: Vec<Arc<EngineClient>> = self
                .inner
                .clients
                .lock()
                .ok()
                .map(|mut map| map.drain().map(|(_, client)| client).collect())
                .unwrap_or_default();
            for client in clients {
                client.close();
            }
            let _ = release_client_selection(&data_root, &client_id).await;
        };
        if tokio::time::timeout(Duration::from_secs(3), cleanup)
            .await
            .is_err()
        {
            eprintln!("[ime-helper] dispose timed out after 3s");
        }
        if let Some(task) = self
            .actor_task
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_transcripts_into_empty_commit_and_preview() {
        assert_eq!(classify_transcript("   ", false), TranscriptOutcome::Empty);
        assert_eq!(
            classify_transcript("你好世界", true),
            TranscriptOutcome::Commit(String::from("你好世界"))
        );
        assert_eq!(
            classify_transcript("你好世界", false),
            TranscriptOutcome::Preview(String::from("你好世界"))
        );
    }

    #[test]
    fn serializes_event_envelopes_with_the_baseline_field_names() {
        let idle = serde_json::to_value(ImeSessionEvent::idle(Some(true))).expect("serialize");
        assert_eq!(idle["type"].as_str(), Some("state"));
        assert_eq!(idle["state"].as_str(), Some("idle"));
        assert_eq!(idle["preserveError"].as_bool(), Some(true));
        assert!(idle.get("triggerSource").is_none());
        let error = serde_json::to_value(ImeSessionEvent::error_event(
            "未识别到有效语音",
            Some("empty-transcript"),
            Some(5_000),
        ))
        .expect("serialize");
        assert_eq!(error["type"].as_str(), Some("error"));
        assert_eq!(error["code"].as_str(), Some("empty-transcript"));
        assert_eq!(error["expiresMs"].as_u64(), Some(5_000));
        let preview = serde_json::to_value(ImeSessionEvent::State {
            state: String::from("preview"),
            message: None,
            trigger_source: None,
            preview_text: Some(String::from("你好")),
            preserve_error: None,
            provider_name: None,
            preparation_phase: None,
        })
        .expect("serialize");
        assert_eq!(preview["previewText"].as_str(), Some("你好"));
        let recording =
            serde_json::to_value(ImeSessionEvent::recording(TriggerSourceKind::FloatingMic))
                .expect("serialize");
        assert_eq!(recording["triggerSource"].as_str(), Some("floating-mic"));
    }

    #[test]
    fn settings_payload_keeps_the_baseline_fields() {
        let settings = ImeSettings::default();
        let payload = settings_payload(&settings);
        assert_eq!(payload["hotkey"].as_str(), Some("Ctrl+Alt+Space"));
        assert_eq!(payload["triggerMode"].as_str(), Some("hold"));
        assert_eq!(payload["floatingMicSize"].as_u64(), Some(30));
        assert_eq!(payload["hudEnabled"].as_bool(), Some(true));
        assert!(payload["floatingMicPosition"].is_null());
    }
}
