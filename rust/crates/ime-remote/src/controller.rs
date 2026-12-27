//! Own the optional G9N9N remote for the IME.

use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use crate::actions::executor::{
    RemoteActionExecutor, RemoteActionExecutorOptions, RemoteImeActions,
};
use crate::actions::{load_platform_actions, Environment, PlatformActions};
use crate::config::{
    default_remote_settings, read_remote_settings_for, validate_remote_settings,
    write_remote_settings_for, RemoteSettings,
};
use crate::key_session::{watch_keys, KeySession, KeySessionEvent, KeySessionHooks};
use crate::keys::RemoteKey;
use crate::platform::{
    access_for, load_backend, AccessOptions, AccessState, AccessStatus, Backend, ListOptions,
    Remote,
};
use crate::voice_firmware::{profile_for_firmware, resolve_firmware_profile};
use crate::voice_session::{
    BackendVoiceOpener, FinishedCapture, MicMode, SessionHooks, TransportOpener, VoiceSession,
};

/// Shortest remote press worth sending to the recognizer.
pub const MIN_REMOTE_UTTERANCE_SECONDS: f64 = 0.3;

/// Where remote voice audio and key actions go in a live helper.
pub trait RemoteVoiceSink: Send + Sync {
    fn start(&self, id: u64) -> bool;
    /// Enqueue a finished capture synchronously; true means the IME accepted it.
    fn finish(&self, id: u64, wav: Vec<u8>) -> bool;
    fn cancel(&self, id: u64);
    fn cancel_active(&self);
}

/// Status shown by the settings page; it is not a connectivity guarantee.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStatus {
    pub enabled: bool,
    pub address: Option<String>,
    pub active: bool,
    pub voice_connected: bool,
    pub keys_connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_action_error: Option<String>,
}

/// The complete state the local settings page reads.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteControllerState {
    pub platform: String,
    pub settings: RemoteSettings,
    pub devices: Vec<Remote>,
    pub access: AccessState,
    pub keyboard_access: AccessState,
    pub status: RemoteStatus,
    pub keys: Vec<RemoteKey>,
}

type LoadBackendFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<Arc<dyn Backend>>> + Send>> + Send + Sync>;
type LoadPlatformActionsFn = Arc<dyn Fn() -> Option<Arc<PlatformActions>> + Send + Sync>;

/// Options for the controller.
pub struct RemoteControllerOptions {
    pub environment: Environment,
    pub platform: String,
    pub live: bool,
    pub ime: Arc<dyn RemoteImeActions>,
    pub remote_voice: Option<Arc<dyn RemoteVoiceSink>>,
    pub report_error: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub load_backend: Option<LoadBackendFn>,
    pub load_platform_actions: Option<LoadPlatformActionsFn>,
}

impl RemoteControllerOptions {
    /// Options for one platform with the shipped loaders.
    pub fn new(
        ime: Arc<dyn RemoteImeActions>,
        platform: &str,
        environment: Environment,
        live: bool,
    ) -> Self {
        Self {
            environment,
            platform: platform.to_string(),
            live,
            ime,
            remote_voice: None,
            report_error: None,
            load_backend: None,
            load_platform_actions: None,
        }
    }
}

struct ControllerInner {
    settings: RemoteSettings,
    status: RemoteStatus,
    generation: u64,
    started: bool,
    disposed: bool,
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn read_recover<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Manage settings, optional device links and the remote settings page state.
pub struct RemoteController {
    options: RemoteControllerOptions,
    state: Arc<Mutex<ControllerInner>>,
    backend: tokio::sync::Mutex<Option<Option<Arc<dyn Backend>>>>,
    platform_actions: RwLock<Option<Arc<PlatformActions>>>,
    executor: Mutex<Option<Arc<RemoteActionExecutor>>>,
    voice: Mutex<Option<Arc<VoiceSession>>>,
    keys: Mutex<Option<KeySession>>,
    key_loop_stop: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
}

impl RemoteController {
    pub fn new(options: RemoteControllerOptions) -> Self {
        let status = RemoteStatus {
            enabled: false,
            address: None,
            active: false,
            voice_connected: false,
            keys_connected: false,
            key_path: None,
            last_error: None,
            last_action_error: None,
        };
        Self {
            options,
            state: Arc::new(Mutex::new(ControllerInner {
                settings: default_remote_settings(),
                status,
                generation: 0,
                started: false,
                disposed: false,
            })),
            backend: tokio::sync::Mutex::new(None),
            platform_actions: RwLock::new(None),
            executor: Mutex::new(None),
            voice: Mutex::new(None),
            keys: Mutex::new(None),
            key_loop_stop: Mutex::new(None),
        }
    }

