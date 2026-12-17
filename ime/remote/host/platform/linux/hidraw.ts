/**
 * Reading the remote's raw HID reports.
 *
 * The kernel parses this remote's descriptor and gets nothing usable out of it:
 * the firmware declares a sixteen-bit index into a usage list and then sends a
 * plain usage, so the consumer collection maps to no key codes at all. hidraw is
 * the way around that — it hands over each report exactly as it arrived, which is
 * what this plugin's decoder expects.
 *
 * The device is chosen by address, not by model. Every unit of this remote
 * reports the same ids, so matching on those would attach the keys of whichever
 * unit the kernel listed first to whichever unit the microphone belongs to.
 *
 * The device is opened non-blocking and polled, not streamed. A character device
 * with nothing to say makes a blocking read sit inside libuv's thread pool until
 * a key is pressed — one pool thread of four, held for the entire time the remote
 * is idle, and worse: `process.exit()` cannot settle that outstanding read, so
 * the host hung on Ctrl+C with the main thread in `futex_wait` and no signal
 * handler left able to run. Polling costs one `read(2)` every {@link POLL_MS} and
 * holds nothing outside this file.
 */
import { closeSync, constants, openSync, readSync } from 'node:fs'
import type { KeyTransport, RemoteFrameSource } from '../backend.ts'
import { createEndSignal } from '../../core/link/end-signal.ts'
import { unrefInterval } from '../../core/timers.ts'
import { deviceAt, discover, HID_ID } from './devices.ts'

/**
 * Bytes per consumer report, report id included.
 *
 * This firmware sends one little-endian 16-bit usage behind report id 2, so a
 * complete report is `02 <lo> <hi>` with `02 00 00` meaning every key is up.
 */
export const REPORT_BYTES = 3

/**
 * How often the device is asked whether a report arrived.
 *
 * The firmware sends a key report within milliseconds of the press, and a human
 * cannot tell a 16 ms delay from none, so this trades a negligible cost for
 * never holding a thread. Reads are non-blocking, so a quiet device costs one
 * syscall and returns at once.
 */
const POLL_MS = 16

/** Largest chunk one poll takes; the kernel never delivers more than a report. */
const READ_BYTES = 64

/** An open key device being polled. */
export interface KeyWatch extends KeyTransport {
  /** The path it was opened from, for diagnostics. */
  readonly path: string
}

/**
 * Split the bytes that arrived into whole reports.
 *
 * Reads are not framed: the kernel hands over whatever arrived, so cuts only
 * happen on a report boundary. A partial tail is carried to the next read —
 * dropping it would shift every report after the loss.
 * @param pending - the partial report carried from the previous read.
 * @param chunk - the bytes just read.
 * @returns the whole reports, and what is left over.
 */
export function takeReports(
  pending: Buffer,
  chunk: Buffer,
): { pending: Buffer; reports: Buffer[] } {
  const merged = pending.length === 0 ? chunk : Buffer.concat([pending, chunk])
  const whole = Math.floor(merged.length / REPORT_BYTES)
  const reports: Buffer[] = []
  for (let index = 0; index < whole; index += 1) {
    reports.push(merged.subarray(index * REPORT_BYTES, (index + 1) * REPORT_BYTES))
  }
  return { pending: merged.subarray(whole * REPORT_BYTES), reports }
}

/**
 * Open one path non-blocking and report every whole report that arrives.
 *
 * The fd is closed by {@link KeyWatch.close} and by the first read error: a node
 * that went away is the normal end of a sleeping remote, not an exception.
 * @param path - the device node to read.
 * @param onReport - receives each complete report.
 * @returns the running watch.
 */
export function watchDevice(path: string, onReport: (data: Uint8Array) => void): KeyWatch {
  const fd = openSync(path, constants.O_RDONLY | constants.O_NONBLOCK)
  const signal = createEndSignal()
  const buffer = Buffer.alloc(READ_BYTES)
  let pending = Buffer.alloc(0)
  let closed = false

  const finish = (): void => {
    if (closed) return
    closed = true
    clearInterval(timer)
    try {
      closeSync(fd)
    } catch {
      // The node is already gone, which is the same end state.
    }
    signal.end()
  }

  const timer = unrefInterval(() => {
    let read = 0
    try {
      read = readSync(fd, buffer, 0, READ_BYTES, null)
    } catch (error) {
      const code = (error as { code?: unknown }).code
      // This is what "nothing has happened yet" looks like on a non-blocking
      // character device; anything else is the device going away.
      if (code === 'EAGAIN' || code === 'EWOULDBLOCK' || code === 'EINTR') return
      finish()
      return
    }
    if (read <= 0) {
      // A closed node reads as end of file.
      finish()
      return
    }
    const split = takeReports(pending, buffer.subarray(0, read))
    pending = Buffer.from(split.pending)
    for (const report of split.reports) onReport(Uint8Array.from(report))
  }, POLL_MS)

  return { path, ended: signal.ended, close: finish }
}

/**
 * Open one remote's key device.
 *
 * The returned session reports its own end, because a sleeping remote closing
 * the node is the normal case rather than an error: a host that could not hear
 * that would sit on a dead handle until it was restarted.
 * @param address - the Bluetooth address of the chosen remote.
 * @param handlers - receives each report.
 * @returns the open session.
 * @throws when that remote is not connected or not readable.
 */
export async function openReports(
  address: string,
  handlers: { onReport: (data: Uint8Array, source?: RemoteFrameSource) => void },
): Promise<KeyTransport> {
  const device = deviceAt(address)
  if (device === null) {
    // "Not connected" hides two different problems: no hidraw node at all, or
    // nodes whose address does not match the configured one. Saying which one
    // it is turns the next report into a diagnosis.
    const seen = discover().map(item => item.address)
    throw new Error(
      seen.length === 0
        ? `the remote ${address} has no hidraw node: no device with HID_ID ${HID_ID} is present`
        : `the remote ${address} has no hidraw node; connected: ${seen.join(', ')}`,
    )
  }
  return watchDevice(device.path, data => handlers.onReport(data, { address, channel: device.path }))
}
