//! What one remote firmware does, as data.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::Value;

use crate::atvv::{ControlLayout, REFERENCE_CONTROL_LAYOUT};

/// One firmware behaviour record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareProfile {
    pub id: String,
    pub control: ControlLayout,
    pub frame_interval_ms: u64,
    pub stop_delay_ms: u64,
    pub max_stream_ms: Option<u64>,
    /// 宿主侧已用本地队列承接，不再需要消费该字段；保留用于描述固件档案。
    pub queues_press_behind_stop: bool,
    pub keep_alive_ms: u64,
}

/// The firmware this plugin was built against.
pub static REFERENCE_FIRMWARE: LazyLock<FirmwareProfile> = LazyLock::new(|| FirmwareProfile {
    id: "g9n9n-reference".to_string(),
    control: REFERENCE_CONTROL_LAYOUT,
    frame_interval_ms: 16,
    stop_delay_ms: 1_000,
    max_stream_ms: Some(60_000),
    queues_press_behind_stop: true,
    keep_alive_ms: 10_000,
});

/// The batches this host has measured, by the firmware string.
pub static MEASURED_PROFILES: LazyLock<HashMap<&'static str, FirmwareProfile>> =
    LazyLock::new(|| {
        let mut map = HashMap::new();
        map.insert(
            "26.2",
            FirmwareProfile {
                id: "g9n9n-26.2".to_string(),
                control: REFERENCE_CONTROL_LAYOUT,
                frame_interval_ms: 20,
                stop_delay_ms: 14,
                max_stream_ms: Some(60_000),
                queues_press_behind_stop: false,
                keep_alive_ms: 10_000,
            },
        );
        map.insert(
            "26.5",
            FirmwareProfile {
                id: "g9n9n-26.5".to_string(),
                control: REFERENCE_CONTROL_LAYOUT,
                frame_interval_ms: 30,
                stop_delay_ms: 24,
                max_stream_ms: None,
                queues_press_behind_stop: false,
                keep_alive_ms: 10_000,
            },
        );
        map
    });

/// The profile for the firmware a remote reports.
pub fn profile_for_firmware(firmware: Option<&str>) -> FirmwareProfile {
    let Some(firmware) = firmware else {
        return REFERENCE_FIRMWARE.clone();
    };
    MEASURED_PROFILES
        .get(firmware.trim())
        .cloned()
        .unwrap_or_else(|| REFERENCE_FIRMWARE.clone())
}

/// What a profile read produced: the usable profile and anything it ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileResolution {
    pub profile: FirmwareProfile,
    pub problems: Vec<String>,
}

const MAX_OFFSET: i64 = 12;

fn integer_of(value: &Value) -> Option<i64> {
    if let Some(value) = value.as_i64() {
        return Some(value);
    }
    let value = value.as_f64()?;
    if value.is_finite()
        && value.fract() == 0.0
        && value >= i64::MIN as f64
        && value <= i64::MAX as f64
    {
        Some(value as i64)
    } else {
        None
    }
}

fn read_integer(
    value: Option<&Value>,
    min: i64,
    max: i64,
    field: &str,
    problems: &mut Vec<String>,
) -> Option<i64> {
    let value = value?;
    match integer_of(value) {
        Some(number) if number >= min && number <= max => Some(number),
        _ => {
            problems.push(format!(
                "{field} must be an integer between {min} and {max}"
            ));
            None
        }
    }
}

fn read_offset(
    value: Option<&Value>,
    reference: Option<usize>,
    field: &str,
    problems: &mut Vec<String>,
) -> Option<usize> {
    match value {
        None => reference,
        Some(Value::Null) => reference,
        Some(other) => match integer_of(other) {
            Some(number) if (0..=MAX_OFFSET).contains(&number) => Some(number as usize),
            _ => {
                problems.push(format!(
                    "{field} must be an integer between 0 and {MAX_OFFSET}, or null"
                ));
                reference
            }
        },
    }
}

