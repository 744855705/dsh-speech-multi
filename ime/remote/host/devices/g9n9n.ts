/**
 * The 14 ordinary keys, decoded from the G9N9N's HID reports.
 *
 * Two encodings exist across the batches, and a decoder that only knows one
 * silently reports the wrong key on the other — which is worse than reporting
 * nothing, because the page acts on it.
 *
 * - Report 2 (this batch, HID 0x011B): one or more 16-bit little-endian Consumer
 *   Control usages, `00 00` meaning every key is up.
 * - Report 1 (HID 0x0110): one or two 8-bit **indices** into the usage list the
 *   HID descriptor declares in order. The bytes are not usages: byte `0x05` means
 *   "the fifth entry", which is left, not usage 0x0005.
 *
 * The report id says which: report 1 is always the indexed layout, report 2 is
 * always the usage layout. The numbers below match the descriptor that ships with
 * the remote, so the index list and the usage map cannot drift apart.
 */

/** Keys the remote can report, in the order the settings page lists them. */
export const KEYS = [
  'power',
  'up',
  'down',
  'left',
  'right',
  'ok',
  'back',
  'home',
  'mute',
  'volume_up',
  'volume_down',
  'youtube',
  'netflix',
  'input',
] as const

/** One of the remote's ordinary keys. */
export type RemoteKey = (typeof KEYS)[number]

/** Consumer-page usage for each key, as report 2 carries it. */
export const USAGE: Record<number, RemoteKey> = {
  0x0041: 'ok',
  0x0042: 'up',
  0x0043: 'down',
  0x0044: 'left',
  0x0045: 'right',
  0x00e2: 'mute',
  0x00e9: 'volume_up',
  0x00ea: 'volume_down',
  0x0223: 'home',
  0x0224: 'back',
  0x0077: 'youtube',
  0x0078: 'netflix',
  0x019e: 'power',
  0x0189: 'input',
  0x0089: 'input',
}

/**
 * The usages report 1 indexes into, in descriptor order.
 *
 * A byte is a 1-based position here, and `0` is the release. Entries that no key
 * maps to (0x00cd, 0x0221, 0x0079) are still listed: dropping them would shift
 * every later index onto the wrong key.
 */
export const INDEXED_USAGE: readonly number[] = [
  0x019e, 0x00cd, 0x0042, 0x0043, 0x0044, 0x0045, 0x0041, 0x00e2, 0x0221, 0x0223, 0x0224, 0x00e9,
  0x00ea, 0x0077, 0x0078, 0x0079, 0x0089,
]

/**
 * Decode report 1, whose bytes are indices rather than usages.
 * @param bytes - the report body without its id.
 * @returns the pressed keys.
 */
function indexedKeys(bytes: Uint8Array): Set<RemoteKey> {
  const pressed = new Set<RemoteKey>()
  for (const index of bytes) {
    // Guard the table rather than trusting the device: an index past the end is a
    // malformed report, and reading past it would be a wrong key, not a missing one.
    if (index === 0 || index > INDEXED_USAGE.length) continue
    const usage = INDEXED_USAGE[index - 1] as number
    const key = USAGE[usage]
    if (key !== undefined) pressed.add(key)
  }
  return pressed
}

/**
 * Decode one report into the keys it holds down.
 *
 * A zero report is the release edge, not an unknown key: it must clear the
 * held set so a pointer that never sent a second usage still settles.
 * @param data - notification body, without or with a leading report id.
 * @param reportId - the id the transport saw, when it knows it.
 * @returns the pressed keys.
 */
export function keysOf(data: Uint8Array, reportId?: number): Set<RemoteKey> {
  let bytes = data
  let id = reportId

  // When the transport did not report the id, an odd length with a leading 1 or 2
  // is a body that still carries it. Report 2 bodies are even, so an odd length
  // there can only be the id; report 1 bodies are 1-2 bytes, so its id shows up as
  // a leading 1 followed by one or two indices.
  if (id === undefined && bytes.length > 0 && (bytes[0] === 0x01 || bytes[0] === 0x02)) {
    const rest = bytes.subarray(1)
    if (bytes[0] === 0x02 && bytes.length % 2 === 1) {
      id = 2
      bytes = rest
    } else if (bytes[0] === 0x01 && (bytes.length === 2 || bytes.length === 3)) {
      id = 1
      bytes = rest
    }
  }

  // Report 1 is the indexed layout whatever its length; anything that is not a
  // report 2 body falls into it, because that is what the descriptor describes.
  if (
    id === 1 ||
    (id === undefined && bytes.length <= 2 && bytes.length > 0 && bytes.length % 2 === 1)
  ) {
    return indexedKeys(bytes)
  }

  const pressed = new Set<RemoteKey>()
  for (let at = 0; at + 1 < bytes.length; at += 2) {
    const usage = (bytes[at] ?? 0) | (((bytes[at + 1] ?? 0) as number) << 8)
    if (usage === 0) continue
    const key = USAGE[usage]
    if (key !== undefined) pressed.add(key)
  }
  return pressed
}

/** A key edge, as the mapping table consumes it. */
export interface KeyEdge {
  readonly key: RemoteKey
  readonly kind: 'down' | 'up'
}

/**
 * Turn a report into the edges it implies since the previous one.
 *
 * Reports are level-triggered snapshots, so an edge only exists in the
 * difference; a key still held across two reports produces nothing.
 * @param previous - keys held before this report.
 * @param next - keys held according to this report.
 * @returns released keys first, then newly pressed ones.
 */
export function edgesOf(previous: ReadonlySet<RemoteKey>, next: ReadonlySet<RemoteKey>): KeyEdge[] {
  const edges: KeyEdge[] = []
  for (const key of previous) if (!next.has(key)) edges.push({ key, kind: 'up' })
  for (const key of next) if (!previous.has(key)) edges.push({ key, kind: 'down' })
  return edges
}
