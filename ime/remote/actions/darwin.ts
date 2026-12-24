/**
 * macOS system actions for the remote control.
 *
 * The InputMethodKit executable of the macOS frontend also serves as the small
 * native bridge (`--inject-key`, `--inject-media`, `--access`). Keeping one
 * binary means the app bundle that owns Accessibility and, for local dictation,
 * the microphone usage description is the same one that performs the action.
 */
import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { needs, READY, unsupported, type AccessState } from '../host/platform/backend.ts'
import type { ParsedChord } from './chord.ts'
import type { KeyboardPlatform, Launcher, PlatformActions } from './platform.ts'

/** macOS virtual key codes for canonical `KeyboardEvent.code` names. */
export const MACOS_KEY_CODES: Readonly<Record<string, number>> = {
  KeyA: 0,
  KeyS: 1,
  KeyD: 2,
  KeyF: 3,
  KeyH: 4,
  KeyG: 5,
  KeyZ: 6,
  KeyX: 7,
  KeyC: 8,
  KeyV: 9,
  KeyB: 11,
  KeyQ: 12,
  KeyW: 13,
  KeyE: 14,
  KeyR: 15,
  KeyY: 16,
  KeyT: 17,
  Digit1: 18,
  Digit2: 19,
  Digit3: 20,
  Digit4: 21,
  Digit6: 22,
  Digit5: 23,
  Equal: 24,
  Digit9: 25,
  Digit7: 26,
  Minus: 27,
  Digit8: 28,
  Digit0: 29,
  BracketRight: 30,
  KeyO: 31,
  KeyU: 32,
  BracketLeft: 33,
  KeyI: 34,
  KeyP: 35,
  Enter: 36,
  KeyL: 37,
  KeyJ: 38,
  Quote: 39,
  KeyK: 40,
  Semicolon: 41,
  Backslash: 42,
  Comma: 43,
  Slash: 44,
  KeyN: 45,
  KeyM: 46,
  Period: 47,
  Tab: 48,
  Space: 49,
  Backquote: 50,
  Backspace: 51,
  Escape: 53,
  CapsLock: 57,
  NumpadDecimal: 65,
  NumpadMultiply: 67,
  NumpadAdd: 69,
  NumpadDivide: 75,
  NumpadEnter: 76,
  NumpadSubtract: 78,
  Numpad0: 82,
  Numpad1: 83,
  Numpad2: 84,
  Numpad3: 85,
  Numpad4: 86,
  Numpad5: 87,
  Numpad6: 88,
  Numpad7: 89,
  Numpad8: 91,
  Numpad9: 92,
  F1: 122,
  F2: 120,
  F3: 99,
  F4: 118,
  F5: 96,
  F6: 97,
  F7: 98,
  F8: 100,
  F9: 101,
  F10: 109,
  F11: 103,
  F12: 111,
  F13: 105,
  F14: 107,
  F15: 113,
  F16: 106,
  F17: 64,
  F18: 79,
  F19: 80,
  F20: 90,
  PrintScreen: 105,
  Insert: 114,
  Home: 115,
  PageUp: 116,
  Delete: 117,
  End: 119,
  PageDown: 121,
  ArrowLeft: 123,
  ArrowRight: 124,
  ArrowDown: 125,
  ArrowUp: 126,
}

const MODIFIER_FLAGS = {
  shift: 0x00020000,
  ctrl: 0x00040000,
  alt: 0x00080000,
  meta: 0x00100000,
} as const

const MEDIA_CODES: Readonly<Record<string, string>> = {
  MediaPlayPause: 'MediaPlayPause',
  MediaTrackNext: 'MediaTrackNext',
  MediaTrackPrevious: 'MediaTrackPrevious',
  MediaStop: 'MediaStop',
  AudioVolumeUp: 'AudioVolumeUp',
  AudioVolumeDown: 'AudioVolumeDown',
  AudioVolumeMute: 'AudioVolumeMute',
}

/** What the native bridge has to do for one chord. */
export type MacOSKeyMapping =
  | { readonly kind: 'key'; readonly keyCode: number; readonly flags: number }
  | { readonly kind: 'media'; readonly name: string }

/** Translate one parsed chord into the arguments understood by the macOS bridge. */
export function macosKeyMapping(chord: ParsedChord): MacOSKeyMapping {
  if (chord.code in MEDIA_CODES) {
    if (chord.ctrl || chord.alt || chord.shift || chord.meta) {
      throw new Error(`macOS media keys do not take modifiers: ${chord.code}`)
    }
    return { kind: 'media', name: MEDIA_CODES[chord.code]! }
  }
  const keyCode = MACOS_KEY_CODES[chord.code]
  if (keyCode === undefined) throw new Error(`the macOS injector does not support ${chord.code}`)
  let flags = 0
  if (chord.shift) flags |= MODIFIER_FLAGS.shift
  if (chord.ctrl) flags |= MODIFIER_FLAGS.ctrl
  if (chord.alt) flags |= MODIFIER_FLAGS.alt
  if (chord.meta) flags |= MODIFIER_FLAGS.meta
  return { kind: 'key', keyCode, flags }
}