fn read_control(value: Option<&Value>, problems: &mut Vec<String>) -> ControlLayout {
    let reference = REFERENCE_CONTROL_LAYOUT;
    let Some(value) = value else {
        return reference;
    };
    let Some(object) = value.as_object() else {
        problems.push("control must be an object".to_string());
        return reference;
    };
    let start_opcode = read_integer(
        object.get("startOpcode"),
        0,
        0xff,
        "control.startOpcode",
        problems,
    )
    .map(|value| value as u8)
    .unwrap_or(reference.start_opcode);
    let stop_opcode = read_integer(
        object.get("stopOpcode"),
        0,
        0xff,
        "control.stopOpcode",
        problems,
    )
    .map(|value| value as u8)
    .unwrap_or(reference.stop_opcode);
    ControlLayout {
        start_opcode,
        stop_opcode,
        start_episode_offset: read_offset(
            object.get("startEpisodeOffset"),
            reference.start_episode_offset,
            "control.startEpisodeOffset",
            problems,
        ),
        stop_episode_offset: read_offset(
            object.get("stopEpisodeOffset"),
            reference.stop_episode_offset,
            "control.stopEpisodeOffset",
            problems,
        ),
    }
}

/// Turn a parsed profile value into a usable one.
pub fn read_firmware_profile(value: &Value) -> ProfileResolution {
    let reference = REFERENCE_FIRMWARE.clone();
    let Some(object) = value.as_object() else {
        return ProfileResolution {
            profile: reference,
            problems: vec![
                "the voice profile is not an object; using the reference firmware".to_string(),
            ],
        };
    };
    let mut problems = Vec::new();
    let max_stream_ms = match object.get("maxStreamMs") {
        None => reference.max_stream_ms,
        Some(Value::Null) => None,
        Some(value) => read_integer(Some(value), 100, 3_600_000, "maxStreamMs", &mut problems)
            .map(|value| value as u64)
            .or(reference.max_stream_ms),
    };
    let id = match object.get("id").and_then(Value::as_str) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => reference.id.clone(),
    };
    let queues_press_behind_stop = match object.get("queuesPressBehindStop") {
        None => reference.queues_press_behind_stop,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            problems.push("queuesPressBehindStop must be a boolean".to_string());
            reference.queues_press_behind_stop
        }
    };
    ProfileResolution {
        profile: FirmwareProfile {
            id,
            control: read_control(object.get("control"), &mut problems),
            frame_interval_ms: read_integer(
                object.get("frameIntervalMs"),
                4,
                200,
                "frameIntervalMs",
                &mut problems,
            )
            .map(|value| value as u64)
            .unwrap_or(reference.frame_interval_ms),
            stop_delay_ms: read_integer(
                object.get("stopDelayMs"),
                0,
                60_000,
                "stopDelayMs",
                &mut problems,
            )
            .map(|value| value as u64)
            .unwrap_or(reference.stop_delay_ms),
            max_stream_ms,
            queues_press_behind_stop,
            keep_alive_ms: read_integer(
                object.get("keepAliveMs"),
                0,
                600_000,
                "keepAliveMs",
                &mut problems,
            )
            .map(|value| value as u64)
            .unwrap_or(reference.keep_alive_ms),
        },
        problems,
    }
}

/// Read the profile an operator configured through `G9N9N_VOICE_PROFILE`.
pub fn resolve_firmware_profile(raw: Option<&str>) -> ProfileResolution {
    let Some(raw) = raw else {
        return ProfileResolution {
            profile: REFERENCE_FIRMWARE.clone(),
            problems: Vec::new(),
        };
    };
    if raw.trim().is_empty() {
        return ProfileResolution {
            profile: REFERENCE_FIRMWARE.clone(),
            problems: Vec::new(),
        };
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(value) => read_firmware_profile(&value),
        Err(error) => ProfileResolution {
            profile: REFERENCE_FIRMWARE.clone(),
            problems: vec![format!(
                "G9N9N_VOICE_PROFILE is not valid JSON ({error}); using the reference firmware"
            )],
        },
    }
}
