//! Trigger sources for the IME.
//!
//! A source emits `press`, `release`, `cancel` or `confirm`. The keyboard hotkey is the first
//! source; a remote control can later be another source without touching the recording,
//! transcription or commit logic.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Actions a trigger source may emit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerAction {
    Press,
    Release,
    Cancel,
    Confirm,
}

impl TriggerAction {
    /// Parse the wire spelling of a trigger action.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "press" => Some(Self::Press),
            "release" => Some(Self::Release),
            "cancel" => Some(Self::Cancel),
            "confirm" => Some(Self::Confirm),
            _ => None,
        }
    }

    /// Wire spelling of the action.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Press => "press",
            Self::Release => "release",
            Self::Cancel => "cancel",
            Self::Confirm => "confirm",
        }
    }
}

/// One trigger event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerEvent {
    /// Source id, e.g. `keyboard` or a future `remote:<device>`.
    pub source: String,
    pub action: TriggerAction,
}

type Listener = Arc<dyn Fn(TriggerEvent) + Send + Sync>;

/// Routes events from all trigger sources to one consumer.
#[derive(Default)]
pub struct TriggerHub {
    listeners: Mutex<Vec<(usize, Listener)>>,
    next_id: AtomicUsize,
}

impl TriggerHub {
    /// Create an empty hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Route one event to every listener.
    pub fn emit(&self, event: TriggerEvent) {
        let listeners: Vec<Listener> = self
            .listeners
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .map(|(_, listener)| Arc::clone(listener))
                    .collect()
            })
            .unwrap_or_default();
        for listener in listeners {
            listener(event.clone());
        }
    }

    /// Subscribe one listener; returns its id.
    pub fn subscribe(&self, listener: Listener) -> usize {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.listeners.lock() {
            guard.push((id, listener));
        }
        id
    }

    /// Remove one listener by id.
    pub fn unsubscribe(&self, id: usize) {
        if let Ok(mut guard) = self.listeners.lock() {
            guard.retain(|(item, _)| *item != id);
        }
    }

    /// Release every listener.
    pub fn dispose(&self) {
        if let Ok(mut guard) = self.listeners.lock() {
            guard.clear();
        }
    }
}

/// A source fed by the fcitx5 addon's socket messages.
#[derive(Clone)]
pub struct IpcTriggerSource {
    id: String,
    hub: Arc<TriggerHub>,
}

impl IpcTriggerSource {
    /// Bind a keyboard-like source to a trigger hub.
    #[must_use]
    pub fn new(id: impl Into<String>, hub: Arc<TriggerHub>) -> Self {
        Self { id: id.into(), hub }
    }

    /// Source id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Feed one action from the addon.
    pub fn feed(&self, action: TriggerAction) {
        self.hub.emit(TriggerEvent {
            source: self.id.clone(),
            action,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_keyboard_actions_to_the_subscription() {
        let hub = Arc::new(TriggerHub::new());
        let keyboard = IpcTriggerSource::new("keyboard", Arc::clone(&hub));
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        let stop = hub.subscribe(Arc::new(move |event: TriggerEvent| {
            if let Ok(mut guard) = sink.lock() {
                guard.push(format!("{}:{}", event.source, event.action.as_str()));
            }
        }));
        keyboard.feed(TriggerAction::Press);
        keyboard.feed(TriggerAction::Release);
        keyboard.feed(TriggerAction::Cancel);
        hub.unsubscribe(stop);
        keyboard.feed(TriggerAction::Confirm);
        let events = seen.lock().map(|guard| guard.clone()).unwrap_or_default();
        assert_eq!(
            events,
            vec!["keyboard:press", "keyboard:release", "keyboard:cancel"]
        );
        hub.dispose();
    }
}
