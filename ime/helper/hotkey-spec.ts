/**
 * The Windows virtual-key form of the IME's hotkey setting.
 *
 * The canonical chord parser lives in the shared remote action code; the Windows
 * tray/TSF frontends only need the final key code and modifier flags. Computing
 * it in Node keeps the two native frontends from re-implementing the grammar.
 */
import { parseChord } from '../remote/actions/chord.ts'
import { macosKeyMapping } from '../remote/actions/darwin.ts'
import { windowsVirtualKeyCodes } from '../remote/actions/win32.ts'

/** One hotkey, in the vocabulary a Windows low-level keyboard hook sees. */
export interface WindowsHotkeySpec {
  readonly vk: number
  readonly ctrl: boolean
  readonly alt: boolean
  readonly shift: boolean
  readonly meta: boolean
}

/**
 * Translate the configured chord into virtual-key facts, or null when it is not
 * a chord the Windows backend understands.
 * @param hotkey - the IME setting string, e.g. Ctrl+Alt+Space.
 * @returns the virtual key plus modifier flags, or null for an unknown chord.
 */
export function windowsHotkeySpec(hotkey: string): WindowsHotkeySpec | null {
  const chord = parseChord(hotkey)
  if (chord === null) return null
  try {
    const codes = windowsVirtualKeyCodes(chord)
    const vk = codes[codes.length - 1]
    if (vk === undefined) return null
    return { vk, ctrl: chord.ctrl, alt: chord.alt, shift: chord.shift, meta: chord.meta }
  } catch {
    return null
  }
}

/** One hotkey, in the vocabulary fcitx5 / X11 keysyms see on Linux. */
export interface LinuxHotkeySpec {
  readonly keysym: number
  readonly ctrl: boolean
  readonly alt: boolean
  readonly shift: boolean
  readonly meta: boolean
}

/** X11 keysyms for canonical `KeyboardEvent.code` names accepted as IME hotkeys. */
export const LINUX_X11_KEYSYMS: Readonly<Record<string, number>> = {
  Space: 0x0020,
  Enter: 0xff0d,
  Tab: 0xff09,
  Escape: 0xff1b,
  Backspace: 0xff08,
  Delete: 0xffff,
  Insert: 0xff63,
  Home: 0xff50,
  End: 0xff57,
  PageUp: 0xff55,
  PageDown: 0xff56,
  ArrowLeft: 0xff51,
  ArrowUp: 0xff52,
  ArrowRight: 0xff53,
  ArrowDown: 0xff54,
  F1: 0xffbe,
  F2: 0xffbf,
  F3: 0xffc0,
  F4: 0xffc1,
  F5: 0xffc2,
  F6: 0xffc3,
  F7: 0xffc4,
  F8: 0xffc5,
  F9: 0xffc6,
  F10: 0xffc7,
  F11: 0xffc8,
  F12: 0xffc9,
  F13: 0xffca,
  F14: 0xffcb,
  F15: 0xffcc,
  F16: 0xffcd,
  F17: 0xffce,
  F18: 0xffcf,
  F19: 0xffd0,
  F20: 0xffd1,
  F21: 0xffd2,
  F22: 0xffd3,
  F23: 0xffd4,
  F24: 0xffd5,
  KeyA: 0x0061,
  KeyB: 0x0062,
  KeyC: 0x0063,
  KeyD: 0x0064,
  KeyE: 0x0065,
  KeyF: 0x0066,
  KeyG: 0x0067,
  KeyH: 0x0068,
  KeyI: 0x0069,
  KeyJ: 0x006a,
  KeyK: 0x006b,
  KeyL: 0x006c,
  KeyM: 0x006d,
  KeyN: 0x006e,
  KeyO: 0x006f,
  KeyP: 0x0070,
  KeyQ: 0x0071,
  KeyR: 0x0072,
  KeyS: 0x0073,
  KeyT: 0x0074,
  KeyU: 0x0075,
  KeyV: 0x0076,
  KeyW: 0x0077,
  KeyX: 0x0078,
  KeyY: 0x0079,
  KeyZ: 0x007a,
  Digit0: 0x0030,
  Digit1: 0x0031,
  Digit2: 0x0032,
  Digit3: 0x0033,
  Digit4: 0x0034,
  Digit5: 0x0035,
  Digit6: 0x0036,
  Digit7: 0x0037,
  Digit8: 0x0038,
  Digit9: 0x0039,
  Comma: 0x002c,
  Period: 0x002e,
  Slash: 0x002f,
  Backslash: 0x005c,
  Backquote: 0x0060,
  Minus: 0x002d,
  Equal: 0x003d,
  Semicolon: 0x003b,
  Quote: 0x0027,
  BracketLeft: 0x005b,
  BracketRight: 0x005d,
  Numpad0: 0xffb0,
  Numpad1: 0xffb1,
  Numpad2: 0xffb2,
  Numpad3: 0xffb3,
  Numpad4: 0xffb4,
  Numpad5: 0xffb5,
  Numpad6: 0xffb6,
  Numpad7: 0xffb7,
  Numpad8: 0xffb8,
  Numpad9: 0xffb9,
  NumpadMultiply: 0xffaa,
  NumpadAdd: 0xffab,
  NumpadSubtract: 0xffad,
  NumpadDecimal: 0xffae,
  NumpadDivide: 0xffaf,
  NumpadEnter: 0xff8d,
}

