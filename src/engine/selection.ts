/**
 * Client selections and the switch/pre-check sequence.
 *
 * A client selects one provider; that selection is its hold on the provider. When it switches,
 * the old hold is released first, an unheld old provider may be unloaded, and only then is the
 * new provider checked against GPU memory. A failed check keeps the new selection and reports an
 * inaccessible state; the next switch clears that state and performs the whole sequence again.
 */
import { mkdir } from 'node:fs/promises'
import { hostname } from 'node:os'
import { join } from 'node:path'
import { acquireFileLock, processAlive } from './file-lock.ts'
import { readJsonState, writeJsonState } from './state-file.ts'
import { gpuStateDirectory, precheckVram, readVramReservations, InsufficientVramError, type VramPrecheckResult } from './gpu-ledger.ts'

/** A client that currently holds a provider. */
export interface SelectionEntry {
  readonly clientId: string
  readonly role: 'plugin' | 'ime'
  readonly providerId: string
  readonly pid: number
  readonly host: string
  readonly startedAt: number
}

interface SelectionFile {
  readonly version: 1
  readonly entries: readonly SelectionEntry[]
}

/** What a switch operation produced. */
export type SwitchSelectionResult =
  | { readonly ok: true; readonly previousProviderId?: string | undefined }
  | {
    readonly ok: false
    readonly error: string
    readonly code: 'insufficient-vram'
    readonly neededBytes: number
    readonly availableBytes: number
    readonly previousProviderId?: string | undefined
  }

/** Inputs for one client's selection switch. */
export interface SwitchSelectionInput {
  readonly dataRoot: string
  readonly clientId: string
  readonly role: 'plugin' | 'ime'
  readonly providerId: string
  /** GPU footprint and usable capacity for the new provider; absent for CPU providers. */
  readonly gpu?: { readonly requiredBytes: number; readonly capacityBytes: number } | undefined
  /** Best-effort unload of a provider backend that nobody holds any more. */
  readonly unload?: ((providerId: string) => Promise<void>) | undefined
}

export function selectionFilePath(dataRoot: string): string {
  return join(gpuStateDirectory(dataRoot), 'selections.json')
}

function selectionLockPath(dataRoot: string): string {
  return join(gpuStateDirectory(dataRoot), 'selections.lock')
}

async function withSelectionLock<T>(dataRoot: string, run: () => Promise<T>): Promise<T> {
  await mkdir(gpuStateDirectory(dataRoot), { recursive: true })
  const lock = await acquireFileLock(selectionLockPath(dataRoot), {
    purpose: 'gpu-selections',
    waitMs: 15_000,
    pollMs: 20,
    stale: 'clear',
  })
  try {
    return await run()
  } finally {
    await lock.release()
  }
}

async function readEntries(dataRoot: string): Promise<SelectionEntry[]> {
  const file = await readJsonState<SelectionFile>(selectionFilePath(dataRoot))
  if (file === undefined || file.version !== 1 || !Array.isArray(file.entries)) return []
  return file.entries.filter((entry): entry is SelectionEntry =>
    typeof entry === 'object' && entry !== null
    && typeof entry.clientId === 'string'
    && typeof entry.providerId === 'string'
    && (entry.role === 'plugin' || entry.role === 'ime')
    && Number.isInteger(entry.pid) && entry.pid > 0)
}

function liveEntries(entries: readonly SelectionEntry[]): SelectionEntry[] {
  return entries.filter((entry) => entry.host === hostname() && processAlive(entry.pid))
}

/**
 * Every live client selection.
 * @param dataRoot - shared data directory.
 * @returns active selection entries.
 */
export async function readSelections(dataRoot: string): Promise<SelectionEntry[]> {
  return liveEntries(await readEntries(dataRoot))
}

/**
 * Clients currently holding one provider.
 * @param dataRoot - shared data directory.
 * @param providerId - provider id.
 * @returns live holders.
 */
export async function selectionHolders(dataRoot: string, providerId: string): Promise<SelectionEntry[]> {
  return (await readSelections(dataRoot)).filter((entry) => entry.providerId === providerId)
}

/**
 * Record a client's selection and return its previous one.
 * @param dataRoot - shared data directory.
 * @param clientId - stable id for this client instance.
 * @param role - plugin or IME.
 * @param providerId - newly selected provider.
 * @returns the previous selection, if any.
 */
