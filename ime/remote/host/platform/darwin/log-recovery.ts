/**
 * Reading the short key reports macOS drops, out of the unified log.
 *
 * Some G9N9N batches (HID 0x011B, DIS A0) send button reports that are shorter
 * than their own HID descriptor declares. `BTLEServer` checks the declared length,
 * decides the report is malformed, and never hands it to IOHID — so the public
 * input APIs see nothing at all. The bytes are still logged before that check,
 * which is what this module reads.
 *
 * That log is redacted by default (`<private>`). Seeing it requires installing the
 * configuration profile this plugin ships, which enables private data for the
 * `com.apple.bluetooth` subsystem only. Nothing here installs anything: the
 * settings page offers the file and the user decides.
 *
 * The protocol facts below (the two log sentences, the field layout, the 100 ms
 * correlation window) were established by studying the G9N9N compatibility notes
 * and the remote-buddy reference implementation. No code is copied from it — that
 * project is GPL-3.0 and this one is Apache-2.0 — only the wire facts, which are
 * properties of the device.
 */

/**
 * The sentence logged when the system hands a notification to BTLEServer.
 *
 * Two forms exist on this system and both mean the same thing: the `Server.App`
 * form quotes the device and names the session, and the `Server.GATT` form names
 * the device bare. Matching only the first would drop half the dispatches on
 * macOS 15, and a dispatch is what attributes a report to a remote.
 */
const DISPATCH =
  /^Dispatching (?:GATT )?(?:indication|notification) for device "?([0-9A-Fa-f-]{36})"?/

/** The sentence `BTLEServer` logs for the report it is about to reject. */
const REPORT = /^Updated input report for ID #(\d+): \{length = (\d+), bytes = 0x([0-9a-fA-F]+)\}$/

/** The same sentence once the profile is missing: the payload stays redacted. */
const REDACTED = /^Updated input report for ID #(\d+): <private>$/

/**
 * How far apart the two sentences may be and still describe one report.
 *
 * Observed gaps in the reference measurements reach ~46 ms. A tight window is the
 * point: two remotes active at once must not have their reports mixed up, and a
 * report that arrives without a nearby dispatch is unusable.
 */
export const ATTRIBUTION_WINDOW_MS = 100

/** One log sentence this module understands. */
export type LogLine =
  | { readonly kind: 'dispatch'; readonly peripheral: string; readonly at: number }
  | {
      readonly kind: 'report'
      readonly reportId: number
      readonly bytes: Uint8Array
      readonly at: number
    }
  | { readonly kind: 'redacted'; readonly reportId: number; readonly at: number }

/**
 * Read one `log stream --style ndjson` line.
 *
 * Only `com.apple.bluetooth` is considered; everything else in the stream is
 * somebody else's noise. A line that does not match either sentence is ignored
 * rather than reported, because a busy system log is mostly unrelated lines.
 * @param ndjson - one line of the stream.
 * @returns the sentence, or null when it is not one of the two.
 */
export function parseLogLine(ndjson: string): LogLine | null {
  let record: { subsystem?: unknown; eventMessage?: unknown; timestamp?: unknown }
  try {
    record = JSON.parse(ndjson) as typeof record
  } catch {
    return null
  }
  if (record.subsystem !== 'com.apple.bluetooth') return null
  if (typeof record.eventMessage !== 'string') return null
  const at = typeof record.timestamp === 'string' ? Date.parse(record.timestamp) : Number.NaN
  if (Number.isNaN(at)) return null

  const message = record.eventMessage
  const dispatch = DISPATCH.exec(message)
  if (dispatch !== null)
    return { kind: 'dispatch', peripheral: (dispatch[1] as string).toUpperCase(), at }

  const redacted = REDACTED.exec(message)
  if (redacted !== null) return { kind: 'redacted', reportId: Number(redacted[1]), at }

  const report = REPORT.exec(message)
  if (report === null) return null
  const length = Number(report[2])
  const hex = report[3] as string
  // Foundation abbreviates long payloads; a hex string that is not exactly the
  // reported length is a truncation, and a truncated report decodes to nothing.
  if (length <= 0 || length > 16 || hex.length !== length * 2) return null
  const bytes = new Uint8Array(length)
  for (let index = 0; index < length; index += 1) {
    const byte = Number.parseInt(hex.slice(index * 2, index * 2 + 2), 16)
    if (Number.isNaN(byte)) return null
    bytes[index] = byte
  }
  return { kind: 'report', reportId: Number(report[1]), bytes, at }
}

/**
 * Whether a report is the shape this remote sends for an ordinary key.
 *
 * Two encodings exist across the batches: report 1 carries a 1-2 byte index into
 * a usage table, and report 2 carries a little-endian 16-bit consumer usage. A
 * report of any other shape belongs to some other device that happened to be in
 * the log window, so it is refused rather than decoded into a wrong key.
 * @param reportId - the HID report id.
 * @param bytes - the report body, without the id.
 * @returns whether the shared decoder should be handed these bytes.
 */
export function isRemoteKeyReport(reportId: number, bytes: Uint8Array): boolean {
  if (reportId === 1) return bytes.length === 1 || bytes.length === 2
  if (reportId === 2) return bytes.length === 2
  return false
}

/**
 * Pair report sentences with the dispatch that identifies their remote.
 *
 * Attribution is what makes the log usable at all: the report sentence carries no
 * device identity, only the id and the bytes. A report is accepted only when
 * exactly one remote dispatched within the window just before it — an interleaved
 * dispatch from a second remote makes the pair ambiguous, and a guess there would
 * drive the wrong device.
 */
export class LogAttributor {
  private pending: Array<{ peripheral: string; at: number }> = []

  /**
   * Feed one sentence.
   * @param line - a parsed log sentence.
   * @returns the report and its remote, when the pairing is unambiguous.
   */
  accept(line: LogLine): { peripheral: string; reportId: number; bytes: Uint8Array } | null {
    if (line.kind === 'dispatch') {
      // A backlog of stale dispatches would attribute a later report to the wrong
      // remote, so the queue is trimmed to the window on every arrival.
      this.pending = this.pending.filter(entry => line.at - entry.at <= ATTRIBUTION_WINDOW_MS)
      this.pending.push({ peripheral: line.peripheral, at: line.at })
      return null
    }
    if (line.kind !== 'report') return null
    const fresh = this.pending.filter(
      entry => line.at - entry.at >= 0 && line.at - entry.at <= ATTRIBUTION_WINDOW_MS,
    )
    const remotes = new Set(fresh.map(entry => entry.peripheral))
    // Zero candidates: the report has no owner. More than one: it has several,
    // and picking one would be a guess dressed up as an answer.
    if (remotes.size !== 1) return null
    const [peripheral] = [...remotes]
    return { peripheral: peripheral as string, reportId: line.reportId, bytes: line.bytes }
  }

  /** Forget pending dispatches; used when the stream is restarted. */
  reset(): void {
    this.pending = []
  }
}
