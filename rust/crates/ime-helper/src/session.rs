//! The input method's session: selection, recording, transcription and commit.
//!
//! The session is the IME client of the shared engine. It holds its selected provider the same way
//! the plugin does, records through the host recorder, and sends each utterance to the selected
//! provider backend with the IME's own language and hotwords.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

use crate::auto_stop::{AutoStopOptions, SilenceAutoStop};
use crate::recorder::{start_recording, RecorderOptions, Recording};
use crate::settings::{
    env_trimmed, read_ime_settings, write_ime_settings, Environment, FloatingMicPosition,
    ImeSettings, TriggerMode,
};
use crate::triggers::{TriggerAction, TriggerEvent};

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
    fn idle(preserve_error: Option<bool>) -> Self {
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

    fn recording(source: TriggerSourceKind) -> Self {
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

    fn error_event(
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
        "language": settings.language,
        "floatingMicSize": settings.floating_mic_size,
        "hudEnabled": settings.hud_enabled,
        "floatingMicPosition": settings.floating_mic_position,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionStateKind {
    Idle,
    Recording,
    Transcribing,
    Preview,
}

impl SessionStateKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Recording => "recording",
            Self::Transcribing => "transcribing",
            Self::Preview => "preview",
        }
    }
}

type EventSink = Arc<dyn Fn(ImeSessionEvent) + Send + Sync>;

struct SessionState {
    settings: ImeSettings,
    data_root: PathBuf,
    visible: VisibleProviders,
    descriptor: ProviderDescriptor,
    resolved: ResolvedProvider,
    state: SessionStateKind,
    recording: Option<Recording>,
    remote_episode_id: Option<u64>,
    recording_timer: Option<tokio::task::AbortHandle>,
    auto_stop_timer: Option<tokio::task::AbortHandle>,
    transcribe_cancel: Option<CancellationToken>,
    pending_text: Option<String>,
    stopped: bool,
    available: bool,
    availability_error: Option<String>,
    starting_utterance: bool,
    pending_release: bool,
    live_preparations: HashMap<String, Value>,
}

struct SessionInner {
    environment: Environment,
    data_root_override: Option<PathBuf>,
    on_event: EventSink,
    client_id: String,
    clients: Mutex<HashMap<String, Arc<tokio::sync::Mutex<EngineClient>>>>,
    state: Mutex<Option<SessionState>>,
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
}

impl SessionInner {
    fn lock_state(&self) -> MutexGuard<'_, Option<SessionState>> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn emit(&self, event: ImeSessionEvent) {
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
                state.state,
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

fn hotwords_for(descriptor: &ProviderDescriptor, settings: &ImeSettings) -> Option<Vec<String>> {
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

async fn read_tail(path: &Path, offset: u64) -> std::io::Result<Option<(Vec<u8>, u64)>> {
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
    let metadata = tokio::fs::metadata(path).await?;
    let size = metadata.len();
    if size <= offset {
        return Ok(None);
    }
    let length = std::cmp::min(4_096, usize::try_from(size - offset).unwrap_or(4_096));
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut buffer = vec![0u8; length];
    let count = file.read(&mut buffer).await?;
    buffer.truncate(count);
    Ok(Some((buffer, offset + count as u64)))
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
        Self {
            inner: Arc::new(SessionInner {
                environment: options.environment,
                data_root_override: options.data_root,
                on_event: options.on_event,
                client_id,
                clients: Mutex::new(HashMap::new()),
                state: Mutex::new(None),
            }),
            initial_settings: Mutex::new(options.settings),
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
        let guard = self.inner.lock_state();
        match guard.as_ref() {
            Some(state) => state.data_root.clone(),
            None => self.inner.effective_data_root(),
        }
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
            .map(|state| state.state.as_str().to_string())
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
                state: SessionStateKind::Idle,
                recording: None,
                remote_episode_id: None,
                recording_timer: None,
                auto_stop_timer: None,
                transcribe_cancel: None,
                pending_text: None,
                stopped: false,
                available: true,
                availability_error: None,
                starting_utterance: false,
                pending_release: false,
                live_preparations: HashMap::new(),
            });
        }
        self.apply_selection(&wanted, false).await?;
        self.emit_providers(&wanted);
        self.inner.emit(ImeSessionEvent::idle(None));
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

