import type { Readable, Writable } from 'node:stream';
interface CollectedSpec {
    readonly maxBytes: number;
    readonly spill?: {
        readonly maxBytes: number;
    } | undefined;
}
interface SpawnStdio {
    readonly stdin: 'ignore' | 'pipe' | {
        readonly data: string;
    };
    readonly stdout: 'pipe' | 'inherit' | CollectedSpec;
    readonly stderr: 'pipe' | 'inherit' | CollectedSpec;
    readonly control?: 'pipe' | undefined;
}
interface SpawnSpec {
    readonly argv: readonly string[];
    readonly cwd: string;
    readonly stdio: SpawnStdio;
    readonly graceMs: number;
    readonly signal?: AbortSignal | undefined;
    readonly env?: NodeJS.ProcessEnv | undefined;
}
interface Outcome {
    readonly exitCode: number | null;
    readonly signal: NodeJS.Signals | null;
}
interface OutputRead {
    readonly text: string;
    readonly nextOffset: number;
    readonly lossy: boolean;
}
interface OutputReader {
    readFrom(offset: number): OutputRead;
}
interface Handle {
    readonly stdin: Writable | undefined;
    readonly stdout: Readable | undefined;
    readonly stderr: Readable | undefined;
    readonly control: undefined;
    readonly collected: {
        readonly stdout?: OutputReader | undefined;
        readonly stderr?: OutputReader | undefined;
    };
    readonly done: Promise<Outcome>;
    terminate(): void;
    waitForExit(signal?: AbortSignal): Promise<boolean>;
}
/**
 * Spawn one child process with the handle shape the worker provider expects.
 * @param spec - fully specified argv, cwd and stdio.
 * @returns a live handle.
 */
export declare function spawnStandalone(spec: SpawnSpec): Handle;
/** Minimal logger shape accepted by the engine providers. */
export interface EngineLogger {
    info(message: string): void;
    warn(message: string, error?: unknown): void;
    debug?(message: string): void;
}
/**
 * Build the Context-shaped object the existing providers expect.
 * @param logger - where provider diagnostics go.
 * @returns object with `logger` and `subprocess.spawn`.
 */
export declare function standaloneContext(logger: EngineLogger): {
    logger: EngineLogger;
    subprocess: {
        spawn: (spec: SpawnSpec) => Handle;
    };
};
export {};
