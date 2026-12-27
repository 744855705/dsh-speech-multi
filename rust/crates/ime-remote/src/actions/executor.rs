//! Turn remote key edges into system actions.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use crate::actions::chord::parse_chord;
use crate::actions::command::run_shell_command;
use crate::actions::PlatformActions;
use crate::config::{RemoteAction, RemoteMediaAction, RemoteSettings};
use crate::key_source::RoutedEvent;
use crate::keys::{EdgeKind, RemoteKey};

/// Input-method actions a remote key may request.
#[async_trait]
pub trait RemoteImeActions: Send + Sync {
    async fn toggle_dictation(&self) -> Result<(), String>;
    async fn cancel_dictation(&self) -> Result<(), String>;
    async fn confirm_dictation(&self) -> Result<(), String>;
    async fn prepare_provider(&self) -> Result<(), String>;
    async fn open_settings(&self) -> Result<(), String>;
}

/// Long-press repeat timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepeatConfig {
    pub delay_ms: u64,
    pub interval_ms: u64,
}

impl Default for RepeatConfig {
    fn default() -> Self {
        Self {
            delay_ms: 500,
            interval_ms: 80,
        }
    }
}

pub type SettingsProvider = Arc<dyn Fn() -> RemoteSettings + Send + Sync>;
pub type RunCommandFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;
pub type ReportErrorFn = Arc<dyn Fn(String) + Send + Sync>;

/// Options for one executor.
#[derive(Clone)]
pub struct RemoteActionExecutorOptions {
    pub settings: SettingsProvider,
    pub platform_actions: Option<Arc<PlatformActions>>,
    pub ime: Arc<dyn RemoteImeActions>,
    pub run_command: Option<RunCommandFn>,
    pub report_error: Option<ReportErrorFn>,
    pub repeat: RepeatConfig,
}

