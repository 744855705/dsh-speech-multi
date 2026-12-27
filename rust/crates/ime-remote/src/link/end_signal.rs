//! A one-shot end signal.

use std::sync::Arc;

use tokio::sync::watch;

/// A signal a caller can await, and the owner can fire exactly once.
#[derive(Debug, Clone)]
pub struct EndSignal {
    sender: Arc<watch::Sender<bool>>,
}

impl Default for EndSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl EndSignal {
    /// Build an end signal that has not fired yet.
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self {
            sender: Arc::new(sender),
        }
    }

    /// Mark the stream finished. Safe to call more than once.
    pub fn end(&self) {
        let _ = self.sender.send(true);
    }

    /// Whether the signal has already fired.
    pub fn is_ended(&self) -> bool {
        *self.sender.borrow()
    }

    /// Resolve the first time the signal fires (or immediately if it already did).
    pub async fn wait(&self) {
        let mut receiver = self.sender.subscribe();
        if *receiver.borrow() {
            return;
        }
        let _ = receiver.wait_for(|value| *value).await;
    }
}
