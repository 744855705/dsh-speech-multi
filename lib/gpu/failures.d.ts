/** One recorded failure. */
export interface RecordedFailure {
    /** When it happened, in ISO 8601. */
    readonly at: string;
    /** Provider that failed. */
    readonly providerId: string;
    /** Message as the user saw it. */
    readonly message: string;
}
/**
 * Path of the failure record for one data root.
 * @param dataRoot - plugin data directory.
 * @returns the absolute path.
 */
export declare function failurePath(dataRoot: string): string;
/**
 * Record why a preparation failed.
 *
 * Best effort: a failure to write this must never replace the failure being reported.
 * @param dataRoot - plugin data directory.
 * @param providerId - provider that failed.
 * @param message - message shown to the user.
 */
export declare function recordFailure(dataRoot: string, providerId: string, message: string): Promise<void>;
