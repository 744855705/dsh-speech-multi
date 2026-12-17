/**
 * A child process that speaks this plugin's line protocol, and the lifecycle
 * every one of them shares.
 *
 * Both platforms run a helper as a subprocess: macOS the Swift one, Linux the
 * Python one. The spawn, the ready handshake, the deadline, the last stderr line,
 * the exit guard and the polite-then-forceful stop are the same on both, and two
 * hand-written copies is one copy that will drift.
 *
 * The semantics are the macOS ones, because that copy was the correct one:
 *
 * - `error` before `ready` is why the link cannot open at all;
 * - `error` after `ready` is the link ending, so the caller reconnects rather
 *   than treating a sleeping remote as a broken helper;
 * - `ended` means the conversation finished but the process is still healthy;
 * - the process only resolving `ended` itself means it is gone for good.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import { parseChunk, type HelperMessage } from './line-protocol.ts'
import { unrefTimeout } from '../timers.ts'

export type { HelperMessage } from './line-protocol.ts'

/** How long the polite stop request may take before the signal. */
const STOP_TIMEOUT_MS = 250

/** One running child. */
export interface ChildTransport {
  /**
   * Send one command line.
   * @returns whether it was written; false once the process is gone.
   */
  readonly send: (command: string) => boolean
  /** Ask the child to finish, then force it if it does not. Safe to call twice. */
  readonly stop: () => void
  /** Resolves when the child is gone, for any reason. */
  readonly ended: Promise<void>
}

/** What the caller supplies. */
export interface ChildTransportOptions {
  /** Program to run. */
  readonly command: string
  /** Its arguments. */
  readonly args: readonly string[]
  /** How the process is named in error messages, e.g. "the macOS helper". */
  readonly label: string
  /** How long it may take to report ready. */
  readonly readyTimeoutMs: number
  /** Every message after ready, and the link-level ones. */
  readonly onMessage?: (message: HelperMessage) => void
  /** Called once if the child is gone after it had become ready. */
  readonly onEnd?: () => void
  /** What to write to ask it to finish; without one it is killed. */
  readonly quitCommand?: string
}

/**
 * Start a helper and wait until it says it is ready.
 *
 * A helper that starts but never becomes ready would leave the caller — and with
 * it the whole session — pending forever, with no log line to explain why. The
 * deadline turns that silence into an ordinary failure the caller retries.
 * @param options - what to run and what to do with its output.
 * @returns the running child, once it is ready.
 */
