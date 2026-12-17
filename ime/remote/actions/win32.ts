/**
 * Windows system actions: SendInput through the native helper and ShellExecute
 * launching through cmd.exe. The helper owns the virtual-key conversion; this
 * file supplies codes derived from the same canonical chord grammar as Linux.
 */
import { spawn } from 'node:child_process'
import { needs, READY, type AccessState } from '../host/platform/backend.ts'
import type { ParsedChord } from './chord.ts'
import type { KeyboardPlatform, Launcher, PlatformActions } from './platform.ts'
import { windowsRemoteHelperPath, windowsRemoteHelperProblem } from '../host/platform/win32/helper.ts'

/** Windows virtual-key codes for the canonical `KeyboardEvent.code` names. */
export const WINDOWS_VK_CODES: Readonly<Record<string, number>> = {
  Escape: 0x1b,
  Digit1: 0x31,
  Digit2: 0x32,
  Digit3: 0x33,
  Digit4: 0x34,
  Digit5: 0x35,
  Digit6: 0x36,
  Digit7: 0x37,
  Digit8: 0x38,
  Digit9: 0x39,
  Digit0: 0x30,
  Minus: 0xbd,
  Equal: 0xbb,
  Backspace: 0x08,
  Tab: 0x09,
  KeyQ: 0x51,
  KeyW: 0x57,
  KeyE: 0x45,
  KeyR: 0x52,
  KeyT: 0x54,
  KeyY: 0x59,
  KeyU: 0x55,
  KeyI: 0x49,
  KeyO: 0x4f,
  KeyP: 0x50,
  BracketLeft: 0xdb,
  BracketRight: 0xdd,
  Enter: 0x0d,
  ControlLeft: 0xa2,
  KeyA: 0x41,
  KeyS: 0x53,
  KeyD: 0x44,
  KeyF: 0x46,
  KeyG: 0x47,
  KeyH: 0x48,
  KeyJ: 0x4a,
  KeyK: 0x4b,
  KeyL: 0x4c,
  Semicolon: 0xba,
  Quote: 0xde,
  Backquote: 0xc0,
  ShiftLeft: 0xa0,
  Backslash: 0xdc,
  KeyZ: 0x5a,
  KeyX: 0x58,
  KeyC: 0x43,
  KeyV: 0x56,
  KeyB: 0x42,
  KeyN: 0x4e,
  KeyM: 0x4d,
  Comma: 0xbc,
  Period: 0xbe,
  Slash: 0xbf,
  ShiftRight: 0xa1,
  AltLeft: 0xa4,
  Space: 0x20,
  CapsLock: 0x14,
  F1: 0x70,
  F2: 0x71,
  F3: 0x72,
  F4: 0x73,
  F5: 0x74,
  F6: 0x75,
  F7: 0x76,
  F8: 0x77,
  F9: 0x78,
  F10: 0x79,
  F11: 0x7a,
  F12: 0x7b,
  Home: 0x24,
  ArrowUp: 0x26,
  PageUp: 0x21,
  ArrowLeft: 0x25,
  ArrowRight: 0x27,
  End: 0x23,
  ArrowDown: 0x28,
  PageDown: 0x22,
  Insert: 0x2d,
  Delete: 0x2e,
  AudioVolumeMute: 0xad,
  AudioVolumeDown: 0xae,
  AudioVolumeUp: 0xaf,
  MediaTrackNext: 0xb0,
  MediaTrackPrevious: 0xb1,
  MediaStop: 0xb2,
  MediaPlayPause: 0xb3,
  Pause: 0x13,
  PrintScreen: 0x2c,
  MetaLeft: 0x5b,
  ContextMenu: 0x5d,
  AltRight: 0xa5,
  ControlRight: 0xa3,
}

const MODIFIER_CODES = {
  ctrl: WINDOWS_VK_CODES.ControlLeft ?? 0xa2,
  alt: WINDOWS_VK_CODES.AltLeft ?? 0xa4,
  shift: WINDOWS_VK_CODES.ShiftLeft ?? 0xa0,
  meta: WINDOWS_VK_CODES.MetaLeft ?? 0x5b,
} as const

/** Translate one chord to the VK codes passed to the helper. */
export function windowsVirtualKeyCodes(chord: ParsedChord): number[] {
  const key = WINDOWS_VK_CODES[chord.code]
  if (key === undefined) throw new Error(`the Windows injector does not support ${chord.code}`)
  const codes: number[] = []
  if (chord.ctrl) codes.push(MODIFIER_CODES.ctrl)
  if (chord.alt) codes.push(MODIFIER_CODES.alt)
  if (chord.shift) codes.push(MODIFIER_CODES.shift)
  if (chord.meta) codes.push(MODIFIER_CODES.meta)
  codes.push(key)
  return codes
}

class WindowsKeyInjector implements KeyboardPlatform {
  async inject(chord: ParsedChord): Promise<void> {
    const helper = windowsRemoteHelperPath()
    if (helper === null) throw new Error(windowsRemoteHelperProblem() ?? 'the Windows remote helper is unavailable')
    const codes = windowsVirtualKeyCodes(chord)
    await new Promise<void>((resolve, reject) => {
      const child = spawn(helper, ['inject', ...codes.map(String)], {
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
      })
      let stdout = ''
      let stderr = ''
      child.stdout?.setEncoding('utf8')
      child.stderr?.setEncoding('utf8')
      child.stdout?.on('data', (chunk: string) => { stdout += chunk })
      child.stderr?.on('data', (chunk: string) => { stderr += chunk })
      const timer = setTimeout(() => {
        try { child.kill() } catch { /* already gone */ }
        reject(new Error('the Windows injector timed out'))
      }, 5_000)
      child.once('error', error => {
        clearTimeout(timer)
        reject(error)
      })
      child.once('exit', code => {
        clearTimeout(timer)
        if (code === 0 && stdout.includes('"done"')) resolve()
        else reject(new Error(`the Windows injector failed (${String(code)}): ${stderr.trim() || stdout.trim()}`))
      })
    })
  }

  async access(): Promise<AccessState> {
    const problem = windowsRemoteHelperProblem()
    if (problem !== null) {
      return needs(problem, [
        { label: 'Build the dsh-speech-ime-remote-helper CMake target on Windows, then check again' },
      ])
    }
    return READY
  }

  async dispose(): Promise<void> {
    // Injection is one short-lived helper process; nothing stays open.
  }
}

class WindowsLauncher implements Launcher {
  async open(target: string): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      const child = spawn('cmd.exe', ['/c', 'start', '', target], {
        detached: true,
        stdio: 'ignore',
        windowsHide: true,
      })
      child.once('error', reject)
      child.once('spawn', () => {
        child.unref()
        resolve()
      })
    })
  }
}

/** Build the Windows action backend. */
export function create(): PlatformActions {
  return { platform: 'win32', keyboard: new WindowsKeyInjector(), launcher: new WindowsLauncher() }
}
