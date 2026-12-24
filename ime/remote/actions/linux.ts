/**
 * Linux system actions for the remote control: uinput keyboard injection and
 * xdg-open launching.
 *
 * uinput is a small native interface that Node cannot call directly, so a
 * long-lived Python helper owns the virtual keyboard and accepts one JSON line
 * per chord. Python is already a runtime dependency of the BlueZ transport.
 */
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import { accessSync, constants } from 'node:fs'
import { join } from 'node:path'
import { needs, READY, type AccessState } from '../host/platform/backend.ts'
import { parseChord, type ParsedChord } from './chord.ts'
import type { KeyboardPlatform, Launcher, PlatformActions } from './platform.ts'

/** The mounted uinput device; the udev rule only grants access, never creates it. */
const UINPUT_DEVICE = '/dev/uinput'

/** Rule shown in the settings page; this plugin never writes it itself. */
export const UINPUT_UDEV_COMMAND = `sudo tee /etc/udev/rules.d/99-dsh-speech-ime-remote.rules >/dev/null <<'RULE'
SUBSYSTEM=="misc", KERNEL=="uinput", TAG+="uaccess"
RULE
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=misc`

/** Linux input-event codes for the canonical `KeyboardEvent.code` names. */
export const LINUX_KEY_CODES: Readonly<Record<string, number>> = {
  Escape: 1,
  Digit1: 2,
  Digit2: 3,
  Digit3: 4,
  Digit4: 5,
  Digit5: 6,
  Digit6: 7,
  Digit7: 8,
  Digit8: 9,
  Digit9: 10,
  Digit0: 11,
  Minus: 12,
  Equal: 13,
  Backspace: 14,
  Tab: 15,
  KeyQ: 16,
  KeyW: 17,
  KeyE: 18,
  KeyR: 19,
  KeyT: 20,
  KeyY: 21,
  KeyU: 22,
  KeyI: 23,
  KeyO: 24,
  KeyP: 25,
  BracketLeft: 26,
  BracketRight: 27,
  Enter: 28,
  ControlLeft: 29,
  KeyA: 30,
  KeyS: 31,
  KeyD: 32,
  KeyF: 33,
  KeyG: 34,
  KeyH: 35,
  KeyJ: 36,
  KeyK: 37,
  KeyL: 38,
  Semicolon: 39,
  Quote: 40,
  Backquote: 41,
  ShiftLeft: 42,
  Backslash: 43,
  KeyZ: 44,
  KeyX: 45,
  KeyC: 46,
  KeyV: 47,
  KeyB: 48,
  KeyN: 49,
  KeyM: 50,
  Comma: 51,
  Period: 52,
  Slash: 53,
  ShiftRight: 54,
  NumpadMultiply: 55,
  AltLeft: 56,
  Space: 57,
  CapsLock: 58,
  F1: 59,
  F2: 60,
  F3: 61,
  F4: 62,
  F5: 63,
  F6: 64,
  F7: 65,
  F8: 66,
  F9: 67,
  F10: 68,
  NumLock: 69,
  ScrollLock: 70,
  Numpad7: 71,
  Numpad8: 72,
  Numpad9: 73,
  NumpadSubtract: 74,
  Numpad4: 75,
  Numpad5: 76,
  Numpad6: 77,
  NumpadAdd: 78,
  Numpad1: 79,
  Numpad2: 80,
  Numpad3: 81,
  Numpad0: 82,
  NumpadDecimal: 83,
  F11: 87,
  F12: 88,
  NumpadEnter: 96,
  ControlRight: 97,
  NumpadDivide: 98,
  PrintScreen: 99,
  AltRight: 100,
  Home: 102,
  ArrowUp: 103,
  PageUp: 104,
  ArrowLeft: 105,
  ArrowRight: 106,
  End: 107,
  ArrowDown: 108,
  PageDown: 109,
  Insert: 110,
  Delete: 111,
  AudioVolumeMute: 113,
  AudioVolumeDown: 114,
  AudioVolumeUp: 115,
  Pause: 119,
  MetaLeft: 125,
  MetaRight: 126,
  ContextMenu: 127,
  MediaTrackNext: 163,
  MediaPlayPause: 164,
  MediaTrackPrevious: 165,
  MediaStop: 166,
  F13: 183,
  F14: 184,
  F15: 185,
  F16: 186,
  F17: 187,
  F18: 188,
  F19: 189,
  F20: 190,
  F21: 191,
  F22: 192,
  F23: 193,
  F24: 194,
}

