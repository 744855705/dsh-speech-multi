/** One server the plugin started. */
export interface ServerRecord {
    /** Process id it was started with. */
    readonly pid: number;
    /** Port it listens on. */
    readonly port: number;
    /** Model it serves. */
    readonly providerId: string;
}
/**
 * Path of the ledger for one data root.
 * @param dataRoot - plugin data directory.
 * @returns the absolute path.
 */
export declare function ledgerPath(dataRoot: string): string;
/**
 * Read the ledger, tolerating a missing or damaged file.
 * @param dataRoot - plugin data directory.
 * @returns the recorded servers; empty when there is no usable record.
 */
export declare function readLedger(dataRoot: string): Promise<ServerRecord[]>;
/**
 * Replace the ledger.
 * @param dataRoot - plugin data directory.
 * @param servers - what is running now.
 */
export declare function writeLedger(dataRoot: string, servers: readonly ServerRecord[]): Promise<void>;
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
export declare function updateLedgerProvider(dataRoot: string, providerId: string, servers: readonly ServerRecord[]): Promise<void>;
/**
 * Read the command line of a live process.
 * @param pid - process id.
 * @returns the command line, or undefined when the process is gone or unreadable.
 */
export declare function commandLine(pid: number): string | undefined;
/**
 * Decide whether a recorded process is one of ours.
 *
 * A recycled process id would otherwise take the signal, so the command line must still look like
 * the runtime we start and must still point at the same data root.
 * @param record - what the ledger says.
 * @param dataRoot - plugin data directory.
 * @returns true when the process is the server recorded there.
 */
export declare function looksLikeOurServer(record: ServerRecord, dataRoot: string): boolean;
/**
 * Signal a process, escalating only if it ignores the polite request.
 * @param pid - process id.
 * @param waitMs - how long to give it before escalating.
 * @returns true when it is gone.
 */
export declare function terminate(pid: number, waitMs?: number): Promise<boolean>;
/**
 * Stop whatever a previous run left behind.
 *
 * Only processes whose command line still matches the recorded server are signalled, so a reused
 * process id cannot take a stranger's process down with it.
 * @param dataRoot - plugin data directory.
 * @returns the process ids that were stopped.
 */
export declare function cleanupOrphans(dataRoot: string): Promise<number[]>;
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
export declare function cleanupOrphansForProvider(dataRoot: string, providerId: string): Promise<number[]>;
