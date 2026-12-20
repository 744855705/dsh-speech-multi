/**
 * A newline-delimited JSON protocol, as a pure function over bytes.
 *
 * The framing rules are the part that breaks silently: a chunk that ends mid-line
 * must not lose its tail, two lines in one chunk must both arrive, and a line
 * that is not JSON must be skipped rather than take the stream down with it.
 * Both platforms speak this protocol — macOS through its Swift helper, Linux
 * through its Python driver — so the rules live here, not in either platform.
 */

/** One decoded message, as the helper sends it. */
export interface HelperMessage {
  /**
   * `ended` is a link that finished, `error` is a helper that failed.
   *
   * The two used to be the same event, which meant a remote going to sleep looked
   * like a broken helper and had the host kill a process that was working fine.
   */
  readonly event:
    'ready' | 'frame' | 'report' | 'access' | 'ended' | 'error' | 'log' | 'bound' | 'identity'
  /** Hex payload of a frame or report. */
  readonly data?: string
  /**
   * Which handle a frame arrived on, for the notification dedupe.
   *
   * The rule is per handle, and it lives with the host so it can be tested; the
   * helper has no business dropping frames on its own.
   */
  readonly channel?: string
  /** Bluetooth address of the remote that actually produced a frame, when known. */
  readonly address?: string
  /**
   * CoreBluetooth peripheral UUID the transport is bound to, when known.
   *
   * macOS identifies a peripheral by a per-host UUID rather than its Bluetooth
   * address. The helper reports the UUID it actually bound, and each frame or
   * report carries it, so the host can reject data from any other remote.
   */
  readonly peripheral?: string
  /** HCI connection handle, when a helper binds its GATT link to a trace. */
  readonly handle?: number
  /** Why the helper failed, or why the link ended. */
  readonly reason?: string
  /** Input Monitoring, as the system answers it. */
  readonly inputMonitoring?: 'granted' | 'denied' | 'undecided'
}

/** Largest unfinished line kept between chunks. */
export const MAX_LINE_BYTES = 1024 * 1024

/**
 * The same framing, as an object that keeps its own tail.
 *
 * Two very different streams need identical rules — the helper's stdout, which
 * carries whole JSON messages, and the `log` stream, which carries one sentence
 * per line — so the rule lives once. Both have the same failure mode if it is
 * wrong: a line that never ends grows the tail without bound.
 */
export class LineSplitter {
  private tail = ''
  private overflowed = false

  /**
   * Add a chunk and take the whole lines it completed.
   * @param chunk - what arrived.
   * @returns the complete lines, in order.
   */
  push(chunk: string): string[] {
    this.tail += chunk
    const lines: string[] = []
    let cut = this.tail.indexOf('\n')
    while (cut !== -1) {
      lines.push(this.tail.slice(0, cut))
      this.tail = this.tail.slice(cut + 1)
      cut = this.tail.indexOf('\n')
    }
    // Past the limit the tail cannot become a line this process could use, so it
    // is dropped and the next newline is a clean starting point.
    if (this.tail.length > MAX_LINE_BYTES) {
      this.tail = ''
      this.overflowed = true
    }
    return lines
  }

  /** @returns the unfinished tail, for diagnostics and tests. */
  get pending(): string {
    return this.tail
  }

  /** @returns whether a line has ever been dropped for being too long. */
  get overflow(): boolean {
    return this.overflowed
  }
}

/** What a chunk of stdout yielded. */
export interface ParsedChunk {
  /** Whole messages, in the order they arrived. */
  readonly messages: readonly HelperMessage[]
  /** The unfinished tail, to be prefixed to the next chunk. */
  readonly rest: string
  /** @returns whether a line was dropped for being longer than {@link MAX_LINE_BYTES}. */
  readonly overflowed: boolean
}

/**
 * Split one chunk of a line protocol into whole messages.
 *
 * The tail is bounded. A line that never ends — binary noise on stdout, or a
 * helper blocked mid-write — would otherwise be concatenated forever, which is a
 * slow out-of-memory that only shows up as "the host died overnight". Over
 * {@link MAX_LINE_BYTES} the unfinished line is dropped and the stream resynchronises
 * at the next newline: a message that large is not one of ours anyway.
 * @param buffer - what was pending from earlier plus the new chunk.
 * @returns the messages, the tail that is not a whole line yet, and whether the
 *   tail was truncated.
 */
export function parseChunk(buffer: string): ParsedChunk {
  const splitter = new LineSplitter()
  const lines = splitter.push(buffer)
  const messages: HelperMessage[] = []
  for (const line of lines) {
    // A blank line is the helper's spacing, not a message.
    if (line.trim() === '') continue
    try {
      const value = JSON.parse(line) as unknown
      // An object with a known event name is a message; anything else is not,
      // and skipping it keeps a stray print from breaking the stream.
      if (
        value !== null &&
        typeof value === 'object' &&
        typeof (value as { event?: unknown }).event === 'string'
      ) {
        messages.push(value as HelperMessage)
      }
    } catch {
      /* not JSON: skip the line, keep the stream */
    }
  }
  return { messages, rest: splitter.pending, overflowed: splitter.overflow }
}
