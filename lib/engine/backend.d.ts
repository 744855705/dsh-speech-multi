/** Options for starting one provider backend. */
export interface StartBackendOptions {
    readonly dataRoot: string;
    readonly providerId: string;
    readonly platform?: NodeJS.Platform | undefined;
    /** Called after the backend has fully closed; the entry uses it to end the process. */
    readonly onClosed?: (() => void) | undefined;
}
/** A running backend, mostly for the entry point and tests. */
export interface RunningBackend {
    readonly providerId: string;
    readonly lockPath: string;
    readonly address: string;
    close(): Promise<void>;
}
/**
 * Start the backend for one provider.
 *
 * Returns undefined when another live backend already owns the provider; the caller should then
 * simply exit and let clients connect to the winner.
 * @param options - data root, provider id and optional platform/close hook.
 * @returns the running backend, or undefined when a live instance already owns the lock.
 */
export declare function startBackend(options: StartBackendOptions): Promise<RunningBackend | undefined>;
