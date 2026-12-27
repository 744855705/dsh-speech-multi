//! The text form of one keyboard chord, shared by the settings page and the
//! remote action executor.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::platform::ParsedChord;

fn modifier_name(token: &str) -> Option<&'static str> {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some("ctrl"),
        "alt" | "option" => Some("alt"),
        "shift" => Some("shift"),
        "meta" | "cmd" | "command" | "super" | "win" => Some("meta"),
        _ => None,
    }
}

static NAMED_CODES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
        ("space", "Space"),
        ("enter", "Enter"),
        ("return", "Enter"),
        ("esc", "Escape"),
        ("escape", "Escape"),
        ("tab", "Tab"),
        ("backspace", "Backspace"),
        ("delete", "Delete"),
        ("insert", "Insert"),
        ("home", "Home"),
        ("end", "End"),
        ("pageup", "PageUp"),
        ("pagedown", "PageDown"),
        ("arrowup", "ArrowUp"),
        ("arrowdown", "ArrowDown"),
        ("arrowleft", "ArrowLeft"),
        ("arrowright", "ArrowRight"),
        ("up", "ArrowUp"),
        ("down", "ArrowDown"),
        ("left", "ArrowLeft"),
        ("right", "ArrowRight"),
        ("slash", "Slash"),
        ("comma", "Comma"),
        ("period", "Period"),
        ("backslash", "Backslash"),
        ("backquote", "Backquote"),
        ("minus", "Minus"),
        ("equal", "Equal"),
        ("semicolon", "Semicolon"),
        ("quote", "Quote"),
        ("bracketleft", "BracketLeft"),
        ("bracketright", "BracketRight"),
        ("mediaplaypause", "MediaPlayPause"),
        ("playpause", "MediaPlayPause"),
        ("mediatracknext", "MediaTrackNext"),
        ("medianext", "MediaTrackNext"),
        ("mediatrackprevious", "MediaTrackPrevious"),
        ("mediaprevious", "MediaTrackPrevious"),
        ("mediastop", "MediaStop"),
        ("audiovolumeup", "AudioVolumeUp"),
        ("volumeup", "AudioVolumeUp"),
        ("audiovolumedown", "AudioVolumeDown"),
        ("volumedown", "AudioVolumeDown"),
        ("audiovolumemute", "AudioVolumeMute"),
        ("volumemute", "AudioVolumeMute"),
    ])
});

static PUNCTUATION: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
        (",", "Comma"),
        (".", "Period"),
        ("/", "Slash"),
        ("\\", "Backslash"),
        ("`", "Backquote"),
        ("-", "Minus"),
        ("=", "Equal"),
        (";", "Semicolon"),
        ("'", "Quote"),
        ("[", "BracketLeft"),
        ("]", "BracketRight"),
    ])
});

static NUMPAD_CODES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
        ("numpad0", "Numpad0"),
        ("numpad1", "Numpad1"),
        ("numpad2", "Numpad2"),
        ("numpad3", "Numpad3"),
        ("numpad4", "Numpad4"),
        ("numpad5", "Numpad5"),
        ("numpad6", "Numpad6"),
        ("numpad7", "Numpad7"),
        ("numpad8", "Numpad8"),
        ("numpad9", "Numpad9"),
        ("numpadadd", "NumpadAdd"),
        ("numpadsubtract", "NumpadSubtract"),
        ("numpadmultiply", "NumpadMultiply"),
        ("numpaddivide", "NumpadDivide"),
        ("numpaddecimal", "NumpadDecimal"),
        ("numpadenter", "NumpadEnter"),
    ])
});

static STANDALONE_CODES: LazyLock<HashMap<&'static str, ()>> = LazyLock::new(|| {
    [
        "Enter",
        "Escape",
        "Tab",
        "Backspace",
        "Delete",
        "Insert",
        "Home",
        "End",
        "PageUp",
        "PageDown",
        "ArrowUp",
        "ArrowDown",
        "ArrowLeft",
        "ArrowRight",
        "MediaPlayPause",
        "MediaTrackNext",
        "MediaTrackPrevious",
        "MediaStop",
        "AudioVolumeUp",
        "AudioVolumeDown",
        "AudioVolumeMute",
    ]
    .into_iter()
    .map(|code| (code, ()))
    .collect()
});

fn is_ascii_digit(character: char) -> bool {
    character.is_ascii_digit()
}

fn is_f_key(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix('f') else {
        return false;
    };
    if rest.is_empty() || rest.len() > 2 || !rest.chars().all(is_ascii_digit) {
        return false;
    }
    match rest.parse::<u32>() {
        Ok(number) => (1..=24).contains(&number),
        Err(_) => false,
    }
}

fn is_standalone_allowed(code: &str) -> bool {
    if STANDALONE_CODES.contains_key(code) {
        return true;
    }
    let Some(rest) = code.strip_prefix('F') else {
        return false;
    };
    if rest.is_empty() || rest.len() > 2 || !rest.chars().all(is_ascii_digit) {
        return false;
    }
    match rest.parse::<u32>() {
        Ok(number) => (1..=24).contains(&number),
        Err(_) => false,
    }
}

fn code_of(token: &str) -> Option<String> {
    let lower = token.to_ascii_lowercase();
    if let Some(named) = NAMED_CODES.get(lower.as_str()) {
        return Some((*named).to_string());
    }
    if let Some(named) = NUMPAD_CODES.get(lower.as_str()) {
        return Some((*named).to_string());
    }
    if let Some(named) = PUNCTUATION.get(token) {
        return Some((*named).to_string());
    }
    if token.len() == 4
        && token.starts_with("Key")
        && token[3..]
            .chars()
            .all(|character| character.is_ascii_uppercase())
    {
        return Some(token.to_string());
    }
    if token.len() == 6 && token.starts_with("Digit") && token[5..].chars().all(is_ascii_digit) {
        return Some(token.to_string());
    }
    if lower.len() == 1
        && lower
            .chars()
            .all(|character| character.is_ascii_lowercase())
    {
        return Some(format!("Key{}", lower.to_ascii_uppercase()));
    }
    if lower.starts_with("numpad")
        && lower.len() > 6
        && lower[6..]
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return Some(token.to_string());
    }
    if lower.len() == 1 && lower.chars().all(is_ascii_digit) {
        return Some(format!("Digit{lower}"));
    }
    if is_f_key(&lower) {
        return Some(token.to_ascii_uppercase());
    }
    if token.starts_with("Arrow")
        && matches!(token, "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight")
    {
        return Some(token.to_string());
    }
    if token.starts_with("Media")
        && token.len() > 5
        && token[5..]
            .chars()
            .all(|character| character.is_ascii_alphabetic())
    {
        return Some(token.to_string());
    }
    if matches!(
        token,
        "AudioVolumeUp" | "AudioVolumeDown" | "AudioVolumeMute"
    ) {
        return Some(token.to_string());
    }
    None
}

/// Parse one chord expression.
pub fn parse_chord(text: &str) -> Option<ParsedChord> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let key_part = *parts.last()?;
    let code = code_of(key_part)?;
    let mut parsed = ParsedChord {
        code,
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };
    for part in &parts[..parts.len() - 1] {
        match modifier_name(part)? {
            "ctrl" => parsed.ctrl = true,
            "alt" => parsed.alt = true,
            "shift" => parsed.shift = true,
            "meta" => parsed.meta = true,
            _ => return None,
        }
    }
    let has_modifier = parsed.ctrl || parsed.alt || parsed.shift || parsed.meta;
    if !has_modifier && !is_standalone_allowed(&parsed.code) {
        return None;
    }
    Some(parsed)
}
