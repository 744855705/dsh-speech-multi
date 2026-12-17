/** One provider's held GPU memory. */
export interface VramReservationEntry {
    readonly id: string;
    readonly providerId: string;
    readonly bytes: number;
    readonly pid: number;
    readonly startedAt: number;
}
/** Raised when a provider's measured footprint does not fit beside the live reservations. */
export declare class InsufficientVramError extends Error {
    readonly providerId: string;
    readonly neededBytes: number;
    readonly availableBytes: number;
    readonly holders: readonly VramReservationEntry[];
    readonly code = "insufficient-vram";
    constructor(providerId: string, neededBytes: number, availableBytes: number, holders: readonly VramReservationEntry[]);
}
/** Directory holding GPU coordination state. */
export declare function gpuStateDirectory(dataRoot: string): string;
/** Absolute path of the reservation ledger. */
export declare function vramLedgerPath(dataRoot: string): string;
/**
 * Read the currently live reservations.
 * @param dataRoot - shared data directory.
 * @returns live entries.
 */
export declare function readVramReservations(dataRoot: string): Promise<VramReservationEntry[]>;
/**
 * Reserve GPU memory for one provider, atomically against every other process.
 * @param dataRoot - shared data directory.
 * @param input - provider id, measured bytes, device capacity, and optional pid for tests.
 * @returns an idempotent release function.
 * @throws InsufficientVramError when the reservation does not fit.
 */
export declare function reserveVram(dataRoot: string, input: {
    readonly providerId: string;
    readonly bytes: number;
    readonly capacityBytes: number;
    readonly pid?: number | undefined;
}): Promise<{
    readonly entry: VramReservationEntry;
    readonly release: () => Promise<void>;
}>;
/**
 * Drop every reservation owned by one provider/process.
 * Detached server stops use this when there is no reservation handle stored.
 * @param dataRoot - shared data directory.
 * @param providerId - provider whose server stopped.
 * @param pid - owner pid; defaults to this process.
 */
export declare function releaseVram(dataRoot: string, providerId: string, pid?: number): Promise<void>;
/** Result of a read-only admission pre-check. */
export interface VramPrecheckResult {
    readonly fits: boolean;
    readonly neededBytes: number;
    readonly availableBytes: number;
    readonly holders: readonly VramReservationEntry[];
}
/**
 * Check whether a provider's footprint fits beside the other live reservations.
 * @param dataRoot - shared data directory.
 * @param providerId - provider being checked.
 * @param neededBytes - its measured resident footprint.
 * @param capacityBytes - usable device memory.
 * @returns the decision and who holds the differing memory.
 */
export declare function precheckVram(dataRoot: string, providerId: string, neededBytes: number, capacityBytes: number): Promise<VramPrecheckResult>;
/**
 * Read a provider's live reservation, if any.
 * @param dataRoot - shared data directory.
 * @param providerId - provider id.
 * @returns the entry or undefined.
 */
export declare function vramReservationOf(dataRoot: string, providerId: string): Promise<VramReservationEntry | undefined>;
