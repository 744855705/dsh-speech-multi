//! The always-on ear on the remote.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::atvv::{
    get_capabilities_frame, microphone_extend_frame, parse_capabilities, parse_control,
    ControlEvent,
};
use crate::device_assignment::frame_belongs_to;
use crate::frame_classifier::{classify_frame, FrameKind};
use crate::platform::{Backend, RemoteFrameSource, VoiceHandlers, VoiceTransport};
use crate::voice_episodes::{EpisodeSink, FinishedEpisode, VoiceEpisodes};
use crate::voice_firmware::{FirmwareProfile, REFERENCE_FIRMWARE};

/// One finished utterance.
pub type FinishedCapture = FinishedEpisode;

/// Which microphone a press of the voice key drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicMode {
    Remote,
    System,
}

/// Wait between reconnect attempts.
pub const RETRY_MS: u64 = 2_000;

/// Longest a connected link may go without any frame.
pub const IDLE_WATCHDOG_MS: u64 = 10 * 60_000;

/// What the session reports.
#[derive(Clone)]
pub struct SessionHooks {
    pub on_start: Arc<dyn Fn(u64) + Send + Sync>,
    pub on_capture: Arc<dyn Fn(FinishedCapture) + Send + Sync>,
    pub on_empty: Arc<dyn Fn(u64) + Send + Sync>,
    pub on_link: Arc<dyn Fn(bool) + Send + Sync>,
    pub on_voice_key: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for SessionHooks {
    fn default() -> Self {
        Self {
            on_start: Arc::new(|_| {}),
            on_capture: Arc::new(|_| {}),
            on_empty: Arc::new(|_| {}),
            on_link: Arc::new(|_| {}),
            on_voice_key: None,
        }
    }
}

impl SessionHooks {
    pub fn new<F1, F2, F3, F4>(on_start: F1, on_capture: F2, on_empty: F3, on_link: F4) -> Self
    where
        F1: Fn(u64) + Send + Sync + 'static,
        F2: Fn(FinishedCapture) + Send + Sync + 'static,
        F3: Fn(u64) + Send + Sync + 'static,
        F4: Fn(bool) + Send + Sync + 'static,
    {
        Self {
            on_start: Arc::new(on_start),
            on_capture: Arc::new(on_capture),
            on_empty: Arc::new(on_empty),
            on_link: Arc::new(on_link),
            on_voice_key: None,
        }
    }

    pub fn with_voice_key<F>(mut self, handler: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_voice_key = Some(Arc::new(handler));
        self
    }
}

/// Opens a transport; a platform backend supplies this.
#[async_trait]
pub trait TransportOpener: Send + Sync {
    async fn open(&self, handlers: VoiceHandlers) -> Result<Arc<dyn VoiceTransport>, String>;
}

/// Opens a voice transport from a backend and address.
pub struct BackendVoiceOpener {
    backend: Arc<dyn Backend>,
    address: String,
}

impl BackendVoiceOpener {
    pub fn new(backend: Arc<dyn Backend>, address: impl Into<String>) -> Self {
        Self {
            backend,
            address: address.into(),
        }
    }
}

#[async_trait]
impl TransportOpener for BackendVoiceOpener {
    async fn open(&self, handlers: VoiceHandlers) -> Result<Arc<dyn VoiceTransport>, String> {
        self.backend.open_voice(&self.address, handlers).await
    }
}

struct SessionSink {
    hooks: SessionHooks,
}

impl EpisodeSink for SessionSink {
    fn on_start(&mut self, id: u64) {
        (self.hooks.on_start)(id);
    }

    fn on_capture(&mut self, episode: FinishedEpisode) {
        (self.hooks.on_capture)(episode);
    }

