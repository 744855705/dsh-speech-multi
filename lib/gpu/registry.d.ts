/** How long a switch waits for the current request before giving up. */
export declare const SWITCH_WAIT_MS = 60000;
/** How long a model may sit unused before its memory is released. */
export declare const DEFAULT_IDLE_TIMEOUT_MS: number;
/**
 * What the registry needs from a resident model server, whether it is llama.cpp or CrispASR.
 * Keeping this structural lets every GPU-backed provider share the same residency, switching and
 * idle-release rules.
 */
export interface ResidentModelServer {
    readonly pid: number | undefined;
    readonly port: number | undefined;
    readonly running: boolean;
    stop(): Promise<void>;
    ping(signal: AbortSignal): Promise<void>;
}
/** A server the registry can stop without knowing which model it belongs to. */
export interface ResidentServer {
    readonly id: string;
    readonly server: ResidentModelServer;
}
/**
 * Write down what is running, so a crash cannot hide it.
 *
 * Called after a server starts as well as after it stops: only the start makes the pid and port
 * known, and without that record the next activation has nothing to clean up after a killed host.
 * @param dataRoot - plugin data directory.
 */
export declare function persistResidentServers(dataRoot: string): Promise<void>;
/**
 * Stop whatever holds the card.
 * @param dataRoot - plugin data directory.
 */
export declare function releaseAll(dataRoot: string): Promise<void>;
/**
 * Whether a keepalive loop is running, for tests and diagnostics.
 * @param dataRoot - plugin data directory.
 * @returns true when one is armed.
 */
export declare function keepAliveRunning(dataRoot: string): boolean;
/**
 * Mark a CPU provider as the one in use.
 *
 * The reported order matters: a CPU model cannot share the device, so the GPU runtime is stopped
 * immediately rather than left to idle out.
 * @param dataRoot - plugin data directory.
 * @returns after the card has been released.
 */
export declare function noteCpuUse(dataRoot: string): Promise<void>;
/**
 * Make one GPU model the resident one.
 *
 * The caller supplies a factory so the registry can stop the previous model before anything new is
 * loaded: starting first would need memory for both, which is exactly the situation this avoids.
 * @param dataRoot - plugin data directory.
 * @param id - provider id of the model being used.
 * @param create - builds the server for that model.
 * @param idleTimeoutMs - how long it may stay unused.
 * @returns the resident server.
 */
export declare function acquireGpu<S extends ResidentModelServer>(dataRoot: string, id: string, create: () => S, idleTimeoutMs: number, keepAliveSeconds?: number): Promise<S>;
/** A reserved model, released when the request finishes. */
export interface ServerLease<S extends ResidentModelServer = ResidentModelServer> {
    /** The resident server to talk to. */
    readonly server: S;
    /** Marks the request finished; idempotent. */
    release(): void;
}
/**
 * Reserve the resident model for one request.
 *
 * While reserved, the idle reclaimer leaves the model alone and a switch waits for it: stopping a
 * server mid-transcription turns a normal sentence into an error for whoever asked.
 * @param dataRoot - plugin data directory.
 * @param id - provider id of the model being used.
 * @param create - builds the server for that model.
 * @param idleTimeoutMs - how long it may stay unused once released.
 * @returns the lease.
 */
export declare function reserveGpu<S extends ResidentModelServer>(dataRoot: string, id: string, create: () => S, idleTimeoutMs: number, keepAliveSeconds?: number): Promise<ServerLease<S>>;
/**
 * Restart the idle countdown for the model in use.
 * @param dataRoot - plugin data directory.
 * @param idleTimeoutMs - how long it may stay unused.
 */
export declare function touchGpu(dataRoot: string, idleTimeoutMs: number): void;
/**
 * Stop everything this module started.
 * @param dataRoot - plugin data directory, or undefined for all of them.
 */
export declare function shutdownGpu(dataRoot?: string | undefined): Promise<void>;
/**
 * Report the resident model, for tests and diagnostics.
 * @param dataRoot - plugin data directory.
 * @returns the provider id, or undefined when nothing holds the card.
 */
export declare function activeGpu(dataRoot: string): string | undefined;
