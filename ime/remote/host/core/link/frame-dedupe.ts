/**
 * One notification delivered twice.
 *
 * A BLE stack may hand the same notification to the process twice. Forwarding
 * both doubles every frame and desynchronises anything downstream: a repeated
 * start opens an episode that was already open, and a repeated stop ends one that
 * was fine.
 *
 * The rule is keyed on the handle the notification arrived on, not on the payload
 * alone. The audio stream runs at about 62 frames a second and silent frames are
 * nearly identical, so a global slot would drop real audio; and a control frame
 * must not evict an audio frame that happens to carry the same bytes.
 *
 * It lives here rather than in each helper because both helpers used to implement
 * it — one in Swift, one in Python — and a rule with two implementations is a rule
 * that will drift.
 */

/** How close two identical notifications must be to count as one. */
export const FRAME_DEDUPE_MS = 20

/** The rule, as an object that remembers what it saw. */
export interface FrameDedupe {
  /**
   * Decide whether one notification is new.
   * @param channel - the handle it arrived on.
   * @param data - its payload, as the hex string the helper sent.
   * @param now - the clock, injected so the window can be tested without waiting.
   * @returns whether it should be forwarded.
   */
  accept(channel: string, data: string, now?: number): boolean
}

/**
 * Build a frame deduplicator.
 * @param windowMs - how close two identical notifications must be to be one.
 * @returns the rule.
 */
export function createFrameDedupe(windowMs: number = FRAME_DEDUPE_MS): FrameDedupe {
  const last = new Map<string, { data: string; at: number }>()
  return {
    accept(channel: string, data: string, now: number = Date.now()): boolean {
      const seen = last.get(channel)
      if (seen !== undefined && seen.data === data && now - seen.at < windowMs) return false
      last.set(channel, { data, at: now })
      return true
    },
  }
}
