/** Identity written into a lock file. */
export interface LockOwner {
    readonly pid: number;
    readonly host: string;
    readonly startedAt: number;
    readonly token: string;
    readonly purpose?: string;
    readonly [key: string]: unknown;
}
/** What a reader found in a lock file. */
export interface LockRead {
    readonly missing: boolean;
    readonly owner?: LockOwner | undefined;
    readonly invalid: boolean;
}
/** Raised when a lock is held by someone else. */
export declare class LockHeldError extends Error {
    readonly path: string;
    readonly owner: LockOwner | undefined;
    readonly stale: boolean;
    constructor(path: string, owner: LockOwner | undefined, stale: boolean, message?: string);
}
/** Options for acquiring a lock. */
export interface AcquireLockOptions {
    /** Human-readable purpose stored in the lock file. */
    readonly purpose?: string | undefined;
    /** Extra JSON-safe facts stored beside the owner (providerId, dataRoot, ...). */
    readonly fields?: Readonly<Record<string, unknown>> | undefined;
    /** Total time to wait for a live owner; zero makes a single attempt. */
    readonly waitMs?: number | undefined;
    /** Poll interval while waiting. */
    readonly pollMs?: number | undefined;
    /** Abort waiting and release nothing that was not acquired. */
    readonly signal?: AbortSignal | undefined;
    /** What to do with a stale lock: clear it silently, or report it. */
    readonly stale?: 'clear' | 'error' | undefined;
    /** Called whenever a live owner is observed while waiting. */
    readonly onWait?: ((owner: LockOwner | undefined) => void) | undefined;
}
/** A lock this process owns. */
export declare class FileLock {
    readonly path: string;
    readonly owner: LockOwner;
    constructor(path: string, owner: LockOwner);
    /**
     * Release the lock only when the file still names this owner.
     *
     * A stale lock may have been cleared and reacquired by another process while this owner was
     * alive but paused; deleting by path alone would then delete the new owner's lock.
     */
    release(): Promise<void>;
}
/** Whether a pid is alive on this host. */
export declare function processAlive(pid: number): boolean;
/**
 * Read a lock file without modifying it.
 * @param path - lock file path.
 * @returns what the file contained.
 */
export declare function readLockFile(path: string): Promise<LockRead>;
/**
 * Whether an owner is still alive on this machine.
 * @param owner - parsed lock owner.
 * @returns true when the pid runs on this host.
 */
export declare function lockOwnerAlive(owner: LockOwner): boolean;
/**
 * Acquire a lock file, waiting for a live owner when asked.
 * @param path - absolute lock path; the parent directory must exist.
 * @param options - purpose, wait policy and cancellation.
 * @returns the owned lock.
 * @throws LockHeldError when a live lock outlives the wait, or a stale lock is reported.
 */
export declare function acquireFileLock(path: string, options?: AcquireLockOptions): Promise<FileLock>;