const MODIFIER_CODES = {
  ctrl: LINUX_KEY_CODES.ControlLeft ?? 29,
  alt: LINUX_KEY_CODES.AltLeft ?? 56,
  shift: LINUX_KEY_CODES.ShiftLeft ?? 42,
  meta: LINUX_KEY_CODES.MetaLeft ?? 125,
} as const

/** Translate one parsed chord to the ordered Linux input codes. */
export function linuxKeyCodes(chord: ParsedChord): number[] {
  const key = LINUX_KEY_CODES[chord.code]
  if (key === undefined) throw new Error(`the Linux uinput backend does not support ${chord.code}`)
  const codes: number[] = []
  if (chord.ctrl) codes.push(MODIFIER_CODES.ctrl)
  if (chord.alt) codes.push(MODIFIER_CODES.alt)
  if (chord.shift) codes.push(MODIFIER_CODES.shift)
  if (chord.meta) codes.push(MODIFIER_CODES.meta)
  codes.push(key)
  return codes
}

const UINPUT_SCRIPT = String.raw`
import sys, os, time, json, struct, fcntl

UI_SET_EVBIT = 0x40045564
UI_SET_KEYBIT = 0x40045565
UI_DEV_SETUP = 0x405c5503
UI_DEV_CREATE = 0x5501
UI_DEV_DESTROY = 0x5502
EV_KEY = 1
EV_SYN = 0
SYN_REPORT = 0

def emit(fd, kind, code, value):
    os.write(fd, struct.pack('llHHi', 0, 0, kind, code, value))

def main():
    try:
        fd = os.open('/dev/uinput', os.O_WRONLY | os.O_NONBLOCK)
    except OSError as error:
        print(json.dumps({'error': 'cannot open /dev/uinput: ' + str(error)}), file=sys.stderr, flush=True)
        sys.exit(1)
    try:
        fcntl.ioctl(fd, UI_SET_EVBIT, EV_KEY)
        for code in range(256):
            fcntl.ioctl(fd, UI_SET_KEYBIT, code)
        setup = struct.pack('80sHHHHI', b'dsh-speech-ime-remote', 0x03, 0x1234, 0x5678, 1, 0)
        fcntl.ioctl(fd, UI_DEV_SETUP, setup)
        fcntl.ioctl(fd, UI_DEV_CREATE)
        time.sleep(0.15)
        print(json.dumps({'ready': True}), flush=True)
        for line in sys.stdin:
            try:
                command = json.loads(line)
                if command.get('shutdown'):
                    break
                codes = [int(code) for code in command.get('codes', [])]
                hold = max(0.0, min(2.0, float(command.get('holdMs', 25)) / 1000.0))
                for code in codes:
                    emit(fd, EV_KEY, code, 1)
                emit(fd, EV_SYN, SYN_REPORT, 0)
                time.sleep(hold)
                for code in reversed(codes):
                    emit(fd, EV_KEY, code, 0)
                emit(fd, EV_SYN, SYN_REPORT, 0)
                print(json.dumps({'done': command.get('id')}), flush=True)
            except Exception as error:
                print(json.dumps({'error': str(error)}), file=sys.stderr, flush=True)
                break
    finally:
        try:
            fcntl.ioctl(fd, UI_DEV_DESTROY, 0)
        except OSError:
            pass
        os.close(fd)

main()
`

interface Pending {
  readonly resolve: () => void
  readonly reject: (error: Error) => void
  readonly timer: NodeJS.Timeout | undefined
}

function onPath(command: string, environment: NodeJS.ProcessEnv): string | undefined {
  const path = environment.PATH ?? environment.Path ?? ''
  for (const directory of path.split(':')) {
    if (directory.length === 0) continue
    const candidate = join(directory, command)
    try {
      accessSync(candidate, constants.X_OK)
      return candidate
    } catch {
      // keep looking
    }
  }
  return undefined
}

/** A long-lived uinput helper process, started only when a key needs injecting. */
export class LinuxKeyInjector implements KeyboardPlatform {
  private child: ChildProcessWithoutNullStreams | undefined
  private ready: Promise<void> | undefined
  private nextId = 1
  private readonly pending = new Map<number, Pending>()
  private readonly python: string

  constructor(private readonly environment: NodeJS.ProcessEnv = process.env) {
    const configured = environment.DSH_SPEECH_IME_PYTHON?.trim()
    this.python = configured !== undefined && configured.length > 0
      ? configured
      : onPath('python3', environment) ?? 'python3'
  }

