/**
 * Preparation locks: one download/compile per shared resource.
 *
 * A provider performs its own preparation, but two providers can share a runtime, a model
 * archive, or the VAD bundle. A lock file named after the resource makes the second preparer wait
 * and report that someone is already preparing it. Stale locks are identified but never cleared
 * automatically: the IME offers an explicit, twice-confirmed clear button for those.
 */
import { mkdir, readdir, unlink } from 'node:fs/promises';
import { join } from 'node:path';
import { acquireFileLock, lockOwnerAlive, readLockFile } from "./file-lock.js";
/**
 * Validate a lock-resource name so it cannot escape the lock directory.
 * @param name - resource name chosen by the engine.
 * @returns the same name.
 */
export function checkPrepareLockName(name) {
    if (!/^[A-Za-z0-9][A-Za-z0-9._-]*$/u.test(name) || name.includes('..')) {
        throw new Error(`speech-multi invalid preparation lock name: ${name}`);
    }
    return name;
}
/** Directory holding preparation locks for one data root. */
export function prepareLockDirectory(dataRoot) {
    return join(dataRoot, 'locks');
}
/**
 * Path of one preparation lock.
 * @param dataRoot - data directory.
 * @param name - resource name.
 * @returns the absolute lock path.
 */
export function prepareLockPath(dataRoot, name) {
    return join(prepareLockDirectory(dataRoot), `${checkPrepareLockName(name)}.lock`);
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
export async function acquirePrepareLock(dataRoot, name, options = {}) {
    await mkdir(prepareLockDirectory(dataRoot), { recursive: true });
    const path = prepareLockPath(dataRoot, name);
    return await acquireFileLock(path, {
        purpose: options.purpose ?? name,
        fields: options.fields,
        waitMs: Number.POSITIVE_INFINITY,
        pollMs: options.pollMs ?? 200,
        signal: options.signal,
        stale: 'error',
        onWait: (owner) => {
            options.onWaiting?.(owner, path);
        },
    });
}
/**
 * List every preparation lock, including stale ones.
 * @param dataRoot - data directory.
 * @returns lock views sorted by name.
 */
export async function listPrepareLocks(dataRoot) {
    let entries;
    try {
        entries = await readdir(prepareLockDirectory(dataRoot));
    }
    catch (error) {
        if (error.code === 'ENOENT')
            return [];
        throw error;
    }
    const views = [];
    for (const file of entries.filter((entry) => entry.endsWith('.lock')).sort()) {
        const name = file.slice(0, -'.lock'.length);
        const path = join(prepareLockDirectory(dataRoot), file);
        const read = await readLockFile(path);
        if (read.missing)
            continue;
        const owner = read.owner;
        const alive = owner === undefined ? false : lockOwnerAlive(owner);
        views.push({
            name,
            path,
            ...owner === undefined ? {} : { owner },
            stale: owner === undefined || read.invalid || !alive,
            ...owner?.purpose === undefined ? {} : { purpose: owner.purpose },
        });
    }
    return views;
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
export async function clearPrepareLock(dataRoot, name) {
    const path = prepareLockPath(dataRoot, name);
    try {
        await unlink(path);
        return true;
    }
    catch (error) {
        if (error.code === 'ENOENT')
            return false;
        throw error;
    }
}
//# sourceMappingURL=prepare-lock.js.map