    fn client_for(&self, provider_id: &str) -> Arc<tokio::sync::Mutex<EngineClient>> {
        if let Ok(guard) = self.inner.clients.lock() {
            if let Some(client) = guard.get(provider_id) {
                return Arc::clone(client);
            }
        }
        let data_root = self.root();
        let mut client = EngineClient::with_options(EngineClientOptions {
            data_root,
            provider_id: provider_id.to_string(),
            role: Some(EngineClientRole::Ime),
            client_id: Some(format!("{}:{provider_id}", self.inner.client_id)),
            binary_path: None,
            start_timeout_ms: None,
            platform: None,
        });
        let weak = Arc::downgrade(&self.inner);
        let provider = provider_id.to_string();
        client.on_event(move |event| {
            if let Some(inner) = weak.upgrade() {
                inner.handle_engine_event(&provider, event);
            }
        });
        let wrapped = Arc::new(tokio::sync::Mutex::new(client));
        if let Ok(mut guard) = self.inner.clients.lock() {
            if let Some(existing) = guard.get(provider_id) {
                return Arc::clone(existing);
            }
            guard.insert(provider_id.to_string(), Arc::clone(&wrapped));
        }
        wrapped
    }

    fn current_client(&self) -> Result<Arc<tokio::sync::Mutex<EngineClient>>, String> {
        let provider_id = {
            let guard = self.inner.lock_state();
            guard
                .as_ref()
                .map(|state| state.descriptor.id.clone())
                .ok_or_else(|| String::from("speech-multi IME session is not initialized"))?
        };
        Ok(self.client_for(&provider_id))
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
                let mut guard = client.lock().await;
                guard.close();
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
        let _client = self.client_for(provider_id);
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
        let (target, data_root, client_id) = {
            let guard = self.inner.lock_state();
            let Some(state) = guard.as_ref() else {
                return false;
            };
            (
                state.resolved.clone(),
                state.data_root.clone(),
                self.inner.client_id.clone(),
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
            Ok(outcome) => {
                if let Some(state) = self.inner.lock_state().as_mut() {
                    state.available = outcome.ok;
                    state.availability_error = if outcome.ok { None } else { outcome.error };
                }
                outcome.ok
            }
            Err(_) => false,
        }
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
        match event.action {
            TriggerAction::Press => self.handle_press(&event.source).await,
            TriggerAction::Release => self.handle_release().await,
            TriggerAction::Cancel => self.cancel_utterance().await,
            TriggerAction::Confirm => self.handle_confirm(),
        }
    }

    async fn handle_press(self: &Arc<Self>, source_id: &str) {
        let (state, trigger_mode) = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => (state.state, state.settings.trigger_mode),
                None => return,
            }
        };
        if state == SessionStateKind::Preview {
            return;
        }
        if state == SessionStateKind::Idle {
            {
                let mut guard = self.inner.lock_state();
                let Some(state) = guard.as_mut() else {
                    return;
                };
                if state.starting_utterance {
                    return;
                }
                state.starting_utterance = true;
                state.pending_release = false;
            }
            let source = if source_id == "floating-mic" {
                TriggerSourceKind::FloatingMic
            } else if trigger_mode == TriggerMode::Hold {
                TriggerSourceKind::HoldKey
            } else {
                TriggerSourceKind::ToggleKey
            };
            self.start_utterance(source).await;
            let finish = {
                let mut guard = self.inner.lock_state();
                let Some(state) = guard.as_mut() else {
                    return;
                };
                state.starting_utterance = false;
                let finish = state.pending_release
                    && state.settings.trigger_mode == TriggerMode::Hold
                    && state.state == SessionStateKind::Recording;
                state.pending_release = false;
                finish
            };
            if finish {
                self.finish_utterance().await;
            }
        } else if state == SessionStateKind::Recording && trigger_mode == TriggerMode::Toggle {
            self.finish_utterance().await;
        }
    }

    async fn handle_release(self: &Arc<Self>) {
        let decision = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if state.settings.trigger_mode != TriggerMode::Hold {
                false
            } else if state.state == SessionStateKind::Recording {
                true
            } else {
                if state.starting_utterance {
                    state.pending_release = true;
                }
                false
            }
        };
        if decision {
            self.finish_utterance().await;
        }
    }

    fn handle_confirm(&self) {
        let text = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if state.state != SessionStateKind::Preview {
                return;
            }
            let Some(text) = state.pending_text.take() else {
                return;
            };
            state.state = SessionStateKind::Idle;
            text
        };
        self.inner.emit(ImeSessionEvent::Commit { text });
        self.inner.emit(ImeSessionEvent::idle(None));
    }

    /// Begin a remote-microphone utterance.
    pub fn start_remote_utterance(&self, id: u64) -> bool {
        let accepted = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return false;
            };
            if state.stopped || state.state != SessionStateKind::Idle {
                false
            } else {
                state.remote_episode_id = Some(id);
                state.state = SessionStateKind::Recording;
                true
            }
        };
        if accepted {
            self.inner
                .emit(ImeSessionEvent::recording(TriggerSourceKind::Remote));
        }
        accepted
    }

    /// Finish one remote utterance and transcribe its WAV through the current provider.
    pub async fn finish_remote_utterance(self: &Arc<Self>, id: u64, audio: Vec<u8>) {
        let proceed = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if state.stopped
                || state.remote_episode_id != Some(id)
                || state.state != SessionStateKind::Recording
            {
                false
            } else {
                state.remote_episode_id = None;
                state.state = SessionStateKind::Transcribing;
                true
            }
        };
        if !proceed {
            return;
        }
        self.emit_simple_state("transcribing");
        self.transcribe_audio(audio).await;
    }

    fn emit_simple_state(&self, name: &str) {
        self.inner.emit(ImeSessionEvent::State {
            state: name.to_string(),
            message: None,
            trigger_source: None,
            preview_text: None,
            preserve_error: None,
            provider_name: None,
            preparation_phase: None,
        });
    }

    /// End a remote utterance that produced no usable audio.
    pub fn cancel_remote_utterance(&self, id: u64) {
        let idle = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if state.remote_episode_id != Some(id) {
                return;
            }
            state.remote_episode_id = None;
            if state.state == SessionStateKind::Recording {
                state.state = SessionStateKind::Idle;
                true
            } else {
                false
            }
        };
        if idle {
            self.inner.emit(ImeSessionEvent::idle(None));
        }
    }

    /// End any active remote capture without touching a local recording.
    pub fn cancel_remote_capture(&self) {
        let idle = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if state.remote_episode_id.is_none() {
                return;
            }
            state.remote_episode_id = None;
            if state.state == SessionStateKind::Recording {
                state.state = SessionStateKind::Idle;
                true
            } else {
                false
            }
        };
        if idle {
            self.inner.emit(ImeSessionEvent::idle(None));
        }
    }

    /// Toggle the local, system-microphone dictation path.
    pub async fn toggle_local_dictation(self: &Arc<Self>, source: TriggerSourceKind) {
        let (state, starting, stopped) = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => (state.state, state.starting_utterance, state.stopped),
                None => return,
            }
        };
        if stopped {
            return;
        }
        if state == SessionStateKind::Idle {
            {
                let mut guard = self.inner.lock_state();
                let Some(state) = guard.as_mut() else {
                    return;
                };
                if starting {
                    return;
                }
                state.starting_utterance = true;
            }
            self.start_utterance(source).await;
            if let Some(state) = self.inner.lock_state().as_mut() {
                state.starting_utterance = false;
            }
        } else if state == SessionStateKind::Recording {
            let has_recording = {
                let guard = self.inner.lock_state();
                guard
                    .as_ref()
                    .map(|state| state.recording.is_some())
                    .unwrap_or(false)
            };
            if has_recording {
                self.finish_utterance().await;
            }
        }
    }

    /// Cancel the current local or remote utterance.
    pub async fn cancel(self: &Arc<Self>) {
        self.cancel_utterance().await;
    }

    /// Confirm the previewed transcript.
    pub async fn confirm(self: &Arc<Self>) {
        self.handle_trigger(TriggerEvent {
            source: String::from("remote-function"),
            action: TriggerAction::Confirm,
        })
        .await;
    }

    /// Surface a remote-action failure through the same channel as dictation errors.
    pub fn report_error(&self, message: &str, code: Option<&str>) {
        self.inner
            .emit(ImeSessionEvent::error_event(message, code, Some(5_000)));
    }

    async fn start_utterance(self: &Arc<Self>, trigger_source: TriggerSourceKind) {
        let available = {
            let guard = self.inner.lock_state();
            guard.as_ref().map(|state| state.available).unwrap_or(false)
        };
        if !available {
            let _ = self.recheck_availability().await;
        }
        let (available, availability_error, provider_id) = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => (
                    state.available,
                    state.availability_error.clone(),
                    state.descriptor.id.clone(),
                ),
                None => (false, None, String::new()),
            }
        };
        if !available {
            let message = availability_error
                .unwrap_or_else(|| String::from("speech-multi selected provider is unavailable"));
            self.inner.emit(ImeSessionEvent::error_event(
                message,
                Some("insufficient-vram"),
                Some(5_000),
            ));
            return;
        }
        let client = self.client_for(&provider_id);
        let status = {
            let mut guard = client.lock().await;
            guard.status().await
        };
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                self.inner.emit(ImeSessionEvent::error_event(
                    error.message,
                    error.code.as_deref(),
                    Some(5_000),
                ));
                return;
            }
        };
        let phase = status
            .preparation
            .get("phase")
            .and_then(Value::as_str)
            .map(str::to_string);
        if !matches!(phase.as_deref(), Some("ready" | "standby" | "waking")) {
            self.inner.emit(ImeSessionEvent::error_event(
                format!(
                    "speech-multi provider {provider_id} is not prepared ({}); prepare it first",
                    phase.as_deref().unwrap_or("unknown")
                ),
                Some("not-prepared"),
                Some(5_000),
            ));
            return;
        }
        let device = {
            let guard = self.inner.lock_state();
            guard
                .as_ref()
                .and_then(|state| state.settings.microphone.clone())
        };
        let recording = start_recording(RecorderOptions {
            device: device.as_deref(),
            max_seconds: None,
            tool: None,
            environment: &self.inner.environment,
        })
        .await;
        let recording = match recording {
            Ok(recording) => recording,
            Err(message) => {
                self.inner
                    .emit(ImeSessionEvent::error_event(message, None, Some(5_000)));
                return;
            }
        };
        let path = recording.path().to_path_buf();
        let (vad_auto_stop, limit) = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            state.recording = Some(recording);
            state.state = SessionStateKind::Recording;
            let limit = state
                .settings
                .max_recording_seconds
                .unwrap_or(state.visible.max_recording_seconds as f64);
            (state.settings.vad_auto_stop, limit)
        };
        self.inner.emit(ImeSessionEvent::recording(trigger_source));
        if vad_auto_stop {
            self.start_silence_watcher(path);
        }
        if limit > 0.0 {
            let session = Arc::clone(self);
            let handle = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs_f64(limit)).await;
                session.finish_utterance().await;
            });
            if let Some(state) = self.inner.lock_state().as_mut() {
                state.recording_timer = Some(handle.abort_handle());
            }
        }
    }

    async fn finish_utterance(self: &Arc<Self>) {
        let recording = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if state.state != SessionStateKind::Recording || state.recording.is_none() {
                return;
            }
            if let Some(timer) = state.recording_timer.take() {
                timer.abort();
            }
            if let Some(timer) = state.auto_stop_timer.take() {
                timer.abort();
            }
            let recording = state.recording.take();
            state.state = SessionStateKind::Transcribing;
            recording
        };
        self.emit_simple_state("transcribing");
        let Some(recording) = recording else {
            return;
        };
        let audio = match recording.stop().await {
            Ok(audio) => audio,
            Err(message) => {
                if let Some(state) = self.inner.lock_state().as_mut() {
                    state.state = SessionStateKind::Idle;
                }
                self.inner
                    .emit(ImeSessionEvent::error_event(message, None, Some(5_000)));
                self.inner.emit(ImeSessionEvent::idle(Some(true)));
                return;
            }
        };
        let stopped = {
            let guard = self.inner.lock_state();
            guard.as_ref().map(|state| state.stopped).unwrap_or(true)
        };
        if stopped {
            return;
        }
        self.transcribe_audio(audio).await;
    }

    async fn transcribe_audio(&self, audio: Vec<u8>) {
        let cancel = CancellationToken::new();
        let (provider_id, descriptor, settings) = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            state.transcribe_cancel = Some(cancel.clone());
            (
                state.descriptor.id.clone(),
                state.descriptor.clone(),
                state.settings.clone(),
            )
        };
        let hotwords = hotwords_for(&descriptor, &settings);
        let client = self.client_for(&provider_id);
        let result = {
            let mut guard = client.lock().await;
            guard
                .transcribe(&audio, &settings.language, hotwords.as_deref())
                .await
        };
        if cancel.is_cancelled() {
            return;
        }
        if let Some(state) = self.inner.lock_state().as_mut() {
            state.transcribe_cancel = None;
        }
        let stopped = {
            let guard = self.inner.lock_state();
            guard.as_ref().map(|state| state.stopped).unwrap_or(true)
        };
        if stopped {
            return;
        }
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                if let Some(state) = self.inner.lock_state().as_mut() {
                    state.state = SessionStateKind::Idle;
                }
                self.inner.emit(ImeSessionEvent::error_event(
                    error.message,
                    error.code.as_deref(),
                    Some(5_000),
                ));
                self.inner.emit(ImeSessionEvent::idle(Some(true)));
                return;
            }
        };
        let auto_commit = {
            let guard = self.inner.lock_state();
            guard
                .as_ref()
                .map(|state| state.settings.auto_commit)
                .unwrap_or(true)
        };
        match classify_transcript(&result.text, auto_commit) {
            TranscriptOutcome::Empty => {
                if let Some(state) = self.inner.lock_state().as_mut() {
                    state.state = SessionStateKind::Idle;
                }
                self.inner.emit(ImeSessionEvent::error_event(
                    "未识别到有效语音",
                    Some("empty-transcript"),
                    Some(5_000),
                ));
                self.inner.emit(ImeSessionEvent::idle(Some(true)));
            }
            TranscriptOutcome::Commit(text) => {
                if let Some(state) = self.inner.lock_state().as_mut() {
                    state.state = SessionStateKind::Idle;
                }
                self.inner.emit(ImeSessionEvent::Commit { text });
                self.inner.emit(ImeSessionEvent::idle(None));
            }
            TranscriptOutcome::Preview(text) => {
                if let Some(state) = self.inner.lock_state().as_mut() {
                    state.pending_text = Some(text.clone());
                    state.state = SessionStateKind::Preview;
                }
                self.inner.emit(ImeSessionEvent::State {
                    state: String::from("preview"),
                    message: None,
                    trigger_source: None,
                    preview_text: Some(text.clone()),
                    preserve_error: None,
                    provider_name: None,
                    preparation_phase: None,
                });
                self.inner.emit(ImeSessionEvent::Preview { text });
            }
        }
    }

    async fn cancel_utterance(self: &Arc<Self>) {
        let (recording, cancel) = {
            let mut guard = self.inner.lock_state();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if let Some(timer) = state.recording_timer.take() {
                timer.abort();
            }
            if let Some(timer) = state.auto_stop_timer.take() {
                timer.abort();
            }
            let recording = state.recording.take();
            let cancel = state.transcribe_cancel.take();
            (recording, cancel)
        };
        if let Some(recording) = recording {
            let _ = recording.cancel().await;
        }
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        if let Some(state) = self.inner.lock_state().as_mut() {
            state.remote_episode_id = None;
            state.pending_text = None;
            state.state = SessionStateKind::Idle;
        }
        self.inner.emit(ImeSessionEvent::idle(None));
    }

    fn start_silence_watcher(self: &Arc<Self>, path: PathBuf) {
        let session = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let mut detector = SilenceAutoStop::new(AutoStopOptions::default());
            let mut offset: u64 = 44;
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                match read_tail(&path, offset).await {
                    Ok(Some((bytes, next_offset))) => {
                        offset = next_offset;
                        if detector.push(&bytes) {
                            session.finish_utterance().await;
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {}
                }
            }
        });
        if let Some(state) = self.inner.lock_state().as_mut() {
            state.auto_stop_timer = Some(handle.abort_handle());
        }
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
        let result = {
            let mut guard = client.lock().await;
            guard.prepare().await
        };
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
        let result = {
            let mut guard = client.lock().await;
            guard.cancel().await
        };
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
                .map(|state| state.state == SessionStateKind::Idle)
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
        let client = self.client_for(&provider_id);
        let status = {
            let mut guard = client.lock().await;
            guard.status().await
        }
        .map_err(|error| error.message)?;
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
            state.state.as_str().to_string(),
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
        self.cancel_utterance().await;
        let (data_root, client_id) = {
            let guard = self.inner.lock_state();
            match guard.as_ref() {
                Some(state) => (state.data_root.clone(), self.inner.client_id.clone()),
                None => return,
            }
        };
        let _ = release_client_selection(&data_root, &client_id).await;
        let clients: Vec<Arc<tokio::sync::Mutex<EngineClient>>> = self
            .inner
            .clients
            .lock()
            .ok()
            .map(|mut map| map.drain().map(|(_, client)| client).collect())
            .unwrap_or_default();
        for client in clients {
            let mut guard = client.lock().await;
            guard.close();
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
