/**
 * Small cross-process lock files.
 *
 * Locks are ordinary files created with `O_EXCL`: the filesystem decides the winner, so two
 * clients racing to prepare or load the same resource cannot both proceed. The owner writes its
 * pid and a random token into the file; a lock whose owner is gone is stale and may be cleared,
 * while a live owner keeps the lock until it releases it.
 */
import { mkdir, open, readFile, rmdir, stat, unlink } from 'node:fs/promises'
import { readFileSync } from 'node:fs'
import { hostname } from 'node:os'
import { basename } from 'node:path'
import { randomBytes } from 'node:crypto'

/** Identity written into a lock file. */
export interface LockOwner {
  readonly pid: number
  readonly host: string
  readonly startedAt: number
  readonly token: string
  readonly purpose?: string
  readonly [key: string]: unknown
}

/** What a reader found in a lock file. */
export interface LockRead {
  readonly missing: boolean
  readonly owner?: LockOwner | undefined
  readonly invalid: boolean
}

/** Raised when a lock is held by someone else. */
export class LockHeldError extends Error {
  constructor(
    readonly path: string,
    readonly owner: LockOwner | undefined,
    readonly stale: boolean,
    message = stale
      ? `speech-multi lock ${path} is stale (owner pid ${owner?.pid ?? 'unknown'})`
      : `speech-multi lock ${path} is held by pid ${owner?.pid ?? 'unknown'}`,
  ) {
    super(message)
    this.name = stale ? 'LockStaleError' : 'LockHeldError'
  }
}

/** Options for acquiring a lock. */
export interface AcquireLockOptions {
  /** Human-readable purpose stored in the lock file. */
  readonly purpose?: string | undefined
  /** Extra JSON-safe facts stored beside the owner (providerId, dataRoot, ...). */
  readonly fields?: Readonly<Record<string, unknown>> | undefined
  /** Total time to wait for a live owner; zero makes a single attempt. */
  readonly waitMs?: number | undefined
  /** Poll interval while waiting. */
  readonly pollMs?: number | undefined
  /** Abort waiting and release nothing that was not acquired. */
  readonly signal?: AbortSignal | undefined
  /** What to do with a stale lock: clear it silently, or report it. */
  readonly stale?: 'clear' | 'error' | undefined
  /** Called whenever a live owner is observed while waiting. */
  readonly onWait?: ((owner: LockOwner | undefined) => void) | undefined
}

/** A lock this process owns. */
export class FileLock {
  constructor(
    readonly path: string,
    readonly owner: LockOwner,
  ) {}

  /**
   * Release the lock only when the file still names this owner.
   *
   * A stale lock may have been cleared and reacquired by another process while this owner was
   * alive but paused; deleting by path alone would then delete the new owner's lock.
   */
  async release(): Promise<void> {
    const current = await readLockFile(this.path)
    if (current.owner?.token !== this.owner.token) return
    await unlink(this.path).catch(() => undefined)
  }
}

/** Whether a pid is alive on this host. */
export function processAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM'
  }
}

/**
 * Read a lock file without modifying it.
 * @param path - lock file path.
 * @returns what the file contained.
 */
export async function readLockFile(path: string): Promise<LockRead> {
  let text: string
  try {
    text = await readFile(path, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return { missing: true, invalid: false }
    return { missing: false, invalid: true }
  }
  try {
    const parsed: unknown = JSON.parse(text)
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return { missing: false, invalid: true }
    const record = parsed as Record<string, unknown>
    if (typeof record.pid !== 'number' || !Number.isInteger(record.pid) || record.pid <= 0
      || typeof record.token !== 'string' || record.token.length === 0) {
      return { missing: false, invalid: true }
    }
    return { missing: false, invalid: false, owner: record as unknown as LockOwner }
  } catch {
    return { missing: false, invalid: true }
  }
}

/**
 * Whether an owner is still alive on this machine.
 * @param owner - parsed lock owner.
 * @returns true when the pid runs on this host.
 */
export function lockOwnerAlive(owner: LockOwner): boolean {
  if (owner.host !== hostname()) return false
  if (!processAlive(owner.pid)) return false
  if (process.platform === 'linux' && typeof owner.command === 'string' && owner.command.length > 0) {
    try {
      const raw = readFileSync(`/proc/${owner.pid}/cmdline`, 'utf8').split('\0').join(' ')
      if (!raw.includes(owner.command)) return false
    } catch (error) {
      // A process that vanished between kill(0) and the read is dead. Any other read failure must
      // not make a live lock look stale.
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') return false
    }
  }
  return true
}

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted === true) return Promise.reject(signal.reason instanceof Error ? signal.reason : new Error('speech-multi lock wait cancelled'))
  return new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', abort)
      resolve()
    }, ms)
    const abort = (): void => {
      clearTimeout(timer)
      reject(signal?.reason instanceof Error ? signal.reason : new Error('speech-multi lock wait cancelled'))
    }
    signal?.addEventListener('abort', abort, { once: true })
  })
}

