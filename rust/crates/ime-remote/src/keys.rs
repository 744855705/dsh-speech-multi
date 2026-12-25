//! The 14 ordinary keys, their HID usage encodings and level-to-edge folding.

use serde::{Deserialize, Serialize};

/// Keys the remote can report, in the order the settings page lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteKey {
    Power,
    Up,
    Down,
    Left,
    Right,
    Ok,
    Back,
    Home,
    Mute,
    VolumeUp,
    VolumeDown,
    Youtube,
    Netflix,
    Input,
}

impl RemoteKey {
    /// Every remote key, in descriptor order.
    pub const ALL: [RemoteKey; 14] = [
        RemoteKey::Power,
        RemoteKey::Up,
        RemoteKey::Down,
        RemoteKey::Left,
        RemoteKey::Right,
        RemoteKey::Ok,
        RemoteKey::Back,
        RemoteKey::Home,
        RemoteKey::Mute,
        RemoteKey::VolumeUp,
        RemoteKey::VolumeDown,
        RemoteKey::Youtube,
        RemoteKey::Netflix,
        RemoteKey::Input,
    ];

    /// The wire/configuration spelling of this key.
    pub fn as_str(self) -> &'static str {
        match self {
            RemoteKey::Power => "power",
            RemoteKey::Up => "up",
            RemoteKey::Down => "down",
            RemoteKey::Left => "left",
            RemoteKey::Right => "right",
            RemoteKey::Ok => "ok",
            RemoteKey::Back => "back",
            RemoteKey::Home => "home",
            RemoteKey::Mute => "mute",
            RemoteKey::VolumeUp => "volume_up",
            RemoteKey::VolumeDown => "volume_down",
            RemoteKey::Youtube => "youtube",
            RemoteKey::Netflix => "netflix",
            RemoteKey::Input => "input",
        }
    }

    /// Parse one spelling.
    pub fn parse(text: &str) -> Option<RemoteKey> {
        RemoteKey::ALL.into_iter().find(|key| key.as_str() == text)
    }
}

impl std::fmt::Display for RemoteKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Consumer-page usage for each key, as report 2 carries it.
pub fn usage_to_key(usage: u16) -> Option<RemoteKey> {
    Some(match usage {
        0x0041 => RemoteKey::Ok,
        0x0042 => RemoteKey::Up,
        0x0043 => RemoteKey::Down,
        0x0044 => RemoteKey::Left,
        0x0045 => RemoteKey::Right,
        0x00e2 => RemoteKey::Mute,
        0x00e9 => RemoteKey::VolumeUp,
        0x00ea => RemoteKey::VolumeDown,
        0x0223 => RemoteKey::Home,
        0x0224 => RemoteKey::Back,
        0x0077 => RemoteKey::Youtube,
        0x0078 => RemoteKey::Netflix,
        0x019e => RemoteKey::Power,
        0x0189 => RemoteKey::Input,
        0x0089 => RemoteKey::Input,
        _ => return None,
    })
}

/// The usages report 1 indexes into, in descriptor order.
pub const INDEXED_USAGE: [u16; 17] = [
    0x019e, 0x00cd, 0x0042, 0x0043, 0x0044, 0x0045, 0x0041, 0x00e2, 0x0221, 0x0223, 0x0224, 0x00e9,
    0x00ea, 0x0077, 0x0078, 0x0079, 0x0089,
];

fn push_unique(pressed: &mut Vec<RemoteKey>, key: RemoteKey) {
    if !pressed.contains(&key) {
        pressed.push(key);
    }
}

fn indexed_keys(bytes: &[u8]) -> Vec<RemoteKey> {
    let mut pressed = Vec::new();
    for index in bytes {
        let index = *index as usize;
        if index == 0 || index > INDEXED_USAGE.len() {
            continue;
        }
        if let Some(key) = usage_to_key(INDEXED_USAGE[index - 1]) {
            push_unique(&mut pressed, key);
        }
    }
    pressed
}

/// Decode one report into the keys it holds down, preserving first-seen order.
pub fn keys_of(data: &[u8], report_id: Option<u8>) -> Vec<RemoteKey> {
    let mut bytes = data;
    let mut id = report_id;
    if id.is_none() && !bytes.is_empty() && (bytes[0] == 0x01 || bytes[0] == 0x02) {
        let rest = &bytes[1..];
        if bytes[0] == 0x02 && bytes.len() % 2 == 1 {
            id = Some(2);
            bytes = rest;
        } else if bytes[0] == 0x01 && (bytes.len() == 2 || bytes.len() == 3) {
            id = Some(1);
            bytes = rest;
        }
    }
    if id == Some(1)
        || (id.is_none() && !bytes.is_empty() && bytes.len() <= 2 && bytes.len() % 2 == 1)
    {
        return indexed_keys(bytes);
    }
    let mut pressed = Vec::new();
    let mut at = 0;
    while at + 1 < bytes.len() {
        let usage = bytes[at] as u16 | ((bytes[at + 1] as u16) << 8);
        if usage != 0 {
            if let Some(key) = usage_to_key(usage) {
                push_unique(&mut pressed, key);
            }
        }
        at += 2;
    }
    pressed
}

/// Which edge a report implies for one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeKind {
    Up,
    Down,
}

/// A key edge, as the mapping table consumes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEdge {
    pub key: RemoteKey,
    pub kind: EdgeKind,
}

/// Turn a report into the edges it implies since the previous one.
pub fn edges_of(previous: &[RemoteKey], next: &[RemoteKey]) -> Vec<KeyEdge> {
    let mut edges = Vec::new();
    for key in previous {
        if !next.contains(key) {
            edges.push(KeyEdge {
                key: *key,
                kind: EdgeKind::Up,
            });
        }
    }
    for key in next {
        if !previous.contains(key) {
            edges.push(KeyEdge {
                key: *key,
                kind: EdgeKind::Down,
            });
        }
    }
    edges
}