    /// Load settings, resolve platform services, and start the link when configured.
    pub async fn init(&self) {
        match read_remote_settings_for(&self.options.environment, &self.options.platform).await {
            Ok(settings) => {
                lock_recover(&self.state).settings = settings;
            }
            Err(error) => {
                lock_recover(&self.state).settings = default_remote_settings();
                self.set_error(error.to_string());
            }
        }
        let actions = match &self.options.load_platform_actions {
            Some(loader) => loader(),
            None => load_platform_actions(&self.options.platform, &self.options.environment),
        };
        *self
            .platform_actions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = actions.clone();
        let state_for_settings = self.state.clone();
        let report_error_option = self.options.report_error.clone();
        let state_for_report = self.state.clone();
        let report_error: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |message: String| {
            lock_recover(&state_for_report).status.last_action_error = Some(message.clone());
            if let Some(report) = &report_error_option {
                report(message);
            }
        });
        let executor = Arc::new(RemoteActionExecutor::new(RemoteActionExecutorOptions {
            settings: Arc::new(move || lock_recover(&state_for_settings).settings.clone()),
            platform_actions: actions,
            ime: self.options.ime.clone(),
            run_command: None,
            report_error: Some(report_error),
            repeat: Default::default(),
        }));
        *lock_recover(&self.executor) = Some(executor);
        {
            let mut inner = lock_recover(&self.state);
            inner.started = true;
        }
        self.apply_links().await;
    }

    /// Current settings (useful for tests and the settings page).
    pub fn current_settings(&self) -> RemoteSettings {
        lock_recover(&self.state).settings.clone()
    }

    /// Current status snapshot.
    pub fn current_status(&self) -> RemoteStatus {
        lock_recover(&self.state).status.clone()
    }

    /// Validate, store and apply settings from the settings page.
    pub async fn update_settings(
        &self,
        value: &serde_json::Value,
    ) -> Result<RemoteControllerState, String> {
        let next = validate_remote_settings(value).map_err(|error| error.to_string())?;
        write_remote_settings_for(&next, &self.options.environment, &self.options.platform)
            .await
            .map_err(|error| error.to_string())?;
        let link_changed = {
            let mut inner = lock_recover(&self.state);
            let changed =
                next.enabled != inner.settings.enabled || next.address != inner.settings.address;
            inner.settings = next.clone();
            changed
        };
        if let Some(executor) = lock_recover(&self.executor).as_ref() {
            executor.reset();
        }
        if link_changed {
            self.apply_links().await;
        } else {
            let mut inner = lock_recover(&self.state);
            inner.status.enabled = next.enabled;
            inner.status.address = next.address.clone();
        }
        Ok(self.describe(false).await)
    }

    /// Read everything the settings page renders.
    pub async fn describe(&self, fresh: bool) -> RemoteControllerState {
        let backend = self.ensure_backend().await;
        let (settings, status) = {
            let inner = lock_recover(&self.state);
            (inner.settings.clone(), inner.status.clone())
        };
        let mut devices = Vec::new();
        let access;
        match &backend {
            Some(backend) => {
                devices = backend.list(ListOptions { fresh }).await;
                access = backend
                    .access(settings.address.as_deref(), AccessOptions { fresh })
                    .await;
            }
            None => {
                access = access_for(&self.options.platform);
            }
        }
        let platform_actions = read_recover(&self.platform_actions).clone();
        let keyboard_access = match platform_actions {
            Some(actions) => actions.keyboard.access().await,
            None => AccessState {
                state: AccessStatus::Unsupported,
                detail: Some(format!(
                    "no system-action backend for {}",
                    self.options.platform
                )),
                steps: None,
            },
        };
        RemoteControllerState {
            platform: self.options.platform.clone(),
            settings,
            devices,
            access,
            keyboard_access,
            status,
            keys: RemoteKey::ALL.to_vec(),
        }
    }

