/**
 * Windows backend for the G9N9N remote.
 *
 * A small C++/WinRT helper owns Bluetooth GATT (ATVV voice), HID raw reports and
 * SendInput. Node owns the framing and the protocol, as it does for the Linux
 * Python and macOS Swift helpers. This file is compiled on every lint/typecheck
 * host; the helper itself is compiled and tested on Windows.
 */
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
import { normalizeAddress } from '../../core/address.ts'
import { startChildTransport } from '../../core/link/child-transport.ts'
import { needs, type AccessState, type Backend, type KeyTransport, type Remote, type RemoteFrameSource, type VoiceTransport } from '../backend.ts'
import { windowsRemoteHelperPath, windowsRemoteHelperProblem } from './helper.ts'

const execFileAsync = promisify(execFile)

async function runHelperJson<T>(helper: string, args: readonly string[], environment: NodeJS.ProcessEnv): Promise<T> {
  const { stdout } = await execFileAsync(helper, [...args], {
    encoding: 'utf8',
    timeout: 10_000,
    windowsHide: true,
    env: environment,
  })
  return JSON.parse(stdout.trim()) as T
}

function accessNeeds(environment: NodeJS.ProcessEnv): AccessState {
  const problem = windowsRemoteHelperProblem(environment)
  return needs(problem ?? 'the Windows remote helper is unavailable', [
    { label: 'Build the dsh-speech-ime-remote-helper CMake target on Windows, then check again' },
  ])
}

function helperFor(environment: NodeJS.ProcessEnv): string {
  const helper = windowsRemoteHelperPath(environment)
  if (helper === null) throw new Error(windowsRemoteHelperProblem(environment) ?? 'the Windows remote helper is unavailable')
  return helper
}

async function listRemotes(environment: NodeJS.ProcessEnv): Promise<Remote[]> {
  const helper = windowsRemoteHelperPath(environment)
  if (helper === null) return []
  try {
    const value = await runHelperJson<Remote[]>(helper, ['list'], environment)
    return Array.isArray(value) ? value : []
  } catch {
    return []
  }
}

async function probeAccess(environment: NodeJS.ProcessEnv, address?: string | null): Promise<AccessState> {
  const helper = windowsRemoteHelperPath(environment)
  if (helper === null) return accessNeeds(environment)
  try {
    const value = await runHelperJson<AccessState>(
      helper,
      address === undefined || address === null ? ['access'] : ['access', address],
      environment,
    )
    if (typeof value.state !== 'string') return { state: 'unknown', detail: 'the Windows helper returned no access state' }
    return value
  } catch (error) {
    return { state: 'unknown', detail: error instanceof Error ? error.message : String(error) }
  }
}

async function openVoice(
  environment: NodeJS.ProcessEnv,
  address: string,
  handlers: { onFrame: (data: Uint8Array, source?: RemoteFrameSource) => void },
): Promise<VoiceTransport> {
  const helper = helperFor(environment)
  const child = await startChildTransport({
    command: helper,
    args: ['voice', address],
    label: 'the Windows remote helper',
    readyTimeoutMs: 20_000,
    quitCommand: 'quit',
    onMessage: message => {
      if (message.event !== 'frame' || typeof message.data !== 'string') return
      try {
        handlers.onFrame(new Uint8Array(Buffer.from(message.data, 'hex')), { address, channel: 'win32-helper' })
      } catch {
        // A malformed helper line must not bring down the IME process.
      }
    },
  })
  return {
    write(data: Uint8Array): boolean {
      return child.send(`write ${Buffer.from(data).toString('hex')}`)
    },
    ended: child.ended,
    close(): void {
      child.stop()
    },
  }
}

async function openKeys(
  environment: NodeJS.ProcessEnv,
  address: string,
  handlers: {
    onReport: (data: Uint8Array, source?: RemoteFrameSource) => void
    onPath?: (path: 'hid' | 'log') => void
    onSilent?: (reason: string) => void
  },
): Promise<KeyTransport> {
  const helper = helperFor(environment)
  const child = await startChildTransport({
    command: helper,
    args: ['keys', address],
    label: 'the Windows remote helper',
    readyTimeoutMs: 15_000,
    quitCommand: 'quit',
    onMessage: message => {
      if (message.event !== 'report' || typeof message.data !== 'string') return
      try {
        handlers.onReport(new Uint8Array(Buffer.from(message.data, 'hex')), { address, channel: 'win32-helper' })
      } catch {
        // A malformed helper line must not bring down the IME process.
      }
    },
  })
  handlers.onPath?.('hid')
  return {
    path: helper,
    ended: child.ended,
    close(): void {
      child.stop()
    },
  }
}

/**
 * Build the Windows backend. The helper is resolved on each call so replacing
 * the build under a running IME does not require a new Node process.
 */
export async function create(platform: string): Promise<Backend> {
  const environment = process.env
  return {
    platform,
    openVoice: (address, handlers) => openVoice(environment, address, handlers),
    openKeys: (address, handlers) => openKeys(environment, address, handlers),
    access: address => probeAccess(environment, address),
    list: () => listRemotes(environment),
    choose: chosen => normalizeAddress(chosen),
  }
}
