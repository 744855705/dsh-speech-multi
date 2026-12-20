/**
 * The remote's keys, over every path this machine can use at once.
 *
 * Two paths exist, and which one carries a report is a property of the batch:
 *
 * - Most units deliver ordinary HID reports, so `IOHIDManager` is the direct and
 *   complete answer.
 * - Some units send reports shorter than their own descriptor declares. macOS
 *   rejects those before any input API sees them, and the only place they survive
 *   is the Bluetooth log — which needs the shipped configuration profile to be
 *   readable at all.
 *
 * The log path used to replace the native one after six seconds of silence, on the
 * theory that silence proves the batch is dropped. It does not: silence is what a
 * working remote looks like before somebody presses a key. On a Mac whose log
 * carries nothing (15.x) that teardown left the remote with no key path at all
 * until the host restarted, which is exactly the bug this file now avoids.
 *
 * Both paths are therefore open together whenever the profile is installed. One
 * report arriving twice costs nothing: `KeySource` folds level snapshots, so an
 * unchanged snapshot produces no edge. The caller sees one stream either way.
 */
import type { KeyTransport, RemoteFrameSource } from '../backend.ts'
import { createEndSignal } from '../../core/link/end-signal.ts'
import { normalizeAddress } from '../../core/address.ts'
import { resolveRemotePeripheral, startHelper } from './helper-process.ts'
import { openLogKeys } from './log-keys.ts'
import { isProfileInstalled } from './profile.ts'

/**
 * How long to wait before asking again whether the logging profile appeared.
 *
 * The user installs the profile from the settings page while the plugin is
 * already running, so a single check at start-up would leave the log path off
 * until the next restart.
 */
const PROFILE_RECHECK_MS = 60_000

/** The calls this module cannot answer for itself, so a test can replace them. */
export interface KeyDeps {
  /** Start the native helper. */
  readonly startNative?: typeof startHelper
  /** Open the Bluetooth-log transport. */
  readonly openLog?: typeof openLogKeys
  /** Whether the logging profile is installed. */
  readonly profileInstalled?: typeof isProfileInstalled
  /** Resolve the selected address to its CoreBluetooth peripheral UUID. */
  readonly peripheralOf?: (address: string) => Promise<string>
  /** How long to wait before re-checking the profile; tests shorten it. */
  readonly recheckMs?: number
}

/**
 * Open the remote's key stream.
 *
 * The returned session reports its own end: a remote that sleeps closes the link,
 * and that is the normal case rather than an error.
 * @param address - the Bluetooth address of the chosen remote.
 * @param handlers - receives each raw report, and a note when no path produced one.
 * @param deps - the calls a test replaces, defaulting to the real ones.
 * @returns the open session.
 * @throws when the helper is missing, or Input Monitoring has not been granted.
 */
export async function openKeys(
  address: string,
  handlers: {
    onReport: (data: Uint8Array, source?: RemoteFrameSource) => void
    /** Which path ended up carrying the keys, for the settings page. */
    onPath?: (path: 'hid' | 'log') => void
    /** No path can produce a key on this machine, and why. */
    onSilent?: (reason: string) => void
  },
  deps: KeyDeps = {},
): Promise<KeyTransport> {
  const startNative = deps.startNative ?? startHelper
  const openLog = deps.openLog ?? openLogKeys
  const profileInstalled = deps.profileInstalled ?? isProfileInstalled
  const peripheralOf = deps.peripheralOf ?? resolveRemotePeripheral
  const recheckMs = deps.recheckMs ?? PROFILE_RECHECK_MS
  const wantedAddress = normalizeAddress(address) ?? address.trim().toUpperCase()
  let expectedPeripheral: string
  try {
    expectedPeripheral = (await peripheralOf(address)).trim().toUpperCase()
  } catch (error) {
    throw new Error(
      `cannot resolve the selected remote's CoreBluetooth identity for ${address}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    )
  }
  if (expectedPeripheral === '') {
    throw new Error(`cannot resolve the selected remote's CoreBluetooth identity for ${address}`)
  }

  const signal = createEndSignal()
  let closed = false
  let sawReport = false
  let log: KeyTransport | null = null
  let recheck: ReturnType<typeof setTimeout> | null = null
  let checks = 0

  const deliver = (data: Uint8Array, path: 'hid' | 'log'): void => {
    if (closed) return
    if (!sawReport) {
      sawReport = true
      handlers.onPath?.(path)
    }
    handlers.onReport(data, { address, channel: path })
  }

  /**
   * Open the log path beside the native one, or come back when the profile appears.
   *
   * A log path that never opens must not stop the native one: the two are
   * independent, and on a batch the system accepts the log has nothing to add.
   */
  const openLogPath = async (): Promise<void> => {
    recheck = null
    if (closed || log !== null) return
    if (!(await profileInstalled({ fresh: true }))) {
      checks += 1
      // Only complain once the link has been up long enough for a press to have
      // happened, so a working remote is never told its reports are dropped.
      if (checks > 1 && !sawReport) {
        handlers.onSilent?.(
          'this remote sends reports macOS drops; install the Bluetooth logging profile on the settings page to read its keys',
        )
      }
      recheck = setTimeout(() => {
        void openLogPath()
      }, recheckMs)
      return
    }
    try {
      const transport = await openLog(address, expectedPeripheral, {
        onReport: data => {
          deliver(data, 'log')
        },
      })
      if (closed) {
        transport.close()
        return
      }
      log = transport
      transport.ended.then(() => {
        // The log stream is supplementary: its end says nothing about the link.
        if (log === transport) log = null
      })
    } catch (error) {
      handlers.onSilent?.(error instanceof Error ? error.message : String(error))
      recheck = setTimeout(() => {
        void openLogPath()
      }, recheckMs)
    }
  }

  const native = await startNative(
    'keys',
    [address],
    message => {
      if (message.event !== 'report' || typeof message.data !== 'string') return
      const reportedAddress = normalizeAddress(message.address)
      if (reportedAddress === null || reportedAddress !== wantedAddress) return
      if (typeof message.peripheral !== 'string') return
      if (message.peripheral.trim().toUpperCase() !== expectedPeripheral) return
      if (message.data !== '') {
        deliver(new Uint8Array(Buffer.from(message.data, 'hex')), 'hid')
      }
    },
    () => {
      // The helper owns the link's end: the remote slept or went away.
      if (!closed) signal.end()
    },
  )

  const nativeTransport: KeyTransport = {
    path: address,
    // The helper owns its own end signal; reporting "already ended" here was a
    // landmine, since any caller trusting it would reconnect in a tight loop.
    ended: native.ended,
    close: (): void => {
      native.stop()
    },
  }

  // Opened without waiting: on a batch the system accepts, the log stays quiet
  // and costs only the stream; on a batch macOS drops, it is the only path that
  // carries a key. Either way the native path keeps running.
  void openLogPath()

  return {
    path: address,
    ended: signal.ended,
    close(): void {
      closed = true
      if (recheck !== null) clearTimeout(recheck)
      for (const transport of [log, nativeTransport]) {
        try {
          transport?.close()
        } catch {
          /* already gone */
        }
      }
      signal.end()
    },
  }
}
