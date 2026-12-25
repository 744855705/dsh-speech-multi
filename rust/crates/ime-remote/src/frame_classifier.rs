//! Distinguishing audio notifications from control frames by length.

/// Longest control frame this protocol defines, in bytes.
pub const MAX_CONTROL_BYTES: usize = 14;

/// Which stream a notification belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Control,
    Audio,
    Unknown,
}

/// Classify one notification by its length and the negotiated audio frame size.
pub fn classify_frame(data: &[u8], frame_size: Option<usize>) -> FrameKind {
    if data.is_empty() {
        return FrameKind::Unknown;
    }
    let limit = match frame_size {
        None => MAX_CONTROL_BYTES,
        Some(size) => size.min(MAX_CONTROL_BYTES),
    };
    if data.len() <= limit {
        FrameKind::Control
    } else {
        FrameKind::Audio
    }
}