    fn on_empty(&mut self, id: u64) {
        (self.hooks.on_empty)(id);
    }
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

struct SessionShared {
    stopped: AtomicBool,
    mode: Mutex<MicMode>,
    ready: AtomicBool,
    recording: AtomicBool,
}

enum SessionCommand {
    Stop,
    SetMode(MicMode),
}

struct ConnectionCore {
    hooks: SessionHooks,
    episodes: VoiceEpisodes<SessionSink>,
    mode: MicMode,
    frame_size: Option<usize>,
    version: Option<u16>,
    session_id: Option<u8>,
    press_pending: bool,
    press_sent: bool,
    keep_alive_ms: u64,
    profile: FirmwareProfile,
    shared: Arc<SessionShared>,
    keepalive_deadline: Option<Instant>,
}

impl ConnectionCore {
    fn new(
        hooks: SessionHooks,
        profile: FirmwareProfile,
        mode: MicMode,
        keep_alive_ms: u64,
        shared: Arc<SessionShared>,
    ) -> Self {
        Self {
            episodes: VoiceEpisodes::new(SessionSink {
                hooks: hooks.clone(),
            }),
            hooks,
            mode,
            frame_size: None,
            version: None,
            session_id: None,
            press_pending: false,
            press_sent: false,
            keep_alive_ms,
            profile,
            shared,
            keepalive_deadline: None,
        }
    }

    fn reset_for_connection(&mut self) {
        self.frame_size = None;
        self.version = None;
        self.session_id = None;
        self.keepalive_deadline = None;
        self.reset_press();
        self.shared.ready.store(false, Ordering::SeqCst);
        self.shared.recording.store(false, Ordering::SeqCst);
    }

    fn reset_press(&mut self) {
        self.press_pending = false;
        self.press_sent = false;
    }

    fn stop_keepalive(&mut self) {
        self.keepalive_deadline = None;
    }

    fn arm_keepalive_if_needed(&mut self) {
        if self.keepalive_deadline.is_some() {
            return;
        }
        if self.keep_alive_ms == 0
            || self.mode != MicMode::Remote
            || self.version.is_none()
            || self.session_id.is_none()
        {
            return;
        }
        self.keepalive_deadline = Some(Instant::now() + Duration::from_millis(self.keep_alive_ms));
    }

    fn set_mode(&mut self, next: MicMode) {
        if next == self.mode {
            return;
        }
        self.mode = next;
        *lock_recover(&self.shared.mode) = next;
        self.stop_keepalive();
        self.session_id = None;
        self.reset_press();
        if next == MicMode::System {
            self.episodes.reset();
        }
    }

    fn adopt_capabilities(&mut self, data: &[u8]) -> bool {
        if self.frame_size.is_some() {
            return false;
        }
        let Some(caps) = parse_capabilities(data) else {
            return false;
        };
        self.frame_size = Some(caps.frame_size as usize);
        self.version = Some(caps.version);
        self.episodes
            .set_capabilities(Some(caps.frame_size as usize), caps.sample_rate);
        self.shared.ready.store(true, Ordering::SeqCst);
        true
    }

    fn on_frame(&mut self, data: &[u8]) {
        if self.mode == MicMode::System {
            if self.adopt_capabilities(data) {
                if self.episodes.is_open() {
                    self.arm_keepalive_if_needed();
                }
                return;
            }
            if classify_frame(data, self.frame_size) == FrameKind::Audio {
                if !self.press_pending || self.press_sent {
                    return;
                }
                self.press_sent = true;
                if let Some(on_voice_key) = &self.hooks.on_voice_key {
                    on_voice_key();
                }
                return;
            }
            match parse_control(data, &self.profile.control) {
                ControlEvent::AudioStart { .. } => {
                    self.press_pending = true;
                    self.press_sent = false;
                }
                ControlEvent::AudioStop { .. } => self.reset_press(),
                _ => {}
            }
            return;
        }
        if self.adopt_capabilities(data) {
            if self.episodes.is_open() {
                self.arm_keepalive_if_needed();
            }
            return;
        }
        if classify_frame(data, self.frame_size) == FrameKind::Audio {
            self.episodes.audio(data);
            self.shared
                .recording
                .store(self.episodes.is_open(), Ordering::SeqCst);
            return;
        }
        let event = parse_control(data, &self.profile.control);
        match event {
            ControlEvent::AudioStart { session_id } => {
                self.session_id = session_id;
                self.arm_keepalive_if_needed();
            }
            ControlEvent::AudioStop { .. } => {
                self.stop_keepalive();
                self.session_id = None;
            }
            _ => {}
        }
        self.episodes.accept(event);
        self.shared
            .recording
            .store(self.episodes.is_open(), Ordering::SeqCst);
    }