/** Locate the InputMethodKit executable used as the bridge. */
export function macosHelperPath(environment: NodeJS.ProcessEnv = process.env): string | null {
  for (const key of ['DSH_SPEECH_IME_MACOS_HELPER', 'DSH_SPEECH_IME_RECORDER'] as const) {
    const value = environment[key]?.trim()
    if (value !== undefined && value.length > 0 && existsSync(value)) return value
  }
  return null
}

interface BridgeResult {
  readonly stdout: string
  readonly stderr: string
  readonly code: number | null
}

async function runBridge(binary: string, args: readonly string[], environment: NodeJS.ProcessEnv): Promise<BridgeResult> {
  return await new Promise<BridgeResult>((resolve, reject) => {
    const child = spawn(binary, args, {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: environment,
    })
    let stdout = ''
    let stderr = ''
    child.stdout?.setEncoding('utf8')
    child.stderr?.setEncoding('utf8')
    child.stdout?.on('data', (chunk: string) => { stdout += chunk })
    child.stderr?.on('data', (chunk: string) => { stderr += chunk })
    const timer = setTimeout(() => {
      try { child.kill() } catch { /* already gone */ }
      reject(new Error('the macOS action bridge timed out'))
    }, 5_000)
    child.once('error', error => {
      clearTimeout(timer)
      reject(error)
    })
    child.once('exit', code => {
      clearTimeout(timer)
      resolve({ stdout, stderr, code })
    })
  })
}

class MacOSKeyInjector implements KeyboardPlatform {
  constructor(private readonly environment: NodeJS.ProcessEnv) {}

  private helper(): string {
    const helper = macosHelperPath(this.environment)
    if (helper === null) {
      throw new Error('the macOS action bridge is unavailable (launch through the DSH Speech IME app)')
    }
    return helper
  }

  async inject(chord: ParsedChord): Promise<void> {
    const helper = this.helper()
    const mapping = macosKeyMapping(chord)
    const args = mapping.kind === 'key'
      ? ['--inject-key', String(mapping.keyCode), String(mapping.flags)]
      : ['--inject-media', mapping.name]
    const result = await runBridge(helper, args, this.environment)
    if (result.code !== 0 || !result.stdout.includes('"done"')) {
      throw new Error(`the macOS action bridge failed (${String(result.code)}): ${result.stderr.trim() || result.stdout.trim()}`)
    }
  }

  async access(): Promise<AccessState> {
    const helper = macosHelperPath(this.environment)
    if (helper === null) {
      return needs('the macOS action bridge is unavailable; launch through the DSH Speech IME app', [
        { label: 'Open the InputMethodKit app from the app bundle built by ime/build-macos-package.mjs' },
      ])
    }
    try {
      const result = await runBridge(helper, ['--access'], this.environment)
      if (result.code === 0) {
        const parsed = JSON.parse(result.stdout) as { state?: unknown; detail?: unknown; steps?: unknown }
        if (parsed.state === 'ready') return READY
        if (parsed.state === 'needs') {
          const steps = Array.isArray(parsed.steps)
            ? parsed.steps
              .filter((step): step is { label: string } => typeof step === 'object' && step !== null && typeof (step as { label?: unknown }).label === 'string')
            : [{ label: 'Grant Accessibility to DSH Speech IME in System Settings → Privacy & Security → Accessibility, then restart the input method.' }]
          return needs(typeof parsed.detail === 'string' ? parsed.detail : 'macOS has not granted Accessibility to DSH Speech IME', steps)
        }
        if (parsed.state === 'unsupported') return unsupported('darwin-actions')
      }
      return needs(`the macOS Accessibility check failed${result.stderr.trim().length > 0 ? `: ${result.stderr.trim()}` : ''}`, [
        { label: 'Grant Accessibility to DSH Speech IME in System Settings → Privacy & Security → Accessibility, then restart the input method.' },
      ])
    } catch (error) {
      return needs(`the macOS Accessibility check could not run: ${error instanceof Error ? error.message : String(error)}`, [
        { label: 'Check the InputMethodKit bundle and its Accessibility permission, then try again.' },
      ])
    }
  }

  async dispose(): Promise<void> {
    // Each action is a short-lived process.
  }
}

class MacLauncher implements Launcher {
  async open(target: string): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      const child = spawn('open', [target], { detached: true, stdio: 'ignore' })
      child.once('error', reject)
      child.once('spawn', () => {
        child.unref()
        resolve()
      })
    })
  }
}

/** Build the macOS action backend. */
export function create(environment: NodeJS.ProcessEnv = process.env): PlatformActions {
  return { platform: 'darwin', keyboard: new MacOSKeyInjector(environment), launcher: new MacLauncher() }
}
