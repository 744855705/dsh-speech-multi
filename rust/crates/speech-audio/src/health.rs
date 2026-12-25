//! Transcript sanity checks aligned with `src/health.ts`.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

/// Which rule rejected a transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthCheck {
    Marker,
    Empty,
    Density,
    Repetition,
}

impl HealthCheck {
    /// Wire/log spelling used by the baseline implementation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Marker => "marker",
            Self::Empty => "empty",
            Self::Density => "density",
            Self::Repetition => "repetition",
        }
    }
}

/// Outcome of the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthResult {
    Ok,
    Failed { check: HealthCheck, detail: String },
}

impl HealthResult {
    /// Whether the transcript passed every rule.
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// A finished decode awaiting inspection.
#[derive(Debug, Clone)]
pub struct HealthInput<'a> {
    /// Raw decoder output, markers included.
    pub text: &'a str,
    /// Recording length in seconds.
    pub audio_seconds: f64,
    /// Speech the detector found; defaults to the whole recording when absent.
    pub speech_seconds: Option<f64>,
}

static QWEN_LANGUAGE_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)language\s+[A-Za-z][A-Za-z ]*?\s*<(?:asr_text|asr)>").expect("valid regex")
});
static QWEN_SCHEMA_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<(?:asr_text|asr)>").expect("valid regex"));
static CONTROL_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<(?:sil|unk|blank|pad|s|noise|noise[_-]?token)>").expect("valid regex")
});
static SPACE_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ \t]{2,}").expect("valid regex"));
static LEAKED_LANGUAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)language").expect("valid regex"));
static TRAILING_MARKS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\p{P}+$").expect("valid regex"));
static PUNCTUATION_CHAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\p{P}$").expect("valid regex"));

/// Below this much detected speech, a short or empty result is normal.
const MIN_JUDGED_SECONDS: f64 = 3.0;
/// Characters per second below which content was clearly dropped.
const MIN_CHARS_PER_SECOND: f64 = 1.0;
/// Window length used to detect a decoder stuck in a loop.
const REPEAT_WINDOW: usize = 20;
/// How often one window may appear before the result is treated as a loop.
const REPEAT_LIMIT: usize = 3;
/// Content characters from which a transcript is a sentence rather than a fragment.
pub const PUNCTUATED_FROM_CHARS: usize = 5;

/// JavaScript's whitespace set, including U+FEFF but excluding U+0085.
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub(crate) fn trim_js(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn strip_language_prefix(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut search_from = 0usize;
    while search_from < text.len() {
        let Some(found) = QWEN_LANGUAGE_PREFIX.find(&text[search_from..]) else {
            break;
        };
        let start = search_from + found.start();
        let end = search_from + found.end();
        let preceded_by_letter = text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphabetic());
        if preceded_by_letter {
            let advance = text[start..].chars().next().map_or(1, char::len_utf8);
            search_from = start + advance;
            continue;
        }
        out.push_str(&text[last..start]);
        out.push(' ');
        last = end;
        search_from = end;
    }
    out.push_str(&text[last..]);
    out
}

/// Remove control tokens and redundant whitespace.
pub fn sanitize(text: &str) -> String {
    let stripped = strip_language_prefix(text);
    let no_schema = QWEN_SCHEMA_MARKER.replace_all(&stripped, " ");
    let no_control = CONTROL_TOKEN.replace_all(&no_schema, " ");
    let collapsed = SPACE_RUN.replace_all(&no_control, " ");
    trim_js(&collapsed).to_string()
}

fn contains_leaked_language(text: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for found in LEAKED_LANGUAGE.find_iter(text) {
        let before = text[..found.start()]
            .chars()
            .next_back()
            .is_some_and(is_word);
        let after = text[found.end()..].chars().next().is_some_and(is_word);
        if !before && !after {
            return true;
        }
    }
    false
}

fn find_loop(text: &str) -> Option<String> {
    let mut compact: Vec<u16> = Vec::new();
    for character in text.chars().filter(|c| !is_js_whitespace(*c)) {
        let mut buffer = [0u16; 2];
        compact.extend_from_slice(character.encode_utf16(&mut buffer));
    }
    if compact.len() < REPEAT_WINDOW * REPEAT_LIMIT {
        return None;
    }
    let mut seen: HashMap<&[u16], usize> = HashMap::new();
    for window in compact.windows(REPEAT_WINDOW) {
        let count = seen.get(window).copied().unwrap_or(0) + 1;
        if count >= REPEAT_LIMIT {
            return Some(String::from_utf16_lossy(window));
        }
        seen.insert(window, count);
    }
    None
}

fn punctuation(c: char) -> bool {
    let mut buffer = [0u8; 4];
    PUNCTUATION_CHAR.is_match(c.encode_utf8(&mut buffer))
}

/// Count the characters a mark could belong to, using UTF-16 code units like JavaScript.
pub fn content_length(text: &str) -> usize {
    text.chars()
        .filter(|c| !is_js_whitespace(*c) && !punctuation(*c))
        .map(char::len_utf16)
        .sum()
}

/// Drop the trailing punctuation of a fragment shorter than `PUNCTUATED_FROM_CHARS`.
pub fn trim_short_trailing_marks(text: &str) -> String {
    let trimmed = text.trim_end_matches(is_js_whitespace);
    let length = content_length(trimmed);
    if length == 0 || length >= PUNCTUATED_FROM_CHARS {
        return trimmed.to_string();
    }
    let stripped = TRAILING_MARKS.replace(trimmed, "");
    stripped.trim_end_matches(is_js_whitespace).to_string()
}

/// Inspect one transcript.
pub fn check_transcript(input: &HealthInput<'_>) -> HealthResult {
    let cleaned = sanitize(input.text);
    let speech_seconds = input.speech_seconds.unwrap_or(input.audio_seconds);
    let judged = speech_seconds >= MIN_JUDGED_SECONDS;
    if contains_leaked_language(&cleaned) {
        return HealthResult::Failed {
            check: HealthCheck::Marker,
            detail: "the decoder emitted the token \"language\" instead of a transcript"
                .to_string(),
        };
    }
    if cleaned.is_empty() {
        return if judged {
            HealthResult::Failed {
                check: HealthCheck::Empty,
                detail: format!("no text for {speech_seconds:.1}s of detected speech"),
            }
        } else {
            HealthResult::Ok
        };
    }
    let characters: usize = cleaned
        .chars()
        .filter(|c| !is_js_whitespace(*c))
        .map(char::len_utf16)
        .sum();
    let minimum = 10.0f64.max(speech_seconds * MIN_CHARS_PER_SECOND * 0.25);
    if judged && (characters as f64) < minimum {
        return HealthResult::Failed {
            check: HealthCheck::Density,
            detail: format!("{characters} characters for {speech_seconds:.1}s of detected speech"),
        };
    }
    if let Some(looped) = find_loop(&cleaned) {
        return HealthResult::Failed {
            check: HealthCheck::Repetition,
            detail: format!("decoder repeated \"{looped}\""),
        };
    }
    HealthResult::Ok
}