    fn on_keepalive_tick(&mut self, transport: &Arc<dyn VoiceTransport>, now: Instant) {
        let Some(deadline) = self.keepalive_deadline else {
            return;
        };
        if now < deadline {
            return;
        }
        self.keepalive_deadline = None;
        if self.mode != MicMode::Remote {
            return;
        }
        let (Some(version), Some(session_id)) = (self.version, self.session_id) else {
            return;
        };
        let Some(frame) = microphone_extend_frame(version, session_id) else {
            return;
        };
        if transport.write(&frame) {
            self.keepalive_deadline =
                Some(Instant::now() + Duration::from_millis(self.keep_alive_ms));
        }
    }

    fn link_lost(&mut self) {
        self.stop_keepalive();
        self.session_id = None;
        self.version = None;
        self.frame_size = None;
        self.reset_press();
        self.episodes.link_ended();
        self.shared.recording.store(false, Ordering::SeqCst);
        self.shared.ready.store(false, Ordering::SeqCst);
    }
}

async fn wait_retry(
    core: &mut ConnectionCore,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    shared: &Arc<SessionShared>,
) -> bool {
    let deadline = Instant::now() + Duration::from_millis(RETRY_MS);
    loop {
        if shared.stopped.load(Ordering::SeqCst) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep(remaining) => return false,
            command = commands.recv() => {
                match command {
                    Some(SessionCommand::SetMode(next)) => core.set_mode(next),
                    Some(SessionCommand::Stop) | None => {
                        shared.stopped.store(true, Ordering::SeqCst);
                        return true;
                    }
                }
            }
        }
    }
}

/// Keep one transport open and turn each streaming episode into a capture.
pub struct VoiceSession {
    open: Arc<dyn TransportOpener>,
    hooks: SessionHooks,
    profile: FirmwareProfile,
    keep_alive_ms: u64,
    selected_address: Option<String>,
    shared: Arc<SessionShared>,
    commands: mpsc::UnboundedSender<SessionCommand>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<SessionCommand>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl VoiceSession {
    pub fn new(
        open: Arc<dyn TransportOpener>,
        hooks: SessionHooks,
        profile: FirmwareProfile,
        mode: MicMode,
        keep_alive_ms: u64,
        selected_address: Option<String>,
    ) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            open,
            hooks,
            profile,
            keep_alive_ms,
            selected_address,
            shared: Arc::new(SessionShared {
                stopped: AtomicBool::new(false),
                mode: Mutex::new(mode),
                ready: AtomicBool::new(false),
                recording: AtomicBool::new(false),
            }),
            commands: sender,
            receiver: Mutex::new(Some(receiver)),
            task: Mutex::new(None),
        }
    }

    /// Begin connecting, and keep reconnecting until stop().
    pub fn start(&self) {
        self.shared.stopped.store(false, Ordering::SeqCst);
        let Some(receiver) = lock_recover(&self.receiver).take() else {
            return;
        };
        let open = self.open.clone();
        let hooks = self.hooks.clone();
        let profile = self.profile.clone();
        let keep_alive_ms = self.keep_alive_ms;
        let selected_address = self.selected_address.clone();
        let shared = self.shared.clone();
        let mode = *lock_recover(&self.shared.mode);
        let handle = tokio::spawn(async move {
            run_session(
                open,
                hooks,
                profile,
                mode,
                keep_alive_ms,
                selected_address,
                shared,
                receiver,
            )
            .await;
        });
        *lock_recover(&self.task) = Some(handle);
    }

    pub fn mic_mode(&self) -> MicMode {
        *lock_recover(&self.shared.mode)
    }

    /// Change which microphone a press drives.
    pub fn set_mic_mode(&self, next: MicMode) {
        {
            let mut mode = lock_recover(&self.shared.mode);
            if *mode == next {
                return;
            }
            *mode = next;
        }
        let _ = self.commands.send(SessionCommand::SetMode(next));
    }

    /// Close the transport and stop reconnecting.
    pub async fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        let _ = self.commands.send(SessionCommand::Stop);
        let handle = lock_recover(&self.task).take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Whether a stream is being received right now.
    pub fn recording(&self) -> bool {
        self.shared.recording.load(Ordering::SeqCst)
    }

