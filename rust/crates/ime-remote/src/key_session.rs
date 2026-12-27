//! Keeping the key link alive.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::device_assignment::frame_belongs_to;
use crate::key_source::{KeySource, RoutedEvent};
use crate::platform::{Backend, FrameCallback, KeyHandlers, KeyPath, PathCallback, SilentCallback};

/// Wait before reopening a key device that went away.
pub const KEY_RETRY_MS: u64 = 3_000;

/// Longest pause between attempts to open a device.
pub const KEY_RETRY_MAX_MS: u64 = 30_000;

/// How often a stopped loop checks whether it should give up.
pub const STOP_POLL_MS: u64 = 200;

/// How long to wait after the given number of consecutive open failures.
pub fn retry_delay_ms(failures: u32) -> u64 {
    let count = failures.max(1);
    if count >= 5 {
        KEY_RETRY_MAX_MS
    } else {
        (KEY_RETRY_MS << (count - 1)).min(KEY_RETRY_MAX_MS)
    }
}

/// What the loop publishes.
#[derive(Debug, Clone, PartialEq)]
pub enum KeySessionEvent {
    Routed(RoutedEvent),
    Status {
        keys: bool,
        key_path: Option<KeyPath>,
        reason: Option<String>,
    },
}

/// What the loop publishes, and how it learns it should stop.
#[derive(Clone)]
pub struct KeySessionHooks {
    pub publish: Arc<dyn Fn(KeySessionEvent) + Send + Sync>,
    pub on_path: Option<Arc<dyn Fn(KeyPath) + Send + Sync>>,
    pub is_stopped: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Default for KeySessionHooks {
    fn default() -> Self {
        Self {
            publish: Arc::new(|_| {}),
            on_path: None,
            is_stopped: Arc::new(|| false),
        }
    }
}

impl KeySessionHooks {
    pub fn new<F>(publish: F) -> Self
    where
        F: Fn(KeySessionEvent) + Send + Sync + 'static,
    {
        Self {
            publish: Arc::new(publish),
            on_path: None,
            is_stopped: Arc::new(|| false),
        }
    }

    pub fn with_path<F>(mut self, handler: F) -> Self
    where
        F: Fn(KeyPath) + Send + Sync + 'static,
    {
        self.on_path = Some(Arc::new(handler));
        self
    }

    pub fn with_is_stopped<F>(mut self, handler: F) -> Self
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        self.is_stopped = Arc::new(handler);
        self
    }
}

/// One running key loop.
pub struct KeySession {
    stopped: Arc<AtomicBool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl KeySession {
    /// Ask the loop to stop.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// Resolves when the loop is over, for any reason.
    pub async fn done(mut self) {
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

async fn sleep_or_stop<F: Fn() -> bool>(
    millis: u64,
    stopped: &Arc<AtomicBool>,
    is_stopped: &F,
) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(millis);
    loop {
        if stopped.load(Ordering::SeqCst) || is_stopped() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let slice = remaining.min(Duration::from_millis(100));
        tokio::time::sleep(slice).await;
    }
}

/// Keep one remote's key stream open until stopped.
pub fn watch_keys(
    backend: Arc<dyn Backend>,
    address: String,
    hooks: KeySessionHooks,
) -> KeySession {
    let stopped = Arc::new(AtomicBool::new(false));
    let stopped_task = stopped.clone();
    let task = tokio::spawn(async move {
        let source = Arc::new(Mutex::new(KeySource::new()));
        let mut failures: u32 = 0;
        while !stopped_task.load(Ordering::SeqCst) && !(hooks.is_stopped)() {
            let on_report_stopped = stopped_task.clone();
            let on_report_is_stopped = hooks.is_stopped.clone();
            let on_report_publish = hooks.publish.clone();
            let on_report_source = source.clone();
            let on_report_address = address.clone();
            let on_report: FrameCallback = Arc::new(move |report, origin| {
                if on_report_stopped.load(Ordering::SeqCst) || (on_report_is_stopped)() {
                    return;
                }
                if !frame_belongs_to(&on_report_address, origin) {
                    return;
                }
                let events = lock_recover(&on_report_source).accept(report);
                for event in events {
                    (on_report_publish)(KeySessionEvent::Routed(event));
                }
            });
            let path_stopped = stopped_task.clone();
            let path_is_stopped = hooks.is_stopped.clone();
            let path_publish = hooks.publish.clone();
            let path_on_path = hooks.on_path.clone();
            let on_path: PathCallback = Arc::new(move |path| {
                if path_stopped.load(Ordering::SeqCst) || (path_is_stopped)() {
                    return;
                }
                if let Some(on_path) = &path_on_path {
                    on_path(path);
                }
                (path_publish)(KeySessionEvent::Status {
                    keys: true,
                    key_path: Some(path),
                    reason: None,
                });
            });
            let silent_stopped = stopped_task.clone();
            let silent_is_stopped = hooks.is_stopped.clone();
            let silent_publish = hooks.publish.clone();
            let on_silent: SilentCallback = Arc::new(move |reason| {
                if silent_stopped.load(Ordering::SeqCst) || (silent_is_stopped)() {
                    return;
                }
                (silent_publish)(KeySessionEvent::Status {
                    keys: false,
                    key_path: None,
                    reason: Some(reason.to_string()),
                });
            });
            let handlers = KeyHandlers {
                on_report,
                on_path: Some(on_path),
                on_silent: Some(on_silent),
            };
            match backend.open_keys(&address, handlers).await {
                Err(reason) => {
                    failures += 1;
                    if failures == 1 {
                        (hooks.publish)(KeySessionEvent::Status {
                            keys: false,
                            key_path: None,
                            reason: Some(reason),
                        });
                    }
                    let delay = retry_delay_ms(failures);
                    if sleep_or_stop(delay, &stopped_task, &|| (hooks.is_stopped)()).await {
                        break;
                    }
                    continue;
                }
                Ok(session) => {
                    failures = 0;
                    (hooks.publish)(KeySessionEvent::Status {
                        keys: true,
                        key_path: None,
                        reason: None,
                    });
                    loop {
                        if stopped_task.load(Ordering::SeqCst) || (hooks.is_stopped)() {
                            break;
                        }
                        tokio::select! {
                            _ = session.ended() => break,
                            _ = tokio::time::sleep(Duration::from_millis(STOP_POLL_MS)) => {}
                        }
                    }
                    session.close();
                    lock_recover(&source).reset();
                    (hooks.publish)(KeySessionEvent::Status {
                        keys: false,
                        key_path: None,
                        reason: None,
                    });
                }
            }
        }
    });
    KeySession {
        stopped,
        task: Some(task),
    }
}
