/**
 * The text form of one keyboard chord, shared by the settings page and the
 * remote action executor.
 *
 * The grammar is the same modifier-plus-key expression used by the G9N9N remote
 * plugin ("Ctrl+Shift+Space", "Shift+Enter", "MediaPlayPause"), adapted so a
 * system-level remote key can also send bare navigation and media keys. The
 * resulting `code` is a `KeyboardEvent.code` spelling; each platform action
 * backend translates it to its own key codes.
 */

/** One parsed chord. */
export interface ParsedChord {
  /** `KeyboardEvent.code` spelling, e.g. `Space`, `KeyA`, `ArrowUp`. */
  readonly code: string
  readonly ctrl: boolean
  readonly alt: boolean
  readonly shift: boolean
  readonly meta: boolean
}

const MODIFIER_NAMES: Readonly<Record<string, 'ctrl' | 'alt' | 'shift' | 'meta'>> = {
  ctrl: 'ctrl',
  control: 'ctrl',
  alt: 'alt',
  option: 'alt',
  shift: 'shift',
  meta: 'meta',
  cmd: 'meta',
  command: 'meta',
  super: 'meta',
  win: 'meta',
}

/** Names whose browser spelling is not the single character the user typed. */
const NAMED_CODES: Readonly<Record<string, string>> = {
  space: 'Space',
  enter: 'Enter',
  return: 'Enter',
  esc: 'Escape',
  escape: 'Escape',
  tab: 'Tab',
  backspace: 'Backspace',
  delete: 'Delete',
  insert: 'Insert',
  home: 'Home',
  end: 'End',
  pageup: 'PageUp',
  pagedown: 'PageDown',
  arrowup: 'ArrowUp',
  arrowdown: 'ArrowDown',
  arrowleft: 'ArrowLeft',
  arrowright: 'ArrowRight',
  up: 'ArrowUp',
  down: 'ArrowDown',
  left: 'ArrowLeft',
  right: 'ArrowRight',
  slash: 'Slash',
  comma: 'Comma',
  period: 'Period',
  backslash: 'Backslash',
  backquote: 'Backquote',
  minus: 'Minus',
  equal: 'Equal',
  semicolon: 'Semicolon',
  quote: 'Quote',
  bracketleft: 'BracketLeft',
  bracketright: 'BracketRight',
  mediaplaypause: 'MediaPlayPause',
  playpause: 'MediaPlayPause',
  mediatracknext: 'MediaTrackNext',
  medianext: 'MediaTrackNext',
  mediatrackprevious: 'MediaTrackPrevious',
  mediaprevious: 'MediaTrackPrevious',
  mediastop: 'MediaStop',
  audiovolumeup: 'AudioVolumeUp',
  volumeup: 'AudioVolumeUp',
  audiovolumedown: 'AudioVolumeDown',
  volumedown: 'AudioVolumeDown',
  audiovolumemute: 'AudioVolumeMute',
  volumemute: 'AudioVolumeMute',
}

/** Punctuation the user types as itself rather than by name. */
const PUNCTUATION: Readonly<Record<string, string>> = {
  ',': 'Comma',
  '.': 'Period',
  '/': 'Slash',
  '\\': 'Backslash',
  '`': 'Backquote',
  '-': 'Minus',
  '=': 'Equal',
  ';': 'Semicolon',
  "'": 'Quote',
  '[': 'BracketLeft',
  ']': 'BracketRight',
}

const NUMPAD_CODES: Readonly<Record<string, string>> = {
  numpad0: 'Numpad0',
  numpad1: 'Numpad1',
  numpad2: 'Numpad2',
  numpad3: 'Numpad3',
  numpad4: 'Numpad4',
  numpad5: 'Numpad5',
  numpad6: 'Numpad6',
  numpad7: 'Numpad7',
  numpad8: 'Numpad8',
  numpad9: 'Numpad9',
  numpadadd: 'NumpadAdd',
  numpadsubtract: 'NumpadSubtract',
  numpadmultiply: 'NumpadMultiply',
  numpaddivide: 'NumpadDivide',
  numpaddecimal: 'NumpadDecimal',
  numpadenter: 'NumpadEnter',
}

/**
 * Normalize one key token to `KeyboardEvent.code`.
 * @param token - token from the configuration.
 * @returns the code, or null when the token is not supported.
 */
function codeOf(token: string): string | null {
  const lower = token.toLowerCase()
  const named = NAMED_CODES[lower] ?? NUMPAD_CODES[lower] ?? PUNCTUATION[token]
  if (named !== undefined) return named
  if (/^Key[A-Z]$/u.test(token)) return token
  if (/^Digit[0-9]$/u.test(token)) return token
  if (/^[a-z]$/u.test(lower)) return `Key${lower.toUpperCase()}`
  if (/^numpad[a-z0-9]+$/u.test(lower)) return token
  if (/^[0-9]$/u.test(lower)) return `Digit${lower}`
  if (/^f([1-9]|1[0-9]|2[0-4])$/u.test(lower)) return token.toUpperCase()
  if (/^(Arrow(Up|Down|Left|Right)|Media[A-Za-z]+|AudioVolume(Up|Down|Mute))$/u.test(token)) return token
  return null
}

/** Keys that may be sent without a modifier; typing letters would fire while typing. */
const STANDALONE_CODES = new Set([
  'Enter',
  'Escape',
  'Tab',
  'Backspace',
  'Delete',
  'Insert',
  'Home',
  'End',
  'PageUp',
  'PageDown',
  'ArrowUp',
  'ArrowDown',
  'ArrowLeft',
  'ArrowRight',
  'MediaPlayPause',
  'MediaTrackNext',
  'MediaTrackPrevious',
  'MediaStop',
  'AudioVolumeUp',
  'AudioVolumeDown',
  'AudioVolumeMute',
])

function isStandaloneAllowed(code: string): boolean {
  return STANDALONE_CODES.has(code) || /^F([1-9]|1[0-9]|2[0-4])$/u.test(code)
}

/**
 * Parse one chord expression.
 * @param text - e.g. `Ctrl+Shift+Space`, `Shift+Enter`, `MediaPlayPause`.
 * @returns the parsed chord, or null when the expression is not usable.
 */
export function parseChord(text: string): ParsedChord | null {
  const trimmed = text.trim()
  if (trimmed === '') return null
  const parts = trimmed
    .split('+')
    .map(part => part.trim())
    .filter(part => part !== '')
  const keyPart = parts[parts.length - 1]
  if (keyPart === undefined) return null
  const code = codeOf(keyPart)
  if (code === null) return null

  const modifiers = { ctrl: false, alt: false, shift: false, meta: false }
  for (const part of parts.slice(0, -1)) {
    const modifier = MODIFIER_NAMES[part.toLowerCase()]
    if (modifier === undefined) return null
    modifiers[modifier] = true
  }
  const hasModifier = modifiers.ctrl || modifiers.alt || modifiers.shift || modifiers.meta
  if (!hasModifier && !isStandaloneAllowed(code)) return null
  return { code, ...modifiers }
}
