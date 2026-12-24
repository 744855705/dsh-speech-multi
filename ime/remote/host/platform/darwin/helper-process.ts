/**
 * The Swift helper, driven over one newline-delimited JSON protocol.
 *
 * Both macOS transports need APIs Node cannot call: CoreBluetooth for the
 * remote's microphone, IOHIDManager for its keys. Rather than two child
 * processes with two protocols, one binary serves both modes and this file owns
 * the conversation — the same split the Linux transport uses with its Python
 * helper, so a reader who knows one knows the other.
 *
 * The helper is compiled from `helper/main.swift` by
 * `node ime/scripts/build-darwin-helper.mjs`.
 * A missing helper is reported as exactly that, not as a remote that went quiet:
 * the two need different fixes.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import { accessSync, constants, existsSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { startChildTransport } from '../../core/link/child-transport.ts'
import { parseChunk, type HelperMessage } from './protocol.ts'

/**
 * The package root.
 *
 * This module is compiled into `dist/`, one level deeper than the source it was
 * written in, so counting `..` segments would point at the wrong place in one of
 * the two layouts. Walking up to the manifest is layout-independent and says what
 * it means.
 * @returns the directory holding package.json.
 */
function packageRoot(): string {
  let directory = dirname(fileURLToPath(import.meta.url))
  for (let depth = 0; depth < 8; depth += 1) {
    if (existsSync(join(directory, 'package.json'))) return directory
    const parent = dirname(directory)
    if (parent === directory) break
    directory = parent
  }
  return directory
}

/** Where the compiled helper sits, relative to the package root. */
const BUILT_HELPER = join(packageRoot(), 'build', 'darwin', 'g9n9n-helper')

function currentHelperPath(): string {
  const override = process.env.G9N9N_HELPER_PATH?.trim()
  return override !== undefined && override.length > 0 ? override : BUILT_HELPER
}

/**
 * What to spawn for one helper run.
 * @param args - the mode and its arguments.
 * @returns the command and its arguments, with the test prefix applied when one is set.
 */
function invocation(args: readonly string[]): { command: string; argv: string[] } {
  const path = currentHelperPath()
  const prefix = process.env.G9N9N_HELPER_PREFIX?.trim()
  if (prefix === undefined || prefix.length === 0) return { command: path, argv: [...args] }
  return { command: prefix, argv: [path, ...args] }
}

/** How long a helper may take to report itself ready. */
const READY_TIMEOUT_MS = 20_000

/** How long an `access` probe may take; it answers immediately when it can. */
const PROBE_TIMEOUT_MS = 5_000

// The message shape lives with the parser that produces it, so a test can check
// the framing without starting a subprocess.
export type { HelperMessage } from './protocol.ts'

/** One running helper. */
export interface HelperProcess {
  /** Send one command line. */
  send(command: string): void
  /** Stop the helper. */
  stop(): void
  /**
   * Resolves when the helper is gone, for any reason.
   *
   * A helper that dies after it became ready used to be invisible: the caller
   * went on writing into a closed pipe while the page showed a live link. The
   * end has to be reportable, not inferred.
   */
  readonly ended: Promise<void>
}

/**
 * The path this module expects the compiled helper at.
 * @returns the absolute path, whether or not it exists.
 */
export function helperPath(): string {
  return currentHelperPath()
}

/**
 * Describe why the helper cannot run, in the user's terms.
 *
 * Existing is not the same as runnable: a copy built for another architecture,
 * or one whose executable bit was lost in a copy, passes an existence check and
 * then fails as "could not start" — which reads as a broken remote. Both are
 * checked here so the message names the real problem.
 * @returns the reason, or null when the helper is present and runnable.
 */
export function helperProblem(): string | null {
  const path = currentHelperPath()
  if (!existsSync(path)) {
    return 'the macOS helper is not built; run node ime/scripts/build-darwin-helper.mjs (needs the Xcode command line tools)'
  }
  try {
    accessSync(path, constants.X_OK)
  } catch {
    return `${path} is not executable; run node ime/scripts/build-darwin-helper.mjs to rebuild it`
  }
  return null
}

/**
 * Ask the helper what the system says about Input Monitoring.
 *
 * The answer is measured rather than assumed: whether keys can be read is a TCC
 * decision only the system can report. The probe also *asks* the system for the
 * grant once, which is what puts this application in the Input Monitoring list
 * in the first place — a settings page that only checked would send the user to
 * a list their app never joined.
 * @returns the state, or `unknown` when the helper could not be asked.
 */
export async function readInputMonitoring(): Promise<
  'granted' | 'denied' | 'undecided' | 'unknown'
