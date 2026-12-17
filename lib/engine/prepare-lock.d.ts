import { type FileLock, type LockOwner } from './file-lock.ts';
/** Inputs for starting a preparation under a lock. */
export interface PrepareLockOptions {
    /** Human-readable purpose shown to clients while waiting. */
    readonly purpose?: string | undefined;
    /** Extra lock metadata such as the provider or archive being prepared. */
    readonly fields?: Readonly<Record<string, unknown>> | undefined;
    /** Abort waiting. */
    readonly signal?: AbortSignal | undefined;
    /** Called repeatedly while another live preparer owns the lock. */
    readonly onWaiting?: ((owner: LockOwner | undefined, path: string) => void) | undefined;
    /** Poll interval; mostly for tests. */
    readonly pollMs?: number | undefined;
}
/** One preparation lock, as reported to a client. */
export interface PrepareLockView {
    readonly name: string;
    readonly path: string;
    readonly owner?: LockOwner | undefined;
    readonly stale: boolean;
    readonly purpose?: string | undefined;
}
/**
 * Validate a lock-resource name so it cannot escape the lock directory.
 * @param name - resource name chosen by the engine.
 * @returns the same name.
 */
export declare function checkPrepareLockName(name: string): string;
/** Directory holding preparation locks for one data root. */
export declare function prepareLockDirectory(dataRoot: string): string;
/**
 * Path of one preparation lock.
 * @param dataRoot - data directory.
 * @param name - resource name.
 * @returns the absolute lock path.
 */
export declare function prepareLockPath(dataRoot: string, name: string): string;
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
export declare function acquirePrepareLock(dataRoot: string, name: string, options?: PrepareLockOptions): Promise<FileLock>;
/**
 * List every preparation lock, including stale ones.
 * @param dataRoot - data directory.
 * @returns lock views sorted by name.
 */
export declare function listPrepareLocks(dataRoot: string): Promise<PrepareLockView[]>;
/**
 * Remove a preparation lock on the user's explicit instruction.
 *
 * The engine cannot know whether a live preparation is still making progress, so it never calls
 * this itself; clients that show the clear action must confirm twice before reaching here.
 * @param dataRoot - data directory.
 * @param name - resource name.
 * @returns true when a lock file was removed.
 */
export declare function clearPrepareLock(dataRoot: string, name: string): Promise<boolean>;
