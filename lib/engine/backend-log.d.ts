/** One log writer; writes are serialized so lines never interleave. */
export declare class BackendLogger {
    private readonly path;
    private readonly maxBytes;
    private queue;
    constructor(path: string, maxBytes: number);
    info(message: string): void;
    warn(message: string, error?: unknown): void;
    debug(message: string): void;
    /** Wait for already-queued writes to reach disk. */
    flush(): Promise<void>;
    private write;
}
/**
 * Read the tail of a backend log for a client-side startup error.
 * @param path - log file path.
 * @param bytes - maximum trailing bytes.
 * @returns the readable tail, or an empty string.
 */
export declare function logTail(path: string, bytes?: number): Promise<string>;
