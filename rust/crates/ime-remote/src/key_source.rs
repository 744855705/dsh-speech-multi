//! Turning the remote's raw reports into the events a page can act on.

use serde::{Deserialize, Serialize};

use crate::keys::{edges_of, keys_of, EdgeKind, RemoteKey};

/// What the page subscribes to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RoutedEvent {
    Voice,
    Key { key: RemoteKey, edge: EdgeKind },
}

/// Fold report snapshots into edges.
#[derive(Debug, Default)]
pub struct KeySource {
    held: Vec<RemoteKey>,
}

impl KeySource {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one report.
    pub fn accept(&mut self, data: &[u8]) -> Vec<RoutedEvent> {
        let next = keys_of(data, None);
        let edges = edges_of(&self.held, &next);
        self.held = next;
        edges
            .into_iter()
            .map(|edge| RoutedEvent::Key {
                key: edge.key,
                edge: edge.kind,
            })
            .collect()
    }

    pub fn held_keys(&self) -> &[RemoteKey] {
        &self.held
    }

    /// Forget what is held, without reporting releases.
    pub fn reset(&mut self) {
        self.held.clear();
    }
}