    /// Whether the capability exchange has completed.
    pub fn ready(&self) -> bool {
        self.shared.ready.load(Ordering::SeqCst)
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    open: Arc<dyn TransportOpener>,
    hooks: SessionHooks,
    profile: FirmwareProfile,
    mode: MicMode,
    keep_alive_ms: u64,
    selected_address: Option<String>,
    shared: Arc<SessionShared>,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let mut core = ConnectionCore::new(hooks.clone(), profile, mode, keep_alive_ms, shared.clone());
    'session: loop {
        if shared.stopped.load(Ordering::SeqCst) {
            break 'session;
        }
        core.reset_for_connection();
        let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let selected = selected_address.clone();
        let handlers =
            VoiceHandlers::new(move |data: &[u8], source: Option<&RemoteFrameSource>| {
                if let Some(selected) = &selected {
                    if !frame_belongs_to(selected, source) {
                        return;
                    }
                }
                let _ = frame_tx.send(data.to_vec());
            });
        let open_future = open.open(handlers);
        tokio::pin!(open_future);
        let mut opened: Option<Result<Arc<dyn VoiceTransport>, String>> = None;
        while opened.is_none() {
            if shared.stopped.load(Ordering::SeqCst) {
                break 'session;
            }
            tokio::select! {
                result = &mut open_future => {
                    opened = Some(result);
                }
                command = commands.recv() => {
                    match command {
                        Some(SessionCommand::SetMode(next)) => core.set_mode(next),
                        Some(SessionCommand::Stop) | None => {
                            shared.stopped.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
        }
        if shared.stopped.load(Ordering::SeqCst) {
            if let Some(Ok(transport)) = opened.take() {
                transport.close();
            }
            break 'session;
        }
        let transport = match opened {
            Some(Ok(transport)) => transport,
            _ => {
                (hooks.on_link)(false);
                if wait_retry(&mut core, &mut commands, &shared).await {
                    break 'session;
                }
                continue 'session;
            }
        };
        if !transport.write(&get_capabilities_frame()) {
            transport.close();
            (hooks.on_link)(false);
            if wait_retry(&mut core, &mut commands, &shared).await {
                break 'session;
            }
            continue 'session;
        }
        (hooks.on_link)(true);
        let mut watchdog = Instant::now() + Duration::from_millis(IDLE_WATCHDOG_MS);
        'connected: loop {
            if shared.stopped.load(Ordering::SeqCst) {
                transport.close();
                core.stop_keepalive();
                core.episodes.reset();
                shared.recording.store(false, Ordering::SeqCst);
                (hooks.on_link)(false);
                break 'session;
            }
            let next_deadline = match core.keepalive_deadline {
                Some(keepalive) if keepalive < watchdog => keepalive,
                _ => watchdog,
            };
            let mut ended = false;
            tokio::select! {
                frame = frame_rx.recv() => {
                    if let Some(data) = frame {
                        watchdog = Instant::now() + Duration::from_millis(IDLE_WATCHDOG_MS);
                        core.on_frame(&data);
                    }
                }
                command = commands.recv() => {
                    match command {
                        Some(SessionCommand::SetMode(next)) => core.set_mode(next),
                        Some(SessionCommand::Stop) | None => {
                            shared.stopped.store(true, Ordering::SeqCst);
                        }
                    }
                }
                _ = transport.ended() => {
                    ended = true;
                }
                _ = tokio::time::sleep_until(next_deadline) => {
                    let now = Instant::now();
                    if now >= watchdog {
                        ended = true;
                    } else {
                        core.on_keepalive_tick(&transport, now);
                    }
                }
            }
            if ended {
                transport.close();
                core.link_lost();
                (hooks.on_link)(false);
                if wait_retry(&mut core, &mut commands, &shared).await {
                    break 'session;
                }
                break 'connected;
            }
        }
    }
    core.stop_keepalive();
    core.episodes.reset();
    shared.recording.store(false, Ordering::SeqCst);
    shared.ready.store(false, Ordering::SeqCst);
    (hooks.on_link)(false);
}

/// The firmware profile default used when none is supplied.
pub fn reference_profile() -> FirmwareProfile {
    REFERENCE_FIRMWARE.clone()
}