    /// Stop links and release all resources.
    pub async fn dispose(&self) {
        {
            let mut inner = lock_recover(&self.state);
            if inner.disposed {
                return;
            }
            inner.disposed = true;
            inner.generation += 1;
        }
        self.stop_links().await;
        if let Some(executor) = lock_recover(&self.executor).take() {
            executor.dispose();
        }
        let actions = read_recover(&self.platform_actions).clone();
        if let Some(actions) = actions {
            let _ = actions.keyboard.dispose().await;
        }
    }

    fn set_error(&self, message: impl Into<String>) {
        lock_recover(&self.state).status.last_error = Some(message.into());
    }

    async fn ensure_backend(&self) -> Option<Arc<dyn Backend>> {
        let mut guard = self.backend.lock().await;
        if guard.is_none() {
            let loaded = match &self.options.load_backend {
                Some(loader) => loader().await,
                None => load_backend(&self.options.platform).await,
            };
            *guard = Some(loaded);
        }
        guard.as_ref().and_then(|entry| entry.clone())
    }

    async fn stop_links(&self) {
        {
            let mut inner = lock_recover(&self.state);
            inner.generation += 1;
        }
        if let Some(flag) = lock_recover(&self.key_loop_stop).take() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let keys = lock_recover(&self.keys).take();
        if let Some(keys) = keys {
            keys.stop();
            keys.done().await;
        }
        let voice = lock_recover(&self.voice).take();
        if let Some(voice) = voice {
            voice.stop().await;
        }
        if let Some(remote_voice) = &self.options.remote_voice {
            remote_voice.cancel_active();
        }
        let mut inner = lock_recover(&self.state);
        inner.status.active = false;
        inner.status.voice_connected = false;
        inner.status.keys_connected = false;
        inner.status.key_path = None;
    }

