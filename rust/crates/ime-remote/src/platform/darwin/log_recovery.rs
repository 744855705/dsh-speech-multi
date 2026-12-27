//! Reading the short key reports macOS drops, out of the unified log.

use serde_json::Value;

/// How far apart the two sentences may be and still describe one report.
pub const ATTRIBUTION_WINDOW_MS: f64 = 100.0;

/// One log sentence this module understands.
#[derive(Debug, Clone, PartialEq)]
pub enum LogLine {
    Dispatch {
        peripheral: String,
        at: f64,
    },
    Report {
        report_id: u64,
        bytes: Vec<u8>,
        at: f64,
    },
    Redacted {
        report_id: u64,
        at: f64,
    },
}

/// One report already attributed to a peripheral.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributedReport {
    pub peripheral: String,
    pub report_id: u64,
    pub bytes: Vec<u8>,
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = if month > 2 {
        month as i64 - 3
    } else {
        month as i64 + 9
    };
    let day_of_year = (153 * month_prime + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn parse_timestamp_ms(text: &str) -> Option<f64> {
    let bytes = text.trim().as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let number = |start: usize, end: usize| -> Option<i64> {
        std::str::from_utf8(bytes.get(start..end)?)
            .ok()?
            .parse::<i64>()
            .ok()
    };
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = number(0, 4)?;
    let month = number(5, 7)? as u32;
    let day = number(8, 10)? as u32;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut index = 19;
    let mut fraction_ms = 0.0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == start {
            return None;
        }
        let fraction = std::str::from_utf8(bytes.get(start..index)?).ok()?;
        let digits = &fraction[..fraction.len().min(3)];
        let mut value = digits.parse::<i64>().ok()?;
        for _ in digits.len()..3 {
            value *= 10;
        }
        fraction_ms = value as f64;
    }
    let offset_seconds = match bytes.get(index) {
        Some(b'Z') | Some(b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let sign = *sign;
            index += 1;
            if index + 5 > bytes.len() || bytes[index + 2] != b':' {
                return None;
            }
            let offset_hour = number(index, index + 2)?;
            let offset_minute = number(index + 3, index + 5)?;
            let seconds = offset_hour * 3600 + offset_minute * 60;
            if sign == b'+' {
                seconds
            } else {
                -seconds
            }
        }
        None => 0,
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some(seconds as f64 * 1000.0 + fraction_ms)
}

fn parse_id_suffix(message: &str, prefix: &str, suffix: &str) -> Option<u64> {
    let rest = message.strip_prefix(prefix)?;
    let end = rest.strip_suffix(suffix)?;
    if end.is_empty() || !end.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    end.parse::<u64>().ok()
}

/// Read one `log stream --style ndjson` line.
pub fn parse_log_line(ndjson: &str) -> Option<LogLine> {
    let record = serde_json::from_str::<Value>(ndjson).ok()?;
    if record.get("subsystem").and_then(Value::as_str) != Some("com.apple.bluetooth") {
        return None;
    }
    let message = record.get("eventMessage").and_then(Value::as_str)?;
    let at = record
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_timestamp_ms)?;

    if let Some(rest) = message.strip_prefix("Dispatching ") {
        let rest = rest.strip_prefix("GATT ").unwrap_or(rest);
        let rest = rest
            .strip_prefix("indication for device ")
            .or_else(|| rest.strip_prefix("notification for device "))?;
        let rest = rest.strip_prefix('"').unwrap_or(rest);
        if rest.len() < 36 {
            return None;
        }
        let candidate = &rest[..36];
        if !candidate
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-')
        {
            return None;
        }
        return Some(LogLine::Dispatch {
            peripheral: candidate.to_ascii_uppercase(),
            at,
        });
    }

    if let Some(report_id) =
        parse_id_suffix(message, "Updated input report for ID #", ": <private>")
    {
        return Some(LogLine::Redacted { report_id, at });
    }

    let rest = message.strip_prefix("Updated input report for ID #")?;
    let (id_text, after_id) = rest.split_once(": {length = ")?;
    if id_text.is_empty() || !id_text.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    let report_id = id_text.parse::<u64>().ok()?;
    let (length_text, after_length) = after_id.split_once(", bytes = 0x")?;
    let length = length_text.parse::<usize>().ok()?;
    let hex = after_length.strip_suffix('}')?;
    if length == 0 || length > 16 || hex.len() != length * 2 {
        return None;
    }
    let mut bytes = Vec::with_capacity(length);
    let digits = hex.as_bytes();
    let mut index = 0;
    while index < digits.len() {
        let pair = std::str::from_utf8(digits.get(index..index + 2)?).ok()?;
        let parsed = u8::from_str_radix(pair, 16).ok()?;
        bytes.push(parsed);
        index += 2;
    }
    Some(LogLine::Report {
        report_id,
        bytes,
        at,
    })
}

/// Whether a report is the shape this remote sends for an ordinary key.
pub fn is_remote_key_report(report_id: u64, bytes: &[u8]) -> bool {
    if report_id == 1 {
        return bytes.len() == 1 || bytes.len() == 2;
    }
    if report_id == 2 {
        return bytes.len() == 2;
    }
    false
}

/// Pair report sentences with the dispatch that identifies their remote.
#[derive(Debug, Default)]
pub struct LogAttributor {
    pending: Vec<(String, f64)>,
}

impl LogAttributor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one sentence.
    pub fn accept(&mut self, line: LogLine) -> Option<AttributedReport> {
        match line {
            LogLine::Dispatch { peripheral, at } => {
                self.pending
                    .retain(|(_, entry_at)| at - entry_at <= ATTRIBUTION_WINDOW_MS);
                self.pending.push((peripheral, at));
                None
            }
            LogLine::Report {
                report_id,
                bytes,
                at,
            } => {
                let fresh: Vec<&String> = self
                    .pending
                    .iter()
                    .filter(|(_, entry_at)| {
                        let gap = at - entry_at;
                        (0.0..=ATTRIBUTION_WINDOW_MS).contains(&gap)
                    })
                    .map(|(peripheral, _)| peripheral)
                    .collect();
                let mut unique: Vec<&String> = Vec::new();
                for peripheral in fresh {
                    if !unique.contains(&peripheral) {
                        unique.push(peripheral);
                    }
                }
                if unique.len() != 1 {
                    return None;
                }
                Some(AttributedReport {
                    peripheral: unique[0].clone(),
                    report_id,
                    bytes,
                })
            }
            LogLine::Redacted { .. } => None,
        }
    }

    /// Forget pending dispatches.
    pub fn reset(&mut self) {
        self.pending.clear();
    }
}
