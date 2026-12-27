//! Three-platform hotkey specs derived from the canonical chord grammar.
//!
//! The chord parser and the platform key tables live in the shared remote-action code; the
//! native frontends only need the final key code and modifier flags.

use ime_remote::actions::chord::parse_chord;
use ime_remote::actions::darwin::{macos_key_mapping, MacOsKeyMapping};
use ime_remote::actions::linux::LINUX_X11_KEYSYMS;
use ime_remote::actions::win32::windows_virtual_key_codes;
use serde::Serialize;
use speech_protocol::PlatformId;

/// One hotkey, in the vocabulary a Windows low-level keyboard hook sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowsHotkeySpec {
    pub vk: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// One hotkey, in the vocabulary fcitx5 / X11 keysyms see on Linux.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinuxHotkeySpec {
    pub keysym: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// One hotkey, in the vocabulary a macOS CGEventTap sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DarwinHotkeySpec {
    pub key_code: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// Platform-specific hotkey spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeySpec {
    Windows(WindowsHotkeySpec),
    Darwin(DarwinHotkeySpec),
    Linux(LinuxHotkeySpec),
}

/// Translate the configured chord into virtual-key facts, or null when unsupported.
#[must_use]
pub fn windows_hotkey_spec(hotkey: &str) -> Option<WindowsHotkeySpec> {
    let chord = parse_chord(hotkey)?;
    let codes = windows_virtual_key_codes(&chord).ok()?;
    let vk = *codes.last()?;
    Some(WindowsHotkeySpec {
        vk,
        ctrl: chord.ctrl,
        alt: chord.alt,
        shift: chord.shift,
        meta: chord.meta,
    })
}

/// Translate the configured chord into Linux X11 keysym facts, or null when unsupported.
#[must_use]
pub fn linux_hotkey_spec(hotkey: &str) -> Option<LinuxHotkeySpec> {
    let chord = parse_chord(hotkey)?;
    let keysym = *LINUX_X11_KEYSYMS.get(chord.code.as_str())?;
    Some(LinuxHotkeySpec {
        keysym,
        ctrl: chord.ctrl,
        alt: chord.alt,
        shift: chord.shift,
        meta: chord.meta,
    })
}

/// Translate the configured chord into macOS key-code facts, or null when unsupported.
#[must_use]
pub fn darwin_hotkey_spec(hotkey: &str) -> Option<DarwinHotkeySpec> {
    let chord = parse_chord(hotkey)?;
    match macos_key_mapping(&chord).ok()? {
        MacOsKeyMapping::Key { key_code, .. } => Some(DarwinHotkeySpec {
            key_code,
            ctrl: chord.ctrl,
            alt: chord.alt,
            shift: chord.shift,
            meta: chord.meta,
        }),
        MacOsKeyMapping::Media { .. } => None,
    }
}

/// Translate the configured chord for the given host platform, or null when unsupported.
#[must_use]
pub fn platform_hotkey_spec(hotkey: &str, platform: PlatformId) -> Option<HotkeySpec> {
    match platform {
        PlatformId::Windows => windows_hotkey_spec(hotkey).map(HotkeySpec::Windows),
        PlatformId::Darwin => darwin_hotkey_spec(hotkey).map(HotkeySpec::Darwin),
        _ => linux_hotkey_spec(hotkey).map(HotkeySpec::Linux),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_the_default_chord_to_low_level_hook_fields() {
        let spec = windows_hotkey_spec("Ctrl+Alt+Space");
        assert_eq!(
            spec,
            Some(WindowsHotkeySpec {
                vk: 0x20,
                ctrl: true,
                alt: true,
                shift: false,
                meta: false,
            })
        );
        assert_eq!(
            windows_hotkey_spec("Ctrl+Shift+K").map(|item| item.vk),
            Some(0x4b)
        );
        assert_eq!(windows_hotkey_spec("NotAKey"), None);
    }

    #[test]
    fn translates_linux_keysyms_and_validates_chords_per_platform() {
        let space = linux_hotkey_spec("Ctrl+Alt+Space");
        assert_eq!(
            space,
            Some(LinuxHotkeySpec {
                keysym: 0x0020,
                ctrl: true,
                alt: true,
                shift: false,
                meta: false,
            })
        );
        assert_eq!(
            linux_hotkey_spec("F13").map(|item| item.keysym),
            Some(0xffca)
        );
        assert_eq!(
            linux_hotkey_spec("Ctrl+Numpad0").map(|item| item.keysym),
            Some(0xffb0)
        );
        assert_eq!(
            platform_hotkey_spec("MediaPlayPause", PlatformId::Linux),
            None
        );
        assert_eq!(
            platform_hotkey_spec("MediaPlayPause", PlatformId::Darwin),
            None
        );
        assert_eq!(
            platform_hotkey_spec("Ctrl+F16", PlatformId::Windows),
            Some(HotkeySpec::Windows(WindowsHotkeySpec {
                vk: 0x7f,
                ctrl: true,
                alt: false,
                shift: false,
                meta: false,
            }))
        );
        assert_eq!(
            platform_hotkey_spec("Ctrl+F16", PlatformId::Darwin),
            Some(HotkeySpec::Darwin(DarwinHotkeySpec {
                key_code: 106,
                ctrl: true,
                alt: false,
                shift: false,
                meta: false,
            }))
        );
        assert_eq!(
            platform_hotkey_spec("Ctrl+Numpad5", PlatformId::Darwin).map(|spec| match spec {
                HotkeySpec::Darwin(item) => item.key_code,
                _ => 0,
            }),
            Some(87)
        );
    }
}
