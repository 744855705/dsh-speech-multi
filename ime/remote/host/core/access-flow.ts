/**
 * The three answers every permission probe starts with.
 *
 * Before a platform can say whether this account may reach the remote, it has to
 * answer the same two questions everywhere: is one connected, and which one did
 * the user mean? The remedies are different for each answer — pair one, choose
 * one, reconnect the one that went away — so the copy and the flow live here, and
 * a platform only supplies what it discovers and what it can probe.
 */
import { needs, type AccessState } from '../platform/backend.ts'
import { normalizeAddress } from './address.ts'

/** Anything discovery reports, as far as presence cares. */
export interface PresenceRemote {
  /** Bluetooth address, canonical form. */
  readonly address: string
}

/** What the probe should do next. */
export type Presence<T extends PresenceRemote> =
  /** Nothing is connected. */
  | { readonly kind: 'none'; readonly state: AccessState }
  /** The remembered remote is not among the connected ones. */
  | { readonly kind: 'missing'; readonly state: AccessState }
  /** Several are connected and none was chosen. */
  | { readonly kind: 'ambiguous'; readonly state: AccessState }
  /** One remote is the answer; the platform still has to check permissions. */
  | { readonly kind: 'chosen'; readonly remote: T }

/**
 * Decide the presence part of an access probe.
 * @param remotes - what discovery found.
 * @param address - the remembered choice, if any.
 * @returns the next step, with the settings page's own words when it is a step.
 */
export function presenceOf<T extends PresenceRemote>(
  remotes: readonly T[],
  address: string | null | undefined,
): Presence<T> {
  if (remotes.length === 0) {
    return {
      kind: 'none',
      state: needs('the remote is not connected', [
        {
          label:
            'Pair and connect the remote in the system Bluetooth settings, then press “Check again”.',
        },
      ]),
    }
  }
  const wanted = normalizeAddress(address)
  if (wanted !== null) {
    const match = remotes.find(remote => remote.address === wanted)
    if (match !== undefined) return { kind: 'chosen', remote: match }
    return {
      kind: 'missing',
      state: needs(`the remote ${wanted} is not connected`, [
        { label: 'Connect that remote, or choose another one above.' },
      ]),
    }
  }
  // One connected remote is unambiguous, so it is adopted without asking; two is
  // a question only the user can answer.
  const only = remotes[0]
  if (remotes.length === 1 && only !== undefined) return { kind: 'chosen', remote: only }
  return {
    kind: 'ambiguous',
    state: needs('more than one remote is connected', [
      { label: 'Choose which one to use in the remote selector above.' },
    ]),
  }
}