    async fn apply_links(&self) {
        self.stop_links().await;
        let (enabled, address) = {
            let mut inner = lock_recover(&self.state);
            inner.status.enabled = inner.settings.enabled;
            inner.status.address = inner.settings.address.clone();
            (inner.settings.enabled, inner.settings.address.clone())
        };
        let (started, live, disposed) = {
            let inner = lock_recover(&self.state);
            (inner.started, self.options.live, inner.disposed)
        };
        if !started || !live || disposed {
            return;
        }
        if !enabled {
            return;
        }
        let Some(address) = address else {
            self.set_error("remote is enabled but no remote address has been selected");
            return;
        };
        let Some(backend) = self.ensure_backend().await else {
            self.set_error("no remote platform backend is available on this host");
            return;
        };
        let generation = lock_recover(&self.state).generation;
        let reported_firmware = backend.firmware(&address).await;
        {
            let inner = lock_recover(&self.state);
            if inner.generation != generation || inner.disposed {
                return;
            }
        }
        let override_profile = self
            .options
            .environment
            .get("G9N9N_VOICE_PROFILE")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let mut profile = profile_for_firmware(reported_firmware.as_deref());
        if let Some(raw) = &override_profile {
            let resolved = resolve_firmware_profile(Some(raw));
            profile = resolved.profile;
            if !resolved.problems.is_empty() {
                self.set_error(resolved.problems.join("; "));
            }
        }

        let state_for_start = self.state.clone();
        let remote_voice = self.options.remote_voice.clone();
        let report_busy = self.options.report_error.clone();
        let on_start: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |id: u64| {
            if lock_recover(&state_for_start).generation != generation {
                return;
            }
            if let Some(remote_voice) = &remote_voice {
                if !remote_voice.start(id) {
                    lock_recover(&state_for_start).status.last_error = Some(
                        "remote voice key pressed while the IME was busy".to_string(),
                    );
                    if let Some(report) = &report_busy {
                        report(String::from("语音按键未生效：当前正在录音或转写"));
                    }
                }
            }
        });
        let state_for_capture = self.state.clone();
        let remote_voice_capture = self.options.remote_voice.clone();
        let on_capture: Arc<dyn Fn(FinishedCapture) + Send + Sync> =
            Arc::new(move |capture: FinishedCapture| {
                if lock_recover(&state_for_capture).generation != generation {
                    return;
                }
                if capture.seconds < MIN_REMOTE_UTTERANCE_SECONDS {
                    if let Some(remote_voice) = &remote_voice_capture {
                        remote_voice.cancel(capture.id);
                    }
                    return;
                }
                if let Some(remote_voice) = remote_voice_capture.clone() {
                    let state = state_for_capture.clone();
                    if !remote_voice.finish(capture.id, capture.wav) {
                        lock_recover(&state).status.last_error = Some(String::from(
                            "remote voice capture was rejected by the IME",
                        ));
                    }
                }
            });
        let state_for_empty = self.state.clone();
        let remote_voice_empty = self.options.remote_voice.clone();
        let on_empty: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |id: u64| {
            if lock_recover(&state_for_empty).generation != generation {
                return;
            }
            if let Some(remote_voice) = &remote_voice_empty {
                remote_voice.cancel(id);
            }
        });
        let state_for_link = self.state.clone();
        let on_link: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |connected: bool| {
            let mut inner = lock_recover(&state_for_link);
            if inner.generation != generation {
                return;
            }
            inner.status.voice_connected = connected;
        });
        let state_for_status = self.state.clone();
        let on_status: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |message: String| {
            let mut inner = lock_recover(&state_for_status);
            if inner.generation != generation {
                return;
            }
            inner.status.last_error = Some(message);
        });
        let hooks = SessionHooks {
            on_start,
            on_capture,
            on_empty,
            on_link,
            on_voice_key: None,
            on_status: Some(on_status),
        };
        let opener: Arc<dyn TransportOpener> =
            Arc::new(BackendVoiceOpener::new(backend.clone(), address.clone()));
        let voice = Arc::new(VoiceSession::new(
            opener,
            hooks,
            profile.clone(),
            MicMode::Remote,
            profile.keep_alive_ms,
            Some(address.clone()),
        ));
        *lock_recover(&self.voice) = Some(voice.clone());
        voice.start();

        let key_loop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *lock_recover(&self.key_loop_stop) = Some(key_loop_flag.clone());
        let state_for_publish = self.state.clone();
        let executor_handle = lock_recover(&self.executor).as_ref().cloned();
        let publish: Arc<dyn Fn(KeySessionEvent) + Send + Sync> =
            Arc::new(move |event: KeySessionEvent| match event {
                KeySessionEvent::Routed(routed) => {
                    if let Some(executor) = &executor_handle {
                        executor.handle_event(routed);
                    }
                }
                KeySessionEvent::Status {
                    keys,
                    key_path,
                    reason,
                } => {
                    let mut inner = lock_recover(&state_for_publish);
                    if inner.generation != generation {
                        return;
                    }
                    inner.status.keys_connected = keys;
                    if let Some(key_path) = key_path {
                        inner.status.key_path = Some(key_path.as_str().to_string());
                    }
                    if let Some(reason) = reason {
                        inner.status.last_error = Some(reason);
                    }
                }
            });
        let state_for_path = self.state.clone();
        let on_path: Arc<dyn Fn(crate::platform::KeyPath) + Send + Sync> = Arc::new(move |path| {
            let mut inner = lock_recover(&state_for_path);
            if inner.generation != generation {
                return;
            }
            inner.status.key_path = Some(path.as_str().to_string());
        });
        let state_for_stopped = self.state.clone();
        let flag_for_stopped = key_loop_flag.clone();
        let is_stopped: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            flag_for_stopped.load(std::sync::atomic::Ordering::SeqCst)
                || lock_recover(&state_for_stopped).generation != generation
        });
        let keys = watch_keys(
            backend,
            address,
            KeySessionHooks {
                publish,
                on_path: Some(on_path),
                is_stopped,
            },
        );
        *lock_recover(&self.keys) = Some(keys);
        {
            let mut inner = lock_recover(&self.state);
            inner.status.active = true;
            inner.status.last_error = None;
        }
    }
}
