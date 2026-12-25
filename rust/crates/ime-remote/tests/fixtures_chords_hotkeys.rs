use std::collections::HashMap;

use ime_remote::actions::chord::parse_chord;
use ime_remote::actions::darwin::{
    macos_key_mapping, MacOsKeyMapping, MACOS_KEY_CODES, MACOS_MEDIA_CODES,
};
use ime_remote::actions::linux::LINUX_X11_KEYSYMS;
use ime_remote::actions::win32::{windows_virtual_key_codes, WINDOWS_VK_CODES};
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../fixtures/remote_chords_and_hotkeys.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("fixture JSON")
}

#[derive(Debug, PartialEq, Eq)]
struct Spec {
    value: u64,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
}

fn spec_from_fixture(value: &Value, value_key: &str) -> Option<Spec> {
    if value.is_null() {
        return None;
    }
    Some(Spec {
        value: value[value_key].as_u64().expect("spec value"),
        ctrl: value["ctrl"].as_bool().expect("ctrl"),
        alt: value["alt"].as_bool().expect("alt"),
        shift: value["shift"].as_bool().expect("shift"),
        meta: value["meta"].as_bool().expect("meta"),
    })
}

fn linux_spec(expression: &str) -> Option<Spec> {
    let chord = parse_chord(expression)?;
    let keysym = *LINUX_X11_KEYSYMS.get(chord.code.as_str())?;
    Some(Spec {
        value: u64::from(keysym),
        ctrl: chord.ctrl,
        alt: chord.alt,
        shift: chord.shift,
        meta: chord.meta,
    })
}

fn windows_spec(expression: &str) -> Option<Spec> {
    let chord = parse_chord(expression)?;
    let vk = *WINDOWS_VK_CODES.get(chord.code.as_str())?;
    Some(Spec {
        value: u64::from(vk),
        ctrl: chord.ctrl,
        alt: chord.alt,
        shift: chord.shift,
        meta: chord.meta,
    })
}

fn darwin_spec(expression: &str) -> Option<Spec> {
    let chord = parse_chord(expression)?;
    match macos_key_mapping(&chord).ok()? {
        MacOsKeyMapping::Key { key_code, .. } => Some(Spec {
            value: u64::from(key_code),
            ctrl: chord.ctrl,
            alt: chord.alt,
            shift: chord.shift,
            meta: chord.meta,
        }),
        MacOsKeyMapping::Media { .. } => None,
    }
}

#[test]
fn parse_cases_match_fixture() {
    let root = fixture();
    for case in root["parseCases"].as_array().expect("parseCases") {
        let input = case["input"].as_str().expect("input");
        let actual = parse_chord(input);
        if case["parsed"].is_null() {
            assert!(actual.is_none(), "expected null for {input:?}");
            continue;
        }
        let parsed = actual.unwrap_or_else(|| panic!("expected parsed chord for {input:?}"));
        let expected = &case["parsed"];
        assert_eq!(parsed.code, expected["code"].as_str().expect("code"));
        assert_eq!(parsed.ctrl, expected["ctrl"].as_bool().expect("ctrl"));
        assert_eq!(parsed.alt, expected["alt"].as_bool().expect("alt"));
        assert_eq!(parsed.shift, expected["shift"].as_bool().expect("shift"));
        assert_eq!(parsed.meta, expected["meta"].as_bool().expect("meta"));
    }
}

