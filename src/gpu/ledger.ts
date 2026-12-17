/**
 * The servers this plugin started, remembered across runs.
 *
 * A killed process cannot clean up after itself: if DSH crashes or is killed outright, the
 * `llama-server` child survives, keeps the device memory and listens on a port nobody knows about.
 * The next start would then load a second copy beside it, and the leak repeats. Recording the
 * process ids on disk lets the next start find what the previous one left.
 *
 * The record is deliberately small and self-describing: a process id alone is not enough, because
 * the operating system reuses them, so the command line is checked before anything is signalled.
 */
import { mkdir, readFile, rename, unlink, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { currentPlatform } from './platform.ts'
import { acquireFileLock } from '../engine/file-lock.ts'

/** One server the plugin started. */
export interface ServerRecord {
  /** Process id it was started with. */
  readonly pid: number
  /** Port it listens on. */
  readonly port: number
  /** Model it serves. */
  readonly providerId: string
}

/** Everything recorded for one data root. */
interface Ledger {
  readonly servers: ServerRecord[]
}

/**
 * Path of the ledger for one data root.
 * @param dataRoot - plugin data directory.
 * @returns the absolute path.
 */
export function ledgerPath(dataRoot: string): string {
  return join(dataRoot, 'gpu', 'servers.json')
}

/**
 * Read the ledger, tolerating a missing or damaged file.
 * @param dataRoot - plugin data directory.
 * @returns the recorded servers; empty when there is no usable record.
 */
export async function readLedger(dataRoot: string): Promise<ServerRecord[]> {
  try {
    const raw = await readFile(ledgerPath(dataRoot), 'utf8')
    const parsed: unknown = JSON.parse(raw)
    const servers = (parsed as Ledger | undefined)?.servers
    if (!Array.isArray(servers)) return []
    return servers.filter((entry): entry is ServerRecord =>
      typeof entry === 'object' && entry !== null
      && Number.isInteger((entry as ServerRecord).pid) && Number.isInteger((entry as ServerRecord).port))
  } catch {
    return []
  }
}

/**
 * Replace the ledger.
 * @param dataRoot - plugin data directory.
 * @param servers - what is running now.
 */
export async function writeLedger(dataRoot: string, servers: readonly ServerRecord[]): Promise<void> {
  const target = ledgerPath(dataRoot)
  // Written beside the target and renamed, so a crash mid-write cannot leave a half file that the
  // next start would refuse to read.
  const temporary = `${target}.tmp`
  await writeFile(temporary, `${JSON.stringify({ servers }, null, 2)}\n`, 'utf8')
  await rename(temporary, target)
}

/**
 * Replace only one provider's records in the shared server ledger.
 *
 * Several provider backends now share one data root, and each may need to record or clear its own
 * resident server without erasing the others' entries. The read-modify-write is serialized by a
 * file lock so two backends stopping at the same moment cannot lose one another's update.
 * @param dataRoot - data directory.
 * @param providerId - provider whose entries are replaced; `null` removes matching warm-up rows.
 * @param servers - records to store for that provider.
 */
export async function updateLedgerProvider(dataRoot: string, providerId: string, servers: readonly ServerRecord[]): Promise<void> {
  await mkdir(join(dataRoot, 'gpu'), { recursive: true })
  const lock = await acquireFileLock(join(dataRoot, 'gpu', 'servers.json.lock'), {
    purpose: 'gpu-server-ledger',
    waitMs: 10_000,
    pollMs: 20,
    stale: 'clear',
  })
  try {
    const current = await readLedger(dataRoot)
    const own = (entry: ServerRecord): boolean => entry.providerId === providerId || entry.providerId === `${providerId}-warmup`
    await writeLedger(dataRoot, [...current.filter((entry) => !own(entry)), ...servers])
  } finally {
    await lock.release()
  }
}

/**
 * Read the command line of a live process.
 * @param pid - process id.
 * @returns the command line, or undefined when the process is gone or unreadable.
 */
export function commandLine(pid: number): string | undefined {
  return currentPlatform().commandLine(pid)
}

/**
 * Decide whether a recorded process is one of ours.
 *
 * A recycled process id would otherwise take the signal, so the command line must still look like
 * the runtime we start and must still point at the same data root.
 * @param record - what the ledger says.
 * @param dataRoot - plugin data directory.
 * @returns true when the process is the server recorded there.
 */
export function looksLikeOurServer(record: ServerRecord, dataRoot: string): boolean {
  const line = commandLine(record.pid)
  if (line === undefined) return false
  if (line.includes('llama-server') && line.includes(join(dataRoot, 'gpu'))) return true
  // CrispASR servers are recorded with a MiMo provider id. Their binary and model paths may be
  // configured outside dataRoot, so recognise the runtime and its server/backend arguments instead.
  if (!line.includes('crispasr') || !line.includes('--server')) return false
  if (record.providerId.startsWith('multi-mimo-')) return line.includes('--backend mimo-asr')
  return record.providerId.startsWith('multi-xasr-') && line.includes('--backend xasr')
}

/**
 * Signal a process, escalating only if it ignores the polite request.
 * @param pid - process id.
 * @param waitMs - how long to give it before escalating.
 * @returns true when it is gone.
 */
export async function terminate(pid: number, waitMs = 5_000): Promise<boolean> {
  return await currentPlatform().terminateTree(pid, waitMs)
}

/**
 * Stop whatever a previous run left behind.
 *
 * Only processes whose command line still matches the recorded server are signalled, so a reused
 * process id cannot take a stranger's process down with it.
 * @param dataRoot - plugin data directory.
 * @returns the process ids that were stopped.
 */
export async function cleanupOrphans(dataRoot: string): Promise<number[]> {
  const records = await readLedger(dataRoot)
  const stopped: number[] = []
  for (const record of records) {
    if (!looksLikeOurServer(record, dataRoot)) continue
    if (await terminate(record.pid)) stopped.push(record.pid)
  }
  if (existsSync(ledgerPath(dataRoot))) await unlink(ledgerPath(dataRoot)).catch(() => undefined)
  return stopped
}

/**
 * Stop and forget only one provider's leftover server.
 *
 * Called when that provider's backend starts: a previous backend killed outright may have left
 * its llama-server or CrispASR child holding the card, while other providers' live backends must
 * not be touched.
 * @param dataRoot - data directory.
 * @param providerId - provider whose orphan is cleaned.
 * @returns the process ids that were stopped.
 */
export async function cleanupOrphansForProvider(dataRoot: string, providerId: string): Promise<number[]> {
  const records = await readLedger(dataRoot)
  const own = records.filter((record) => record.providerId === providerId || record.providerId === `${providerId}-warmup`)
  if (own.length === 0) return []
  const stopped: number[] = []
  for (const record of own) {
    if (!looksLikeOurServer(record, dataRoot)) continue
    if (await terminate(record.pid)) stopped.push(record.pid)
  }
  await updateLedgerProvider(dataRoot, providerId, [])
  return stopped
}
