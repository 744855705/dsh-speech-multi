/**
 * The rules every platform's discovery shares.
 *
 * Which remotes are connected is the platform's question — sysfs on Linux,
 * system_profiler on macOS — but two things about the answer are not: the same
 * remote may be listed twice while it reconnects, and which one to use has the
 * same three answers everywhere.
 */
import { normalizeAddress } from './address.ts'

/** Anything with a Bluetooth address, as discovery reports it. */
export interface Identified {
  /** Bluetooth address, canonical form. */
  readonly address: string
}

/**
 * Keep one entry per remote, in the order the system listed them.
 * @param found - what discovery saw.
 * @returns the entries with duplicate addresses removed.
 */
export function dedupeByAddress<T extends Identified>(found: readonly T[]): T[] {
  const seen = new Set<string>()
  const kept: T[] = []
  for (const item of found) {
    if (seen.has(item.address)) continue
    seen.add(item.address)
    kept.push(item)
  }
  return kept
}

/**
 * Which remote to use when the user has not chosen one.
 *
 * One connected remote is unambiguous, so it is adopted without asking: making
 * the user open a settings page to select the only possibility would be a
 * question with one answer. Two or more is a real choice, and guessing would
 * silently drive the wrong device. A remembered choice is compared in canonical
 * form, so a differently spelled address is not treated as a different remote.
 * A remembered choice that is not connected is never replaced by another
 * remote: returning null leaves the decision to the settings page instead of
 * silently taking over a unit that may belong to another consumer (an input
 * method, for example).
 * @param chosen - the address last selected, if any.
 * @param available - the remotes on hand.
 * @returns the address to use, or null when a choice is needed.
 */
export function pickRemote(
  chosen: string | null | undefined,
  available: readonly Identified[],
): string | null {
  const wanted = normalizeAddress(chosen)
  if (wanted !== null) {
    return available.some(remote => remote.address === wanted) ? wanted : null
  }
  return available.length === 1 ? (available[0]?.address ?? null) : null
}
