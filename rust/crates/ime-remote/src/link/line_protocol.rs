//! A newline-delimited JSON protocol, as a pure function over text.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One decoded message, as the helper sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HelperMessage {
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peripheral: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(
        rename = "inputMonitoring",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub input_monitoring: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Largest unfinished line kept between chunks.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// The same framing, as an object that keeps its own tail.
#[derive(Debug, Default)]
pub struct LineSplitter {
    tail: String,
    overflowed: bool,
}

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a chunk and take the whole lines it completed.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        self.tail.push_str(chunk);
        let mut lines = Vec::new();
        while let Some(cut) = self.tail.find('\n') {
            lines.push(self.tail[..cut].to_string());
            let rest = self.tail[cut + 1..].to_string();
            self.tail = rest;
        }
        if self.tail.len() > MAX_LINE_BYTES {
            self.tail.clear();
            self.overflowed = true;
        }
        lines
    }

    pub fn pending(&self) -> &str {
        &self.tail
    }

    pub fn overflow(&self) -> bool {
        self.overflowed
    }
}

/// What a chunk of stdout yielded.
#[derive(Debug, Default)]
pub struct ParsedChunk {
    pub messages: Vec<HelperMessage>,
    pub rest: String,
    pub overflowed: bool,
}

/// Parse one complete line into a helper message.
pub fn parse_helper_line(line: &str) -> Option<HelperMessage> {
    if line.trim().is_empty() {
        return None;
    }
    let value = serde_json::from_str::<Value>(line).ok()?;
    let object = value.as_object()?;
    if !object.get("event").is_some_and(Value::is_string) {
        return None;
    }
    serde_json::from_value::<HelperMessage>(value).ok()
}

/// Split one chunk of a line protocol into whole messages.
pub fn parse_chunk(buffer: &str) -> ParsedChunk {
    let mut splitter = LineSplitter::new();
    let lines = splitter.push(buffer);
    let mut messages = Vec::new();
    for line in lines {
        if let Some(message) = parse_helper_line(&line) {
            messages.push(message);
        }
    }
    ParsedChunk {
        messages,
        rest: splitter.pending().to_string(),
        overflowed: splitter.overflow(),
    }
}