export async function setSelection(dataRoot: string, clientId: string, role: 'plugin' | 'ime', providerId: string): Promise<SelectionEntry | undefined> {
  return await withSelectionLock(dataRoot, async () => {
    const entries = liveEntries(await readEntries(dataRoot))
    const previous = entries.find((entry) => entry.clientId === clientId)
    const kept = entries.filter((entry) => entry.clientId !== clientId)
    const next: SelectionEntry = {
      clientId,
      role,
      providerId,
      pid: process.pid,
      host: hostname(),
      startedAt: Date.now(),
    }
    await writeJsonState(selectionFilePath(dataRoot), { version: 1, entries: [...kept, next] } satisfies SelectionFile)
    return previous
  })
}

/**
 * Release a client's selection.
 * @param dataRoot - shared data directory.
 * @param clientId - client instance id.
 * @returns the selection that was removed.
 */
export async function releaseSelection(dataRoot: string, clientId: string): Promise<SelectionEntry | undefined> {
  return await withSelectionLock(dataRoot, async () => {
    const entries = liveEntries(await readEntries(dataRoot))
    const previous = entries.find((entry) => entry.clientId === clientId)
    if (previous === undefined) return undefined
    await writeJsonState(selectionFilePath(dataRoot), { version: 1, entries: entries.filter((entry) => entry.clientId !== clientId) } satisfies SelectionFile)
    return previous
  })
}

function unloadMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

async function unloadBestEffort(unload: ((providerId: string) => Promise<void>) | undefined, providerId: string): Promise<void> {
  if (unload === undefined) return
  try {
    await unload(providerId)
  } catch (error) {
    // An unload that cannot connect is fine: no backend is running for that provider. A backend
    // that refuses because it is busy is also legitimate; the pre-check below still sees its
    // reservation.
    void error
  }
}

/**
 * Check GPU memory after reclaiming unheld resident providers when necessary.
 * @param input - selection input.
 * @returns the pre-check result after reclaim attempts.
 */
async function checkGpu(input: SwitchSelectionInput & { readonly gpu: { readonly requiredBytes: number; readonly capacityBytes: number } }): Promise<VramPrecheckResult> {
  let result = await precheckVram(input.dataRoot, input.providerId, input.gpu.requiredBytes, input.gpu.capacityBytes)
  if (result.fits) return result
  // Unheld resident providers may be released: nobody is using them, so switching does not take
  // the card away from another client. A provider held by any client is never reclaimed here.
  const entries = await readVramReservations(input.dataRoot)
  const holders = new Set((await readSelections(input.dataRoot)).map((entry) => entry.providerId))
  for (const entry of entries) {
    if (entry.providerId === input.providerId || holders.has(entry.providerId)) continue
    await unloadBestEffort(input.unload, entry.providerId)
  }
  result = await precheckVram(input.dataRoot, input.providerId, input.gpu.requiredBytes, input.gpu.capacityBytes)
  return result
}

/**
 * Switch one client to a provider, releasing its old hold and pre-checking the new provider.
 * @param input - client, target provider and optional GPU footprint.
 * @returns whether the provider is usable or must be marked unavailable.
 */
export async function switchSelection(input: SwitchSelectionInput): Promise<SwitchSelectionResult> {
  const previous = await setSelection(input.dataRoot, input.clientId, input.role, input.providerId)
  const previousProviderId = previous?.providerId
  if (previous !== undefined && previous.providerId !== input.providerId) {
    const remaining = await selectionHolders(input.dataRoot, previous.providerId)
    if (remaining.length === 0) await unloadBestEffort(input.unload, previous.providerId)
  }
  if (input.gpu === undefined) return { ok: true, previousProviderId }
  const result = await checkGpu({ ...input, gpu: input.gpu })
  if (result.fits) return { ok: true, previousProviderId }
  const error = new InsufficientVramError(input.providerId, result.neededBytes, result.availableBytes, result.holders).message
  return {
    ok: false,
    code: 'insufficient-vram',
    error,
    neededBytes: result.neededBytes,
    availableBytes: result.availableBytes,
    previousProviderId,
  }
}

/**
 * Release a client's hold and unload the provider when nobody else holds it.
 * @param dataRoot - shared data directory.
 * @param clientId - client instance id.
 * @param unload - best-effort backend unload.
 */
export async function releaseClientSelection(dataRoot: string, clientId: string,
  unload?: ((providerId: string) => Promise<void>) | undefined): Promise<void> {
  const previous = await releaseSelection(dataRoot, clientId)
  if (previous === undefined) return
  const remaining = await selectionHolders(dataRoot, previous.providerId)
  if (remaining.length === 0) await unloadBestEffort(unload, previous.providerId)
}

/** Human-readable summary used in diagnostics and tests. */
export function describeSelectionError(error: unknown): string {
  return unloadMessage(error)
}
