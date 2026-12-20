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
