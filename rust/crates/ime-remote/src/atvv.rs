//! ATVV GATT protocol: commands, capability negotiation and control frames.

/// The vendor service and its three characteristics.
pub mod uuids {
    pub const SERVICE: &str = "ab5e0001-5a21-4f05-bc7d-af01f617b664";
    pub const TRANSMIT: &str = "ab5e0002-5a21-4f05-bc7d-af01f617b664";
    pub const AUDIO: &str = "ab5e0003-5a21-4f05-bc7d-af01f617b664";
    pub const CONTROL: &str = "ab5e0004-5a21-4f05-bc7d-af01f617b664";
}

/// Command opcodes keyed by the name the transport sends.
pub mod op {
    pub const GET_CAPABILITIES: u8 = 0x0a;
    pub const MICROPHONE_OPEN: u8 = 0x0c;
    pub const MICROPHONE_CLOSE: u8 = 0x0d;
    pub const MICROPHONE_EXTEND: u8 = 0x0e;
}

/// Capability announcement, sent as ATVV 1.0 with both codec bits offered.
pub fn get_capabilities_frame() -> Vec<u8> {
    vec![op::GET_CAPABILITIES, 0x01, 0x00, 0x00, 0x03, 0x03]
}

/// Build MIC_OPEN.
pub fn microphone_open_frame(version: u16, codec: u8) -> Vec<u8> {
    if version >= 0x0100 {
        vec![op::MICROPHONE_OPEN, 0x00]
    } else {
        vec![op::MICROPHONE_OPEN, 0x00, codec]
    }
}

/// Build MIC_CLOSE for one session.
pub fn microphone_close_frame(version: u16, session_id: u8) -> Vec<u8> {
    if version >= 0x0100 {
        vec![op::MICROPHONE_CLOSE, session_id]
    } else {
        vec![op::MICROPHONE_CLOSE]
    }
}

/// Build MIC_EXTEND for one session, or `None` for pre-1.0 peers.
pub fn microphone_extend_frame(version: u16, session_id: u8) -> Option<Vec<u8>> {
    if version >= 0x0100 {
        Some(vec![op::MICROPHONE_EXTEND, session_id])
    } else {
        None
    }
}

/// What the remote reported in its capability frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub version: u16,
    pub codecs: u8,
    pub interaction: u8,
    pub frame_size: u16,
    pub selected_codec: u8,
    pub sample_rate: u32,
}

/// Parse the capability announcement.
pub fn parse_capabilities(data: &[u8]) -> Option<Capabilities> {
    if data.len() < 7 || data[0] != 0x0b {
        return None;
    }
    let version = ((data[1] as u16) << 8) | data[2] as u16;
    if version < 0x0100 {
        return None;
    }
    let codecs = data[3];
    let interaction = data[4];
    let raw_frame_size = ((data[5] as u16) << 8) | data[6] as u16;
    let selected_codec = if codecs & 0x02 != 0 { 0x02 } else { 0x01 };
    Some(Capabilities {
        version,
        codecs,
        interaction,
        frame_size: if raw_frame_size == 0 {
            120
        } else {
            raw_frame_size
        },
        selected_codec,
        sample_rate: if selected_codec == 0x02 {
            16_000
        } else {
            8_000
        },
    })
}

/// How one firmware spells its control frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlLayout {
    pub start_opcode: u8,
    pub stop_opcode: u8,
    pub start_episode_offset: Option<usize>,
    pub stop_episode_offset: Option<usize>,
}

/// The layout this firmware was measured to use.
pub const REFERENCE_CONTROL_LAYOUT: ControlLayout = ControlLayout {
    start_opcode: 0x04,
    stop_opcode: 0x00,
    start_episode_offset: Some(3),
    stop_episode_offset: None,
};

/// A control frame the remote sent back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlEvent {
    AudioStart { session_id: Option<u8> },
    AudioStop { session_id: Option<u8> },
    Sync { predictor: i16, step_index: u8 },
    Unknown { opcode: u8 },
}

fn episode_at(data: &[u8], offset: Option<usize>) -> Option<u8> {
    offset.and_then(|at| data.get(at).copied())
}

/// Classify one control notification.
pub fn parse_control(data: &[u8], layout: &ControlLayout) -> ControlEvent {
    let opcode = data.first().copied();
    if opcode == Some(layout.start_opcode) {
        return ControlEvent::AudioStart {
            session_id: episode_at(data, layout.start_episode_offset),
        };
    }
    if opcode == Some(layout.stop_opcode) {
        return ControlEvent::AudioStop {
            session_id: episode_at(data, layout.stop_episode_offset),
        };
    }
    if opcode == Some(0x0a) {
        let (predictor, step_index) = if data.len() >= 7 {
            let raw = ((data[4] as u16) << 8) | data[5] as u16;
            (raw as i16, data[6])
        } else {
            (0, 0)
        };
        return ControlEvent::Sync {
            predictor,
            step_index,
        };
    }
    ControlEvent::Unknown {
        opcode: opcode.unwrap_or(0),
    }
}