/**
 * Remove a lock file only when it still matches what the caller observed.
 *
 * A separate short-lived directory serializes stale reapers: without it two processes could both
 * read the same dead owner and one could unlink the fresh lock the other had just created. The
 * directory is only held for the read-verify-unlink step; a crashed reaper is discarded after a
 * few seconds.
 */
async function clearStaleLock(path: string, matches: (read: LockRead) => boolean): Promise<void> {
  const reaper = `${path}.reap`
  const deadline = Date.now() + 5_000
  for (;;) {
    try {
      await mkdir(reaper)
      try {
        const current = await readLockFile(path)
        if (matches(current)) await unlink(path).catch(() => undefined)
      } finally {
        await rmdir(reaper).catch(() => undefined)
      }
      return
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
      const info = await stat(reaper).catch(() => undefined)
      if (info !== undefined && Date.now() - info.mtimeMs > 5_000) {
        await rmdir(reaper).catch(() => undefined)
      } else if (Date.now() >= deadline) {
        return
      } else {
        await sleep(10)
      }
    }
  }
}

/**
 * Acquire a lock file, waiting for a live owner when asked.
 * @param path - absolute lock path; the parent directory must exist.
 * @param options - purpose, wait policy and cancellation.
 * @returns the owned lock.
 * @throws LockHeldError when a live lock outlives the wait, or a stale lock is reported.
 */
export async function acquireFileLock(path: string, options: AcquireLockOptions = {}): Promise<FileLock> {
  const waitMs = options.waitMs ?? 0
  const pollMs = options.pollMs ?? 25
  const stalePolicy = options.stale ?? 'clear'
  const started = Date.now()
  let invalidSince: number | undefined
  for (;;) {
    options.signal?.throwIfAborted()
    try {
      const handle = await open(path, 'wx', 0o600)
      const owner: LockOwner = {
        ...options.fields,
        pid: process.pid,
        host: hostname(),
        startedAt: Date.now(),
        token: randomBytes(16).toString('hex'),
        ...process.argv[1] === undefined ? {} : { command: basename(process.argv[1]) },
        ...options.purpose === undefined ? {} : { purpose: options.purpose },
      }
      try {
        await handle.writeFile(JSON.stringify(owner), 'utf8')
        await handle.close()
      } catch (error) {
        await handle.close().catch(() => undefined)
        await unlink(path).catch(() => undefined)
        throw error
      }
      return new FileLock(path, owner)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
    }

    const read = await readLockFile(path)
    if (read.missing) continue
    const owner = read.owner
    if (owner === undefined || read.invalid) {
      // A writer may have created the file but not finished writing it. Give it a short grace,
      // then treat a persistently malformed file as stale so a broken lock cannot hang a waiter.
      invalidSince ??= Date.now()
      if (Date.now() - invalidSince >= 1_000) {
        if (stalePolicy === 'error') {
          throw new LockHeldError(path, undefined, true, `speech-multi lock ${path} is unreadable or incomplete`)
        }
        await clearStaleLock(path, (current) => current.invalid || current.missing)
        invalidSince = undefined
        continue
      }
      // Wait out the writer's grace even for waitMs=0 callers: an empty lock file is usually a
      // crash between open('wx') and the owner write, not a lock anyone can act on yet.
      await sleep(pollMs, options.signal)
      continue
    }
    invalidSince = undefined
    if (!lockOwnerAlive(owner)) {
      if (stalePolicy === 'error') throw new LockHeldError(path, owner, true)
      // Only clear the exact owner observed; another process may have replaced it meanwhile.
      await clearStaleLock(path, (current) => current.owner?.token === owner.token)
      continue
    }
    options.onWait?.(owner)
    if (Date.now() - started >= waitMs) throw new LockHeldError(path, owner, false)
    await sleep(pollMs, options.signal)
  }
}