export async function startChildTransport(options: ChildTransportOptions): Promise<ChildTransport> {
  const { command, args, label, readyTimeoutMs, onMessage, onEnd, quitCommand } = options
  const child: ChildProcess = spawn(command, [...args], { stdio: ['pipe', 'pipe', 'pipe'] })
  let stopped = false
  let settled = false
  let finished = false
  let buffer = ''

  let announceEnd: () => void = () => {}
  const ended = new Promise<void>(resolve => {
    announceEnd = resolve
  })

  // A child must not outlive the process that owns it: the caller stops it on
  // unload and on every reconnect, but a crash or a supervisor kill would
  // otherwise leave it holding the remote's link open.
  const guard = (): void => {
    try {
      child.kill()
    } catch {
      /* already gone */
    }
  }
  process.once('exit', guard)

  /** Report the end exactly once, whichever path noticed it. */
  const finish = (): void => {
    if (finished) return
    finished = true
    // The listener is removed rather than left behind: a link that reconnects
    // every few seconds would otherwise add one per attempt.
    process.removeListener('exit', guard)
    announceEnd()
    if (settled) onEnd?.()
  }

  // Registered once, not per stop: `stop` is reachable from the caller, from the
  // error path and from the process guard, so a per-call listener accumulated one
  // per attempt.
  let backstop: ReturnType<typeof setTimeout> | null = null
  child.on('exit', () => {
    if (backstop !== null) clearTimeout(backstop)
  })

  const stop = (): void => {
    stopped = true
    if (child.exitCode !== null || child.killed) return
    // The polite request first, so the child can release the device or the
    // Bluetooth link; the signal is only the backstop for one that does not
    // answer.
    if (quitCommand !== undefined) {
      try {
        child.stdin!.write(`${quitCommand}\n`)
      } catch {
        /* already gone */
      }
    }
    if (backstop === null) {
      backstop = unrefTimeout(() => {
        try {
          child.kill()
        } catch {
          /* gone */
        }
      }, STOP_TIMEOUT_MS)
    }
  }

  const transport: ChildTransport = {
    send(cmd: string): boolean {
      if (stopped || finished || !child.stdin!.writable) return false
      try {
        child.stdin!.write(`${cmd}\n`)
        return true
      } catch {
        return false
      }
    },
    stop,
    ended,
  }

  return await new Promise<ChildTransport>((resolve, reject) => {
    const deadline = unrefTimeout(() => {
      settle(new Error(`${label} did not become ready within ${readyTimeoutMs}ms`))
    }, readyTimeoutMs)

    const settle = (error: Error): void => {
      if (settled) return
      settled = true
      clearTimeout(deadline)
      child.kill()
      // The rejection comes first on purpose. `finish()` runs the caller's
      // onEnd, and an onEnd that throws would skip everything after it — leaving
      // this promise pending forever and the caller waiting on an answer that can
      // never arrive.
      reject(error)
      finish()
    }

    // A write that fails after the child is gone surfaces as an 'error' event on
    // the stream, not as a throw from write(). Unhandled it takes the whole host
    // down, which is a catastrophic outcome for a link that only went to sleep.
    child.stdin!.on('error', () => {
      /* the exit handler reports the end */
    })

    let overflowReported = false
    child.stdout!.setEncoding('utf8')
    child.stdout!.on('data', (chunk: string) => {
      const parsed = parseChunk(buffer + chunk)
      buffer = parsed.rest
      // A line past the limit is dropped by the parser, and saying so once keeps
      // every stream consistent: silence here would look like a child that simply
      // stopped talking.
      if (parsed.overflowed && !overflowReported) {
        overflowReported = true
        console.warn(`[g9n9n-remote] ${label} produced a line past the limit; it was dropped`)
      }
      for (const message of parsed.messages) {
        if (message.event === 'ready') {
          // The first ready resolves the start; every later one is a recovery the
          // caller has to hear about. The remote sleeps and the helper reconnects
          // by itself, and a caller that never learned the link came back would
          // keep reporting the microphone as gone.
          if (!settled) {
            settled = true
            clearTimeout(deadline)
            resolve(transport)
            continue
          }
          onMessage?.(message)
          continue
        }
        if (message.event === 'error') {
          // Before ready, an error is why the link cannot open at all.
          if (!settled) {
            settle(new Error(message.reason ?? `${label} failed`))
            continue
          }
          // After it, a failure means this child cannot continue: report it and
          // let the caller reconnect with a fresh process.
          onMessage?.(message)
          finish()
          stop()
          continue
        }
        if (message.event === 'ended') {
          // The conversation finished but the child is still healthy. Killing it
          // here is what turned a sleeping remote into a dead microphone.
          if (!settled) {
            settle(new Error(message.reason ?? `${label} stopped`))
            continue
          }
          onMessage?.(message)
          continue
        }
        // `log` and anything else are notes about a recoverable step.
        onMessage?.(message)
      }
    })

    let lastStderr = ''
    child.stderr!.setEncoding('utf8')
    child.stderr!.on('data', (text: string) => {
      // The last line, not the first: a child that warns and then fails should
      // report the failure.
      const lines = text
        .trim()
        .split('\n')
        .filter(line => line !== '')
      const line = lines[lines.length - 1]
      if (line !== undefined) lastStderr = line
    })

    child.on('error', error => {
      const detail = error instanceof Error ? error.message : String(error)
      settle(new Error(`${label} could not start: ${detail}`))
    })
    child.on('exit', () => {
      if (!settled) {
        settle(new Error(lastStderr === '' ? `${label} exited` : lastStderr))
        return
      }
      // Ready, then gone: a killed child or a dropped link. Either way the stream
      // the caller believes it has is over.
      finish()
    })
  })
}