  async access(): Promise<AccessState> {
    if (this.python === 'python3' && onPath('python3', this.environment) === undefined) {
      return needs('python3 is required for Linux keyboard injection', [
        { label: 'Install Python 3 and make sure python3 is on PATH' },
      ])
    }
    try {
      accessSync(UINPUT_DEVICE, constants.W_OK)
    } catch {
      return needs('this account cannot write to /dev/uinput', [
        { label: 'Install this udev rule (grants only the active login session), then reconnect', command: UINPUT_UDEV_COMMAND },
      ])
    }
    return READY
  }

  async inject(chord: ParsedChord): Promise<void> {
    const codes = linuxKeyCodes(chord)
    await this.ensureChild()
    const id = this.nextId
    this.nextId += 1
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        reject(new Error('the uinput helper did not acknowledge a key injection'))
      }, 5_000)
      timer.unref?.()
      this.pending.set(id, { resolve, reject, timer })
      try {
        this.child?.stdin.write(`${JSON.stringify({ id, codes, holdMs: 25 })}\n`)
      } catch (error) {
        this.pending.delete(id)
        reject(error instanceof Error ? error : new Error(String(error)))
      }
    })
  }

  async dispose(): Promise<void> {
    const child = this.child
    this.child = undefined
    this.ready = undefined
    for (const [id, pending] of this.pending) {
      if (pending.timer !== undefined) clearTimeout(pending.timer)
      pending.reject(new Error('uinput helper stopped'))
      this.pending.delete(id)
    }
    if (child === undefined) return
    try {
      child.stdin.write('{"shutdown":true}\n')
    } catch {
      // already gone
    }
    try {
      child.kill()
    } catch {
      // already gone
    }
  }

  private async ensureChild(): Promise<void> {
    if (this.child !== undefined && this.ready !== undefined) {
      await this.ready
      return
    }
    const child = spawn(this.python, ['-u', '-c', UINPUT_SCRIPT], {
      env: this.environment,
      stdio: ['pipe', 'pipe', 'pipe'],
    })
    this.child = child
    let stderr = ''
    this.ready = new Promise<void>((resolve, reject) => {
      let settled = false
      let buffer = ''
      const fail = (error: Error): void => {
        if (this.child === child) {
          this.child = undefined
          this.ready = undefined
        }
        if (settled) return
        settled = true
        clearTimeout(timer)
        reject(error)
      }
      const timer = setTimeout(() => {
        fail(new Error('the uinput helper did not become ready'))
      }, 5_000)
      timer.unref?.()
      child.once('error', fail)
      child.once('exit', (code) => {
        clearTimeout(timer)
        const detail = stderr.trim() === '' ? '' : `: ${stderr.trim().split('\n').at(-1)}`
        fail(new Error(`the uinput helper exited (${String(code)})${detail}`))
        for (const [id, pending] of this.pending) {
          pending.reject(new Error('the uinput helper exited'))
          this.pending.delete(id)
        }
      })
      child.stderr.setEncoding('utf8')
      child.stderr.on('data', (chunk: string) => {
        stderr += chunk
      })
      child.stdout.setEncoding('utf8')
      child.stdout.on('data', (chunk: string) => {
        buffer += chunk
        for (;;) {
          const newline = buffer.indexOf('\n')
          if (newline < 0) break
          const line = buffer.slice(0, newline).trim()
          buffer = buffer.slice(newline + 1)
          if (line === '') continue
          let message: { ready?: unknown; done?: unknown; error?: unknown }
          try {
            message = JSON.parse(line) as typeof message
          } catch {
            continue
          }
          if (message.ready === true && !settled) {
            settled = true
            clearTimeout(timer)
            resolve()
          } else if (typeof message.done === 'number') {
            const pending = this.pending.get(message.done)
            if (pending !== undefined) {
              if (pending.timer !== undefined) clearTimeout(pending.timer)
              this.pending.delete(message.done)
              pending.resolve()
            }
          } else if (typeof message.error === 'string') {
            fail(new Error(message.error))
          }
        }
      })
    })
    await this.ready
  }
}

class LinuxLauncher implements Launcher {
  async open(target: string): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      const child = spawn('xdg-open', [target], { detached: true, stdio: 'ignore' })
      child.once('error', reject)
      child.once('spawn', () => {
        child.unref()
        resolve()
      })
    })
  }
}

/** Build the Linux action backend. */
export function create(environment: NodeJS.ProcessEnv = process.env): PlatformActions {
  return {
    platform: 'linux',
    keyboard: new LinuxKeyInjector(environment),
    launcher: new LinuxLauncher(),
  }
}

/** Parse one expression to Linux codes, for settings-page validation and tests. */
export function parseLinuxCodes(expression: string): number[] | null {
  const chord = parseChord(expression)
  if (chord === null) return null
  try {
    return linuxKeyCodes(chord)
  } catch {
    return null
  }
}