> {
  if (helperProblem() !== null) return 'unknown'
  let answer: 'granted' | 'denied' | 'undecided' | 'unknown' = 'unknown'
  const probe = invocation(['access'])
  const child: ChildProcess = spawn(probe.command, probe.argv, { stdio: ['pipe', 'pipe', 'pipe'] })
  await new Promise<void>(resolve => {
    let done = false
    const finish = (): void => {
      if (done) return
      done = true
      clearTimeout(timer)
      resolve()
    }
    // The deadline is cleared on the normal path: leaving it armed would keep a
    // timer alive for every settings-page open, and five seconds of a pending
    // timer per open is a leak the test process would show.
    const timer = setTimeout(finish, PROBE_TIMEOUT_MS)
    let buffer = ''
    child.stdout?.setEncoding('utf8')
    child.stdout?.on('data', (chunk: string) => {
      const parsed = parseChunk(buffer + chunk)
      buffer = parsed.rest
      for (const message of parsed.messages) {
        if (message.inputMonitoring !== undefined) answer = message.inputMonitoring
        finish()
      }
    })
    child.on('error', finish)
    child.on('exit', finish)
  })
  try {
    child.kill()
  } catch {
    /* already gone */
  }
  return answer
}

/**
 * Resolve the CoreBluetooth peripheral UUID for one Bluetooth address.
 *
 * CoreBluetooth identifies a peripheral by a per-host UUID rather than its
 * Bluetooth address. The helper reads both from the same IOHID device, where
 * `DeviceAddress` and `PhysicalDeviceUniqueID` name the same remote, so a
 * missing or ambiguous answer is an error rather than a reason to guess.
 * @param address - canonical Bluetooth address of the selected remote.
 * @returns the upper-case CoreBluetooth peripheral UUID.
 */
export async function resolveRemotePeripheral(address: string): Promise<string> {
  const missing = helperProblem()
  if (missing !== null) throw new Error(missing)
  const probe = invocation(['identity', address])
  const child: ChildProcess = spawn(probe.command, probe.argv, {
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  return await new Promise<string>((resolve, reject) => {
    let done = false
    let buffer = ''
    let lastStderr = ''
    const finish = (error: Error | null, value?: string): void => {
      if (done) return
      done = true
      clearTimeout(timer)
      try {
        child.kill()
      } catch {
        /* already gone */
      }
      if (error !== null) reject(error)
      else resolve(value ?? '')
    }
    const timer = setTimeout(() => {
      finish(new Error('the macOS helper did not answer the identity query in time'))
    }, PROBE_TIMEOUT_MS)
    child.stdout?.setEncoding('utf8')
    child.stdout?.on('data', (chunk: string) => {
      const parsed = parseChunk(buffer + chunk)
      buffer = parsed.rest
      for (const message of parsed.messages) {
        if (message.event === 'identity') {
          const peripheral = typeof message.peripheral === 'string' ? message.peripheral.trim() : ''
          if (peripheral === '') {
            finish(new Error('the macOS helper returned no CoreBluetooth identity'))
            return
          }
          finish(null, peripheral.toUpperCase())
          return
        }
        if (message.event === 'error') {
          finish(
            new Error(message.reason ?? 'the macOS helper could not resolve the remote identity'),
          )
          return
        }
      }
    })
    child.stderr?.setEncoding('utf8')
    child.stderr?.on('data', (text: string) => {
      const lines = text
        .trim()
        .split('\n')
        .filter(line => line !== '')
      const line = lines[lines.length - 1]
      if (line !== undefined) lastStderr = line
    })
    child.on('error', error => {
      finish(
        new Error(
          `the macOS helper could not start: ${error instanceof Error ? error.message : String(error)}`,
        ),
      )
    })
    child.on('exit', code => {
      finish(
        new Error(
          lastStderr === ''
            ? `the macOS helper exited while resolving the remote identity${code === null ? '' : ` (code ${code})`}`
            : lastStderr,
        ),
      )
    })
  })
}

/**
 * Start the helper and wait until it says it is ready.
 *
 * The lifecycle itself lives in `core/link/child-transport.ts`: both platforms run
 * a helper as a subprocess, and the handshake, the deadline, the last stderr line
 * and the exit guard are not macOS-specific. What stays here is which binary to
 * run and what the modes mean.
 * @param mode - which link to own: `voice` or `keys`.
 * @param args - address and, for voice, the CoreBluetooth peripheral UUID.
 * @param onMessage - receives every line after `ready`.
 * @param onEnd - called once if the helper disappears after becoming ready.
 * @returns the running helper.
 */
export async function startHelper(
  mode: 'voice' | 'keys',
  args: readonly string[],
  onMessage: (message: HelperMessage) => void,
  onEnd?: () => void,
): Promise<HelperProcess> {
  const missing = helperProblem()
  if (missing !== null) throw new Error(missing)
  const run = invocation([mode, ...args])
  return await startChildTransport({
    command: run.command,
    args: run.argv,
    label: 'the macOS helper',
    readyTimeoutMs: READY_TIMEOUT_MS,
    onMessage,
    ...(onEnd === undefined ? {} : { onEnd }),
    quitCommand: 'quit',
  })
}
