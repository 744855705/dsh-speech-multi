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
import { readFile, rename, unlink, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { currentPlatform } from './platform.ts'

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
  return record.providerId.startsWith('multi-mimo-')
    && line.includes('crispasr')
    && line.includes('--server')
    && line.includes('--backend mimo-asr')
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
