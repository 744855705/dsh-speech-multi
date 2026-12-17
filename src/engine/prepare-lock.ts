/**
 * Preparation locks: one download/compile per shared resource.
 *
 * A provider performs its own preparation, but two providers can share a runtime, a model
 * archive, or the VAD bundle. A lock file named after the resource makes the second preparer wait
 * and report that someone is already preparing it. Stale locks are identified but never cleared
 * automatically: the IME offers an explicit, twice-confirmed clear button for those.
 */
import { mkdir, readdir, unlink } from 'node:fs/promises'
import { join } from 'node:path'
import { acquireFileLock, lockOwnerAlive, readLockFile, type FileLock, type LockOwner } from './file-lock.ts'

/** Inputs for starting a preparation under a lock. */
export interface PrepareLockOptions {
  /** Human-readable purpose shown to clients while waiting. */
  readonly purpose?: string | undefined
  /** Extra lock metadata such as the provider or archive being prepared. */
  readonly fields?: Readonly<Record<string, unknown>> | undefined
  /** Abort waiting. */
  readonly signal?: AbortSignal | undefined
  /** Called repeatedly while another live preparer owns the lock. */
  readonly onWaiting?: ((owner: LockOwner | undefined, path: string) => void) | undefined
  /** Poll interval; mostly for tests. */
  readonly pollMs?: number | undefined
}

/** One preparation lock, as reported to a client. */
export interface PrepareLockView {
  readonly name: string
  readonly path: string
  readonly owner?: LockOwner | undefined
  readonly stale: boolean
  readonly purpose?: string | undefined
}

/**
 * Validate a lock-resource name so it cannot escape the lock directory.
 * @param name - resource name chosen by the engine.
 * @returns the same name.
 */
export function checkPrepareLockName(name: string): string {
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]*$/u.test(name) || name.includes('..')) {
    throw new Error(`speech-multi invalid preparation lock name: ${name}`)
  }
  return name
}

/** Directory holding preparation locks for one data root. */
export function prepareLockDirectory(dataRoot: string): string {
  return join(dataRoot, 'locks')
}

/**
 * Path of one preparation lock.
 * @param dataRoot - data directory.
 * @param name - resource name.
 * @returns the absolute lock path.
 */
export function prepareLockPath(dataRoot: string, name: string): string {
  return join(prepareLockDirectory(dataRoot), `${checkPrepareLockName(name)}.lock`)
}

/**
 * Acquire a preparation lock, waiting while another live preparer holds it.
 *
 * A stale lock is reported as an error with `stale: true` rather than cleared; only an explicit
 * user action through {@link clearPrepareLock} may remove it.
 * @param dataRoot - data directory.
 * @param name - resource name.
 * @param options - purpose, cancellation and wait reporting.
 * @returns the owned lock.
 */
export async function acquirePrepareLock(dataRoot: string, name: string, options: PrepareLockOptions = {}): Promise<FileLock> {
  await mkdir(prepareLockDirectory(dataRoot), { recursive: true })
  const path = prepareLockPath(dataRoot, name)
  return await acquireFileLock(path, {
    purpose: options.purpose ?? name,
    fields: options.fields,
    waitMs: Number.POSITIVE_INFINITY,
    pollMs: options.pollMs ?? 200,
    signal: options.signal,
    stale: 'error',
    onWait: (owner) => {
      options.onWaiting?.(owner, path)
    },
  })
}

/**
 * List every preparation lock, including stale ones.
 * @param dataRoot - data directory.
 * @returns lock views sorted by name.
 */
export async function listPrepareLocks(dataRoot: string): Promise<PrepareLockView[]> {
  let entries: string[]
  try {
    entries = await readdir(prepareLockDirectory(dataRoot))
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return []
    throw error
  }
  const views: PrepareLockView[] = []
  for (const file of entries.filter((entry) => entry.endsWith('.lock')).sort()) {
    const name = file.slice(0, -'.lock'.length)
    const path = join(prepareLockDirectory(dataRoot), file)
    const read = await readLockFile(path)
    if (read.missing) continue
    const owner = read.owner
    const alive = owner === undefined ? false : lockOwnerAlive(owner)
    views.push({
      name,
      path,
      ...owner === undefined ? {} : { owner },
      stale: owner === undefined || read.invalid || !alive,
      ...owner?.purpose === undefined ? {} : { purpose: owner.purpose },
    })
  }
  return views
}

/**
 * Remove a preparation lock on the user's explicit instruction.
 *
 * The engine cannot know whether a live preparation is still making progress, so it never calls
 * this itself; clients that show the clear action must confirm twice before reaching here.
 * @param dataRoot - data directory.
 * @param name - resource name.
 * @returns true when a lock file was removed.
 */
export async function clearPrepareLock(dataRoot: string, name: string): Promise<boolean> {
  const path = prepareLockPath(dataRoot, name)
  try {
    await unlink(path)
    return true
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return false
    throw error
  }
}
