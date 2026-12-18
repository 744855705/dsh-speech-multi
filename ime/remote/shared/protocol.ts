/**
 * The one thing the two halves of this plugin must agree on.
 *
 * The host learns what the remote said; the page has the field to put it in. A
 * single server-sent stream carries the former to the latter, and this file is
 * the contract that stream speaks. It lives outside both `host/` and `src/`
 * because neither owns it: a shape defined twice is a shape that drifts, and the
 * drift is silent — the host goes on sending a field the page quietly drops.
 */

/**
 * Why a press produced no text.
 *
 * The page turns each value into its own sentence, because they mean different
 * things to the user: a recognizer that is not installed is a setup problem, an
 * empty take is silence, and a failure is worth retrying.
 */
export type TranscriptFailure = 'unavailable' | 'not-ready' | 'empty' | 'timeout' | 'failed'

/** The failure values a page accepts; the parser rebuilds the event from this. */
const FAILURES: readonly TranscriptFailure[] = [
  'unavailable',
  'not-ready',
  'empty',
  'timeout',
  'failed',
]

/**
 * What the host is doing with one finished recording.
 *
 * `waking` is the local recognizer loading its model — a first press after a
 * restart can wait there for a long time, and the page has to say so rather than
 * leave the user staring at a badge that never changes.
 */
export type TranscribingPhase = 'waking' | 'recognizing'

/**
 * Read a press number.
 *
 * Every press event carries one. A host that does not number its presses is an
 * older host; 0 is what the page treats as "unpaired" rather than inventing one.
 * @param value - the field as it arrived.
 * @returns the number, or 0 when it is not a press number.
 */
function pressOf(value: unknown): number {
  return typeof value === 'number' && Number.isInteger(value) && value > 0 ? value : 0
}

/** What the host tells the page. */
export type HostEvent =
  /**
   * The remote opened its microphone: an utterance is starting.
   *
   * `episode` is the press's number, assigned by the host in order. It comes back
   * as the name of the words this press produced, because one press can finish
   * long after the next one was spoken.
   */
  | { readonly kind: 'voice'; readonly episode: number }
  /**
   * The recording ended and the host is turning it into words.
   *
   * `phase` separates "waiting for the recognizer" from "recognizing": the first
   * is a model load, the second is a short request. Absent means recognizing,
   * which is what a host older than this field reports.
   */
  | { readonly kind: 'transcribing'; readonly episode: number; readonly phase?: TranscribingPhase }
  /**
   * The remote stopped without producing any audio: a tap rather than a hold.
   *
   * `episode` says which press ended, so a page listening to the next one does
   * not tear down the badge that press is still using.
   */
  | { readonly kind: 'voiceEmpty'; readonly episode: number }
  /** The words are ready, and the page can claim them exactly once by number. */
  | { readonly kind: 'textReady'; readonly episode: number; readonly seconds: number }
  /** The press produced no words, and this is why. */
  | { readonly kind: 'textFailed'; readonly episode: number; readonly reason: TranscriptFailure }
  /** A key was pressed or released; `down` is what acts. */
  | { readonly kind: 'key'; readonly key: string; readonly edge: 'down' | 'up' }
  /**
   * The stream is alive and has nothing to say.
   *
   * A comment line would keep a proxy awake but never reaches the listener, so
   * liveness has to travel as an event: a page that stops receiving it knows its
   * stream died even while the socket still looks open.
   */
  | { readonly kind: 'ping' }
  /**
   * The voice key went down while the host is not recording it.
   *
   * Published only when the remote's microphone is switched off: the key is the
   * user's shortcut then, and the page toggles the system microphone exactly as
   * the shortcut does (press once to start, once more to stop).
   */
  | { readonly kind: 'voiceKey' }
  /** The links changed state; `reason` explains a disconnect in words. */
  | {
      readonly kind: 'status'
      readonly connected?: boolean
      readonly keys?: boolean
      readonly reason?: string
      /**
       * Which path is carrying the keys, when a platform has more than one.
       *
       * Some macOS batches send reports the system drops, so the plugin falls back
       * to reading them out of the Bluetooth log — and which one is in use is exactly
       * what tells a user whether the profile they just installed did anything.
       */
      readonly keyPath?: KeyPath
    }

