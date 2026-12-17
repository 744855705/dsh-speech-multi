/**
 * Cross-process GPU memory reservations.
 *
 * A provider reserves its measured resident footprint before loading its model. The reservation
 * is written under a file lock, so two clients cannot both pass the same free-memory check and
 * then overcommit the card. Entries belonging to dead processes are ignored and pruned.
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { randomBytes } from 'node:crypto';
import { acquireFileLock, processAlive } from "./file-lock.js";
import { readJsonState, writeJsonState } from "./state-file.js";
/** Raised when a provider's measured footprint does not fit beside the live reservations. */
export class InsufficientVramError extends Error {
    providerId;
    neededBytes;
    availableBytes;
    holders;
    code = 'insufficient-vram';
    constructor(providerId, neededBytes, availableBytes, holders) {
        const who = holders.length === 0
            ? 'no other resident provider'
            : holders.map((entry) => `${entry.providerId} (pid ${entry.pid}, ${(entry.bytes / 1e9).toFixed(1)} GB)`).join(', ');
        super(`speech-multi insufficient GPU memory for ${providerId}: needs ${(neededBytes / 1e9).toFixed(1)} GB, ${(Math.max(0, availableBytes) / 1e9).toFixed(1)} GB available; held by ${who}`);
        this.providerId = providerId;
        this.neededBytes = neededBytes;
        this.availableBytes = availableBytes;
        this.holders = holders;
        this.name = 'InsufficientVramError';
    }
}
/** Directory holding GPU coordination state. */
export function gpuStateDirectory(dataRoot) {
    return join(dataRoot, 'gpu');
}
/** Absolute path of the reservation ledger. */
export function vramLedgerPath(dataRoot) {
    return join(gpuStateDirectory(dataRoot), 'vram-ledger.json');
}
function vramLockPath(dataRoot) {
    return join(gpuStateDirectory(dataRoot), 'vram-ledger.lock');
}
async function withLedgerLock(dataRoot, run) {
    await mkdir(gpuStateDirectory(dataRoot), { recursive: true });
    const lock = await acquireFileLock(vramLockPath(dataRoot), {
        purpose: 'gpu-vram-ledger',
        waitMs: 15_000,
        pollMs: 20,
        stale: 'clear',
    });
    try {
        return await run();
    }
    finally {
        await lock.release();
    }
}
async function readEntries(dataRoot) {
    const file = await readJsonState(vramLedgerPath(dataRoot));
    if (file === undefined || file.version !== 1 || !Array.isArray(file.entries))
        return [];
    return file.entries.filter((entry) => typeof entry === 'object' && entry !== null
        && typeof entry.id === 'string'
        && typeof entry.providerId === 'string'
        && Number.isFinite(entry.bytes) && entry.bytes > 0
        && Number.isInteger(entry.pid) && entry.pid > 0);
}
function liveEntries(entries) {
    return entries.filter((entry) => processAlive(entry.pid));
}
/**
 * Read the currently live reservations.
 * @param dataRoot - shared data directory.
 * @returns live entries.
 */
export async function readVramReservations(dataRoot) {
    return liveEntries(await readEntries(dataRoot));
}
/**
 * Reserve GPU memory for one provider, atomically against every other process.
 * @param dataRoot - shared data directory.
 * @param input - provider id, measured bytes, device capacity, and optional pid for tests.
 * @returns an idempotent release function.
 * @throws InsufficientVramError when the reservation does not fit.
 */
export async function reserveVram(dataRoot, input) {
    if (!Number.isFinite(input.bytes) || input.bytes <= 0)
        throw new Error('speech-multi GPU reservation must be positive');
    if (!Number.isFinite(input.capacityBytes) || input.capacityBytes <= 0)
        throw new Error('speech-multi GPU capacity is unavailable');
    return await withLedgerLock(dataRoot, async () => {
        const entries = liveEntries(await readEntries(dataRoot));
        const ownPid = input.pid ?? process.pid;
        // A provider has one backend; refreshing the same provider/pid replaces its old entry rather
        // than counting it twice.
        const others = entries.filter((entry) => !(entry.providerId === input.providerId && entry.pid === ownPid));
        const used = others.reduce((sum, entry) => sum + entry.bytes, 0);
        const available = input.capacityBytes - used;
        if (input.bytes > available) {
            throw new InsufficientVramError(input.providerId, input.bytes, available, others);
        }
        const entry = {
            id: randomBytes(12).toString('hex'),
            providerId: input.providerId,
            bytes: input.bytes,
            pid: ownPid,
            startedAt: Date.now(),
        };
        await writeJsonState(vramLedgerPath(dataRoot), { version: 1, entries: [...others, entry] });
        let released = false;
        return {
            entry,
            release: async () => {
                if (released)
                    return;
                released = true;
                await withLedgerLock(dataRoot, async () => {
                    const current = liveEntries(await readEntries(dataRoot));
                    const kept = current.filter((item) => item.id !== entry.id);
                    if (kept.length !== current.length) {
                        await writeJsonState(vramLedgerPath(dataRoot), { version: 1, entries: kept });
                    }
                });
            },
        };
    });
}
/**
 * Drop every reservation owned by one provider/process.
 * Detached server stops use this when there is no reservation handle stored.
 * @param dataRoot - shared data directory.
 * @param providerId - provider whose server stopped.
 * @param pid - owner pid; defaults to this process.
 */
export async function releaseVram(dataRoot, providerId, pid = process.pid) {
    await withLedgerLock(dataRoot, async () => {
        const current = await readEntries(dataRoot);
        const kept = current.filter((entry) => !(entry.providerId === providerId && entry.pid === pid));
        if (kept.length !== current.length) {
            await writeJsonState(vramLedgerPath(dataRoot), { version: 1, entries: liveEntries(kept) });
        }
    }).catch(() => undefined);
}
/**
 * Check whether a provider's footprint fits beside the other live reservations.
 * @param dataRoot - shared data directory.
 * @param providerId - provider being checked.
 * @param neededBytes - its measured resident footprint.
 * @param capacityBytes - usable device memory.
 * @returns the decision and who holds the differing memory.
 */
export async function precheckVram(dataRoot, providerId, neededBytes, capacityBytes) {
    const entries = await readVramReservations(dataRoot);
    const holders = entries.filter((entry) => entry.providerId !== providerId);
    const used = holders.reduce((sum, entry) => sum + entry.bytes, 0);
    const available = capacityBytes - used;
    return { fits: neededBytes <= available, neededBytes, availableBytes: available, holders };
}
/**
 * Read a provider's live reservation, if any.
 * @param dataRoot - shared data directory.
 * @param providerId - provider id.
 * @returns the entry or undefined.
 */
export async function vramReservationOf(dataRoot, providerId) {
    const entries = await readVramReservations(dataRoot);
    return entries.find((entry) => entry.providerId === providerId);
}
//# sourceMappingURL=gpu-ledger.js.map