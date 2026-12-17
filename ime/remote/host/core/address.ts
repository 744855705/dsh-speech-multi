/**
 * How a Bluetooth address is written.
 *
 * The system, the profile file and a user can all spell the same address
 * differently — lower case, dashes, no separators. Everything compares the
 * canonical form, and there is exactly one implementation of it.
 */

/**
 * Normalise a Bluetooth address.
 * @param raw - address in any case or separator style.
 * @returns the canonical upper-case colon form, or null when unusable.
 */
export function normalizeAddress(raw: string | null | undefined): string | null {
  if (typeof raw !== 'string') return null
  const hex = raw.replace(/[^0-9a-fA-F]/gu, '').toUpperCase()
  if (hex.length !== 12) return null
  return hex.match(/.{2}/gu)?.join(':') ?? null
}