/**
 * How a key report reached the host.
 *
 * `hid` is the ordinary device path; `log` is the recovery path for the batches
 * macOS rejects before any input API sees them, which only works once the logging
 * profile is installed; `etw` is the Windows path that reads the Bluetooth
 * stack's own ATT notifications because HID user mode drops some batches'
 * reports. Keeping them distinct lets the settings page say which one carried
 * the keys.
 */
export type KeyPath = 'hid' | 'log' | 'etw'

/**
 * Read one event off the wire.
 *
 * Both halves use this: the host to check what it publishes, the page to trust
 * what it receives. Unknown shapes are dropped rather than guessed at, so a host
 * from a newer version cannot make an older page misbehave.
 * @param line - the `data:` payload.
 * @returns the event, or null when the line is not one this contract defines.
 */
export function parseHostEvent(line: string): HostEvent | null {
  let value: unknown
  try {
    value = JSON.parse(line)
  } catch {
    return null
  }
  if (value === null || typeof value !== 'object') return null
  const record = value as Record<string, unknown>
  switch (record.kind) {
    case 'voice': {
      // A host that does not number its presses still announces them; 0 means
      // "unpaired", which the page treats as a press it cannot match to text.
      return { kind: 'voice', episode: pressOf(record.episode) }
    }
    case 'voiceEmpty':
      // An older host sends no number; 0 tells the page to take down whatever
      // badge is showing, which is the best it can do without one.
      return { kind: 'voiceEmpty', episode: pressOf(record.episode) }
    case 'transcribing': {
      // Never guessed at: an unnumbered "recognizing" cannot be matched to a
      // badge, so showing it would be showing something unknown.
      const episode = pressOf(record.episode)
      if (episode === 0) return null
      // Only the two phases the page has words for; a host from the future
      // naming a third must not make it render an empty sentence.
      const phase =
        record.phase === 'waking' || record.phase === 'recognizing' ? record.phase : undefined
      return { kind: 'transcribing', episode, ...(phase === undefined ? {} : { phase }) }
    }
    case 'textReady': {
      const episode = pressOf(record.episode)
      const seconds = record.seconds
      if (episode === 0) return null
      if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds < 0) return null
      return { kind: 'textReady', episode, seconds }
    }
    case 'textFailed': {
      const episode = pressOf(record.episode)
      const reason = record.reason
      if (episode === 0) return null
      // Only the five values a page has words for: a host from the future naming
      // a sixth must not make this page render an empty sentence.
      if (typeof reason !== 'string' || !FAILURES.includes(reason as TranscriptFailure)) return null
      return { kind: 'textFailed', episode, reason: reason as TranscriptFailure }
    }
    case 'key': {
      const key = record.key
      const edge = record.edge
      if (typeof key !== 'string' || (edge !== 'down' && edge !== 'up')) return null
      return { kind: 'key', key, edge }
    }
    case 'ping':
      // Nothing to carry: the event is the liveness itself.
      return { kind: 'ping' }
    case 'voiceKey':
      // Nothing to carry: the event is the press itself.
      return { kind: 'voiceKey' }
    case 'status': {
      // Every field is optional in the contract, so the object is rebuilt rather
      // than cast: a field added later cannot arrive as an unknown key.
      const connected = typeof record.connected === 'boolean' ? record.connected : undefined
      const keys = typeof record.keys === 'boolean' ? record.keys : undefined
      const reason = typeof record.reason === 'string' ? record.reason : undefined
      // Only the values a platform can actually report: a host from the future
      // naming another path must not make this page render it.
      const keyPath =
        record.keyPath === 'hid' || record.keyPath === 'log' || record.keyPath === 'etw'
          ? record.keyPath
          : undefined
      return {
        kind: 'status',
        ...(connected === undefined ? {} : { connected }),
        ...(keys === undefined ? {} : { keys }),
        ...(reason === undefined ? {} : { reason }),
        ...(keyPath === undefined ? {} : { keyPath }),
      }
    }
    default:
      return null
  }
}

/**
 * The one message the page sends back: which remote the user wants.
 */
export interface RemoteChoice {
  /** The Bluetooth address, or null to clear the choice. */
  readonly address: string | null
}

/** One remote the host can see, as the settings page lists it. */
export interface RemoteInfo {
  readonly address: string
  readonly name: string
}

/** What the devices route answers. */
export interface DevicesReply {
  readonly available: readonly RemoteInfo[]
  readonly chosen: string | null
}