#[test]
fn key_tables_match_fixture() {
    let root = fixture();
    let tables = &root["tables"];
    let windows: HashMap<String, u32> = WINDOWS_VK_CODES
        .iter()
        .map(|(key, value)| ((*key).to_string(), *value))
        .collect();
    let expected_windows: HashMap<String, u32> = tables["windowsVkCodes"]
        .as_object()
        .expect("windowsVkCodes")
        .iter()
        .map(|(key, value)| (key.clone(), value.as_u64().expect("vk") as u32))
        .collect();
    assert_eq!(windows, expected_windows);

    let macos: HashMap<String, u32> = MACOS_KEY_CODES
        .iter()
        .map(|(key, value)| ((*key).to_string(), *value))
        .collect();
    let expected_macos: HashMap<String, u32> = tables["macosKeyCodes"]
        .as_object()
        .expect("macosKeyCodes")
        .iter()
        .map(|(key, value)| (key.clone(), value.as_u64().expect("keyCode") as u32))
        .collect();
    assert_eq!(macos, expected_macos);

    let media: HashMap<String, String> = MACOS_MEDIA_CODES
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect();
    let expected_media: HashMap<String, String> = tables["macosMedia"]
        .as_object()
        .expect("macosMedia")
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().expect("media").to_string()))
        .collect();
    assert_eq!(media, expected_media);

    let keysyms: HashMap<String, u32> = LINUX_X11_KEYSYMS
        .iter()
        .map(|(key, value)| ((*key).to_string(), *value))
        .collect();
    let expected_keysyms: HashMap<String, u32> = tables["linuxX11Keysyms"]
        .as_object()
        .expect("linuxX11Keysyms")
        .iter()
        .map(|(key, value)| (key.clone(), value.as_u64().expect("keysym") as u32))
        .collect();
    assert_eq!(keysyms, expected_keysyms);
}

#[test]
fn windows_modifiers_match_fixture() {
    let root = fixture();
    let modifiers = &root["tables"]["windowsModifiers"];
    let chord = parse_chord("Ctrl+Alt+Shift+Meta+Space").expect("chord");
    let codes = windows_virtual_key_codes(&chord).expect("codes");
    let expected = vec![
        modifiers["ctrl"].as_u64().expect("ctrl") as u32,
        modifiers["alt"].as_u64().expect("alt") as u32,
        modifiers["shift"].as_u64().expect("shift") as u32,
        modifiers["meta"].as_u64().expect("meta") as u32,
        0x20,
    ];
    assert_eq!(codes, expected);
}

#[test]
fn unsupported_tables_match_fixture() {
    let root = fixture();
    let unsupported = &root["unsupported"];
    for code in unsupported["macosCodes"].as_array().expect("macosCodes") {
        let code = code.as_str().expect("code");
        assert!(
            !MACOS_KEY_CODES.contains_key(code),
            "unexpected macOS code {code}"
        );
    }
    assert_eq!(
        unsupported["windowsCodes"]
            .as_array()
            .expect("windowsCodes")
            .len(),
        0
    );
}

#[test]
fn platform_specs_match_fixture() {
    let root = fixture();
    let specs = &root["platformSpecs"];
    for case in specs["windows"].as_array().expect("windows") {
        let input = case["input"].as_str().expect("input");
        assert_eq!(
            windows_spec(input),
            spec_from_fixture(&case["spec"], "vk"),
            "windows {input}"
        );
    }
    for case in specs["linux"].as_array().expect("linux") {
        let input = case["input"].as_str().expect("input");
        assert_eq!(
            linux_spec(input),
            spec_from_fixture(&case["spec"], "keysym"),
            "linux {input}"
        );
    }
    for case in specs["darwin"].as_array().expect("darwin") {
        let input = case["input"].as_str().expect("input");
        assert_eq!(
            darwin_spec(input),
            spec_from_fixture(&case["spec"], "keyCode"),
            "darwin {input}"
        );
    }
    for case in specs["dispatch"].as_array().expect("dispatch") {
        let input = case["input"].as_str().expect("input");
        let platform = case["platform"].as_str().expect("platform");
        let (actual, key) = match platform {
            "win32" => (windows_spec(input), "vk"),
            "linux" => (linux_spec(input), "keysym"),
            "darwin" => (darwin_spec(input), "keyCode"),
            other => panic!("unknown platform {other}"),
        };
        assert_eq!(
            actual,
            spec_from_fixture(&case["spec"], key),
            "dispatch {platform} {input}"
        );
    }
}

#[test]
fn macos_media_mapping_works() {
    let chord = parse_chord("MediaPlayPause").expect("chord");
    assert_eq!(
        macos_key_mapping(&chord),
        Ok(MacOsKeyMapping::Media {
            name: "MediaPlayPause".to_string()
        })
    );
    let modified = parse_chord("Ctrl+MediaPlayPause").expect("chord");
    assert!(macos_key_mapping(&modified).is_err());
}