/**
 * Translate the configured chord into Linux X11 keysym facts, or null when the
 * chord cannot be a keyboard hotkey on Linux.
 * @param hotkey - the IME setting string, e.g. Ctrl+Alt+Space.
 * @returns the X11 keysym plus modifier flags, or null for an unknown/media chord.
 */
export function linuxHotkeySpec(hotkey: string): LinuxHotkeySpec | null {
  const chord = parseChord(hotkey)
  if (chord === null) return null
  const keysym = LINUX_X11_KEYSYMS[chord.code]
  if (keysym === undefined) return null
  return {
    keysym,
    ctrl: chord.ctrl,
    alt: chord.alt,
    shift: chord.shift,
    meta: chord.meta,
  }
}

/**
 * Translate the configured chord for the active host platform, or null when unsupported.
 * @param hotkey - the IME setting string.
 * @param platform - host platform.
 * @returns platform-specific hotkey spec or null.
 */
export function platformHotkeySpec(
  hotkey: string,
  platform: NodeJS.Platform = process.platform,
): WindowsHotkeySpec | DarwinHotkeySpec | LinuxHotkeySpec | null {
  if (platform === 'win32') return windowsHotkeySpec(hotkey)
  if (platform === 'darwin') return darwinHotkeySpec(hotkey)
  return linuxHotkeySpec(hotkey)
}

/** One hotkey, in the vocabulary a macOS CGEventTap sees. */
export interface DarwinHotkeySpec {
  readonly keyCode: number
  readonly ctrl: boolean
  readonly alt: boolean
  readonly shift: boolean
  readonly meta: boolean
}

/**
 * Translate the configured chord into macOS key-code facts, or null when the
 * chord cannot be a keyboard hotkey on macOS.
 * @param hotkey - the IME setting string, e.g. Ctrl+Alt+Space.
 * @returns the virtual key code plus modifier booleans, or null for an unknown
 * or media chord.
 */
export function darwinHotkeySpec(hotkey: string): DarwinHotkeySpec | null {
  const chord = parseChord(hotkey)
  if (chord === null) return null
  try {
    const mapping = macosKeyMapping(chord)
    if (mapping.kind !== 'key') return null
    return {
      keyCode: mapping.keyCode,
      ctrl: chord.ctrl,
      alt: chord.alt,
      shift: chord.shift,
      meta: chord.meta,
    }
  } catch {
    return null
  }
}
