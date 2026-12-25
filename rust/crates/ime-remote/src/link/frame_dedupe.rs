//! One notification delivered twice.

use std::collections::HashMap;

/// How close two identical notifications must be to count as one.
pub const FRAME_DEDUPE_MS: u64 = 20;

/// The rule, as an object that remembers what it saw.
#[derive(Debug, Clone)]
pub struct FrameDedupe {
    window_ms: u64,
    last: HashMap<String, (String, u64)>,
}

impl FrameDedupe {
    pub fn new(window_ms: u64) -> Self {
        Self {
            window_ms,
            last: HashMap::new(),
        }
    }

    /// Decide whether one notification is new.
    pub fn accept(&mut self, channel: &str, data: &str, now_ms: u64) -> bool {
        if let Some((seen_data, seen_at)) = self.last.get(channel) {
            if seen_data == data && now_ms.saturating_sub(*seen_at) < self.window_ms {
                return false;
            }
        }
        self.last
            .insert(channel.to_string(), (data.to_string(), now_ms));
        true
    }
}

/// Build a frame deduplicator with the default window.
pub fn create_frame_dedupe() -> FrameDedupe {
    FrameDedupe::new(FRAME_DEDUPE_MS)
}
