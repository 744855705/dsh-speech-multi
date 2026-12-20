/**
 * Streaming the short key reports out of the unified log.
 *
 * `log stream` is the only way to see a report that was dropped before IOHID. The
 * stream is filtered by predicate so the process sees two sentences and nothing
 * else, then each line goes through the parser and the attributor in
 * `log-recovery.ts`. What comes out is the same `Uint8Array` a native transport
 * would have produced, so nothing downstream knows which path it took.
 *
 * This only yields anything while the configuration profile is installed: without
 * it the payload is `<private>` and the parser reports that rather than inventing
 * bytes.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import type { KeyTransport } from '../backend.ts'
import { createEndSignal } from '../../core/link/end-signal.ts'
import { LineSplitter } from './protocol.ts'
import { isRemoteKeyReport, LogAttributor, parseLogLine } from './log-recovery.ts'

/**
 * The predicate the log stream is opened with.
 *
 * Only the subsystem, deliberately. `BTLEServer` is not a process on this
 * system — `process` is not even a field in the ndjson output, and the report
 * lines belong to `bluetoothd` under the `BTLEServer` *category*. Worse, the
 * server-side engine silently returns nothing for `category ==` and for
 * `eventMessage BEGINSWITH` on these exact lines, while the same lines arrive
 * when only the subsystem is named. Any narrower predicate therefore loses every
 * report, which is indistinguishable from a remote that sends none.
 *
 * The sentences are picked out in this process instead, by `parseLogLine`, where
 * the match is exact and covered by tests. The cost is parsing a busy subsystem,
 * which is a few hundred lines a second rather than a few dozen.
 */
const PREDICATE = 'subsystem == "com.apple.bluetooth"'

/**
 * The command that streams the log, overridable for tests.
 *
 * `log stream` refuses to run inside a sandbox, so the lifecycle this module owns —
 * a guard that outlives nothing, a child that is killed on close, a listener that
 * is removed rather than accumulated — cannot be checked against the real one
 * here. A stand-in command that speaks the same ndjson is what makes those
 * properties testable; the shipped build never sets the override.
 */
const LOG_COMMAND = process.env.G9N9N_LOG_COMMAND ?? 'log'

/**
 * A program that runs the stand-in command, for tests.
 *
 * Same reason as `helper-process.ts`: the stand-in is a script, and a script cannot be
 * executed by shebang on Windows, so without this the suite failed there before it
 * reached any of the properties it checks. The shipped build never sets it.
 */
const LOG_PREFIX = process.env.G9N9N_LOG_PREFIX

/**
 * What to spawn for the log stream.
 * @param args - the `log stream` arguments.
 * @returns the command and its arguments, with the test prefix applied when one is set.
 */
function invocation(args: readonly string[]): { command: string; argv: string[] } {
  if (LOG_PREFIX === undefined) return { command: LOG_COMMAND, argv: [...args] }
  return { command: LOG_PREFIX, argv: [LOG_COMMAND, ...args] }
}

/**
 * Open the log-recovery key stream.
 *
 * The returned session reports its own end: the stream is a child process, so it
 * can stop for reasons that have nothing to do with the remote.
 * @param address - the Bluetooth address the profile chose, for the diagnostics.
 * @param peripheralId - the CoreBluetooth UUID of the selected remote.
 * @param handlers - receives each recovered report.
 * @returns the open session.
 */
export async function openLogKeys(
  address: string,
  peripheralId: string,
  handlers: { onReport: (data: Uint8Array) => void },
): Promise<KeyTransport> {
  const wantedPeripheral = peripheralId.trim().toUpperCase()
  if (wantedPeripheral === '') {
    throw new Error(
      `cannot read keys from the log for ${address}: no CoreBluetooth peripheral identity`,
    )
  }
  const run = invocation([
    'stream',
    '--style',
    'ndjson',
    '--level',
    'debug',
    '--predicate',
    PREDICATE,
  ])
  const child: ChildProcess = spawn(run.command, run.argv, { stdio: ['ignore', 'pipe', 'pipe'] })

  const attributor = new LogAttributor()
  const signal = createEndSignal()
  let closed = false
  let overflowReported = false

  // A stream must not outlive the process that opened it. The plugin stops it on
  // unload, but a crash, an unhandled rejection or a supervisor kill would
  // otherwise leave `log stream` running: it holds the unified-log subscription,
  // and the next start then has two of them consuming the same sentences, so
  // every key report arrives twice. `helper-process.ts` has had this guard for
  // the same reason; this path did not.
  const guard = (): void => {
    try {
      child.kill()
    } catch {
      /* already gone */
    }
  }
  process.once('exit', guard)
  /** Detach the guard; called wherever the stream is known to be over. */
  const release = (): void => {
    process.removeListener('exit', guard)
  }

  // The busy subsystem can print anything, including a line with no newline in
  // sight. The splitter bounds what it carries; the helper's stdout uses the same
  // rule, so a bug in it surfaces in whichever stream is tested first.
  const splitter = new LineSplitter()
  child.stdout?.setEncoding('utf8')
  child.stdout?.on('data', (chunk: string) => {
    const lines = splitter.push(chunk)
    if (splitter.overflow && !overflowReported) {
      overflowReported = true
      console.warn(
        '[g9n9n-remote] the Bluetooth log produced a line past the limit; it was dropped',
      )
    }
    for (const line of lines) {
      if (closed || line.trim() === '') continue
      const parsed = parseLogLine(line)
      if (parsed === null) continue
      const attributed = attributor.accept(parsed)
      // Only the selected remote's notifications may become key reports: the
      // log carries every connected remote's traffic, and a report attributed
      // to another peripheral (or with no unambiguous owner) must be dropped.
      if (
        attributed === null ||
        attributed.peripheral.toUpperCase() !== wantedPeripheral ||
        !isRemoteKeyReport(attributed.reportId, attributed.bytes)
      )
        continue
      // The id is prepended so the bytes look like every other transport's: hidraw
      // hands over the raw report including its id, and the decoder relies on that to
      // tell the two encodings apart. A two-byte body alone is ambiguous — report 1
      // with two index bytes and report 2 with one usage are both two bytes — so
      // passing the payload only would decode one batch as the other.
      const raw = new Uint8Array(attributed.bytes.length + 1)
      raw[0] = attributed.reportId
      raw.set(attributed.bytes, 1)
      handlers.onReport(raw)
    }
  })

  // A stream that dies has to be an end the host can act on, not a silent stop.
  // The guard goes with it: the process it was protecting is already gone, and a
  // listener left behind would accumulate one per reconnect attempt.
  const finishOnce = (): void => {
    release()
    signal.end()
  }
  child.on('exit', finishOnce)
  child.on('error', finishOnce)

  return {
    path: `log:${address}`,
    ended: signal.ended,
    close(): void {
      closed = true
      try {
        child.kill()
      } catch {
        /* already gone */
      }
      finishOnce()
    },
  }
}
