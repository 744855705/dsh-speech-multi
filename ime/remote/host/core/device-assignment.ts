/**
 * One device-assignment rule shared by every platform.
 *
 * A platform transport reports where a frame or report actually came from; a
 * session is bound to one selected remote. Data attributed to another device
 * must not reach its voice state machine or key folding. Transports that cannot
 * attribute data (test doubles and legacy helpers) omit the source and are not
 * filtered.
 */
import type { RemoteFrameSource } from '../platform/backend.ts'
import { normalizeAddress } from './address.ts'

/**
 * Decide whether data from one source belongs to the selected remote.
 * @param selected - the address the session was opened for.
 * @param source - provenance reported by the platform transport.
 * @returns true when the data matches the selected remote or has no source.
 */
export function frameBelongsTo(selected: string, source?: RemoteFrameSource): boolean {
  if (source === undefined) return true
  const wanted = normalizeAddress(selected)
  const actual = normalizeAddress(source.address)
  return wanted !== null && actual !== null && wanted === actual
}