enum QueueItem {
    Action {
        key: RemoteKey,
        action: RemoteAction,
    },
    Barrier(oneshot::Sender<()>),
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Dispatch remote key events according to the current settings.
pub struct RemoteActionExecutor {
    options: RemoteActionExecutorOptions,
    queue: mpsc::UnboundedSender<QueueItem>,
    repeats: Arc<Mutex<HashMap<RemoteKey, AbortHandle>>>,
    worker: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl RemoteActionExecutor {
    pub fn new(options: RemoteActionExecutorOptions) -> Self {
        let (queue_tx, queue_rx) = mpsc::unbounded_channel();
        let worker_options = options.clone();
        let handle = tokio::spawn(run_worker(queue_rx, worker_options));
        Self {
            options,
            queue: queue_tx,
            repeats: Arc::new(Mutex::new(HashMap::new())),
            worker: Arc::new(Mutex::new(Some(handle))),
        }
    }

    /// Feed one routed key event.
    pub fn handle_event(&self, event: RoutedEvent) {
        if let RoutedEvent::Key { key, edge } = event {
            self.handle_key(key, edge);
        }
    }

    /// Handle one key edge directly.
    pub fn handle_key(&self, key: RemoteKey, edge: EdgeKind) {
        if edge == EdgeKind::Up {
            self.stop_repeat(key);
            return;
        }
        let settings = (self.options.settings)();
        let Some(binding) = settings.keys.get(&key) else {
            return;
        };
        if !binding.takeover {
            return;
        }
        let Some(action) = binding.action.clone() else {
            return;
        };
        self.invoke(key, action.clone());
        if matches!(
            action,
            RemoteAction::Shortcut { .. } | RemoteAction::Media { .. }
        ) {
            self.start_repeat(key, action);
        }
    }

    /// Stop repeats, for example on a link loss or config reload.
    pub fn reset(&self) {
        let handles: Vec<AbortHandle> = {
            let mut repeats = lock_recover(&self.repeats);
            repeats.drain().map(|(_, handle)| handle).collect()
        };
        for handle in handles {
            handle.abort();
        }
    }

    /// Release every timer and the worker.
    pub fn dispose(&self) {
        self.reset();
        if let Some(handle) = lock_recover(&self.worker).take() {
            handle.abort();
        }
    }

    /// Wait until every queued action so far has been executed.
    pub async fn flush(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.queue
            .send(QueueItem::Barrier(tx))
            .map_err(|_| "remote action executor stopped".to_string())?;
        rx.await
            .map_err(|_| "remote action executor stopped".to_string())
    }

    fn invoke(&self, key: RemoteKey, action: RemoteAction) {
        let _ = self.queue.send(QueueItem::Action { key, action });
    }

    fn start_repeat(&self, key: RemoteKey, action: RemoteAction) {
        self.stop_repeat(key);
        let queue = self.queue.clone();
        let repeat = self.options.repeat;
        let handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(repeat.delay_ms)).await;
            let _ = queue.send(QueueItem::Action {
                key,
                action: action.clone(),
            });
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(repeat.interval_ms)).await;
                if queue
                    .send(QueueItem::Action {
                        key,
                        action: action.clone(),
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        lock_recover(&self.repeats).insert(key, handle.abort_handle());
    }

    fn stop_repeat(&self, key: RemoteKey) {
        let handle = lock_recover(&self.repeats).remove(&key);
        if let Some(handle) = handle {
            handle.abort();
        }
    }
}

impl Drop for RemoteActionExecutor {
    fn drop(&mut self) {
        self.reset();
        if let Some(handle) = lock_recover(&self.worker).take() {
            handle.abort();
        }
    }
}

async fn run_worker(
    mut queue: mpsc::UnboundedReceiver<QueueItem>,
    options: RemoteActionExecutorOptions,
) {
    while let Some(item) = queue.recv().await {
        match item {
            QueueItem::Barrier(tx) => {
                let _ = tx.send(());
            }
            QueueItem::Action { key, action } => {
                if let Err(error) = execute_action(&options, &action).await {
                    if let Some(report) = &options.report_error {
                        report(format!("remote key {key}: {error}"));
                    }
                }
            }
        }
    }
}

fn media_chord(media: RemoteMediaAction) -> &'static str {
    match media {
        RemoteMediaAction::PlayPause => "MediaPlayPause",
        RemoteMediaAction::Next => "MediaTrackNext",
        RemoteMediaAction::Previous => "MediaTrackPrevious",
        RemoteMediaAction::VolumeUp => "AudioVolumeUp",
        RemoteMediaAction::VolumeDown => "AudioVolumeDown",
        RemoteMediaAction::Mute => "AudioVolumeMute",
    }
}

async fn execute_action(
    options: &RemoteActionExecutorOptions,
    action: &RemoteAction,
) -> Result<(), String> {
    match action {
        RemoteAction::Shortcut { chord } => {
            let parsed = parse_chord(chord).ok_or_else(|| format!("invalid shortcut: {chord}"))?;
            inject(options, &parsed).await
        }
        RemoteAction::Media { media } => {
            let chord = media_chord(*media);
            let parsed = parse_chord(chord)
                .ok_or_else(|| format!("unsupported media action: {}", media.as_str()))?;
            inject(options, &parsed).await
        }
        RemoteAction::Launch { target } => {
            let platform = options
                .platform_actions
                .as_ref()
                .ok_or_else(|| "platform launcher is unavailable".to_string())?;
            platform.launcher.open(target).await
        }
        RemoteAction::Command { command } => {
            if let Some(run_command) = &options.run_command {
                run_command(command.clone()).await
            } else {
                run_shell_command(command).await
            }
        }
        RemoteAction::Ime { command } => match command {
            crate::config::RemoteImeCommand::ToggleDictation => {
                options.ime.toggle_dictation().await
            }
            crate::config::RemoteImeCommand::CancelDictation => {
                options.ime.cancel_dictation().await
            }
            crate::config::RemoteImeCommand::ConfirmDictation => {
                options.ime.confirm_dictation().await
            }
            crate::config::RemoteImeCommand::PrepareProvider => {
                options.ime.prepare_provider().await
            }
            crate::config::RemoteImeCommand::OpenSettings => options.ime.open_settings().await,
        },
    }
}

async fn inject(
    options: &RemoteActionExecutorOptions,
    parsed: &crate::platform::ParsedChord,
) -> Result<(), String> {
    let platform = options
        .platform_actions
        .as_ref()
        .ok_or_else(|| "platform keyboard injection is unavailable".to_string())?;
    platform.keyboard.inject(parsed).await
}
