/**
 * Windows remote discovery: the helper reports HID interfaces, this file keeps
 * only the model's consumer collections and turns each address into one remote.
 */
import { normalizeAddress } from '../../core/address.ts'
import { dedupeByAddress, pickRemote } from '../../core/discovery.ts'
import type { Remote } from '../backend.ts'
import { listWindowsCandidates, type WindowsCandidate } from './helper-process.ts'

const FALLBACK_NAME = 'Chromecast Remote'
const CONSUMER_USAGE_PAGE = 0x000c
const CONSUMER_USAGE = 0x0001

/**
 * Keep only the remote's consumer-control collections and collapse the several
 * HID interfaces one remote announces into one entry per Bluetooth address.
 * @param candidates - raw HID facts from the helper.
 * @returns one remote per address, in the helper's order.
 */
export function remotesFromCandidates(candidates: readonly WindowsCandidate[]): Remote[] {
  const remotes: Remote[] = []
  for (const candidate of candidates) {
    if (candidate.usagePage !== CONSUMER_USAGE_PAGE || candidate.usage !== CONSUMER_USAGE) continue
    if (candidate.inputLength <= 0) continue
    const address = normalizeAddress(candidate.address)
    if (address === null) continue
    remotes.push({
      address,
      name: candidate.name.trim() === '' ? FALLBACK_NAME : candidate.name,
      path: candidate.path,
    })
  }
  return dedupeByAddress(remotes)
}

/** Every G9N9N the Windows system currently enumerates. */
export async function discover(): Promise<Remote[]> {
  try {
    return remotesFromCandidates(await listWindowsCandidates())
  } catch {
    return []
  }
}

/**
 * Resolve the remembered selection against what is actually present.
 * @param chosen - last selected address.
 * @returns the address to use, or null when a choice is needed.
 */
export async function resolveAddress(chosen: string | null | undefined): Promise<string | null> {
  return pickRemote(chosen, await discover())
}
