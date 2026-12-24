import type { Config } from '../config.ts';
import type { MimoPaths } from './spec.ts';
/** Where a resident CrispASR server listens and what it serves. */
export interface CrispServerOptions {
    /** Path to the CrispASR executable, ideally the GPU build. */
    readonly binary: string;
    /** Main model and audio-tokenizer GGUF paths, used by the MiMo argument list. */
    readonly paths?: MimoPaths | undefined;
    /** CPU threads used for the audio tokenizer and prompt work. */
    readonly threads: number;
    /** Library path the runtime needs; supplied by the caller, which knows the platform. */
    readonly environment?: Record<string, string> | undefined;
    /** Receives diagnostic lines; the caller decides where they go. */
    readonly onLog?: ((line: string) => void) | undefined;
    /** Complete argument list after the executable; overrides the MiMo-specific default. */
    readonly arguments?: ((port: number) => string[]) | undefined;
    /** Chunk length sent with each request; defaults to MiMo's 30-second slices. */
    readonly chunkSeconds?: number | undefined;
    /** Chunk overlap sent with each request; defaults to zero. */
    readonly chunkOverlap?: number | undefined;
    /** Called after the process is gone; GPU providers release their memory reservation here. */
    readonly onStopped?: (() => void | Promise<void>) | undefined;
}
/**
 * Build the arguments for one resident MiMo server.
 *
 * `--no-warmup` avoids the known Vulkan warmup hang; the first recorded request pays the warmup
 * cost instead, which is acceptable because the model itself stays loaded for subsequent requests.
 * `--max-new-tokens` is explicit because the OpenAI-compatible endpoint does not forward the
 * per-request generation limit to the MiMo backend.
 * @param paths - CrispASR and model paths.
 * @param port - loopback port to listen on.
 * @param threads - CPU threads.
 * @returns arguments after the executable name.
 */
export declare function serverArguments(paths: MimoPaths, port: number, threads: number): string[];
/**
 * Add the runtime directory to the loader path so shared libraries next to the executable are
 * found without an installation step.
 * @param binary - CrispASR executable path.
 * @returns environment additions.
 */
export declare function runtimeEnvironment(binary: string, config?: Pick<Config, 'gpuRuntimeDir' | 'gpuToolchainRoot'> | undefined): Record<string, string>;
/**
 * Extract the transcript from CrispASR's OpenAI-compatible JSON response.
 * @param payload - parsed response body.
 * @returns the transcript, or an empty string when the server omitted it.
 * @throws when the response is not an object with an optional string `text`.
 */
export declare function transcriptionText(payload: unknown): string;
/** One resident CrispASR server. */
export declare class CrispServer {
    private readonly options;
    private child;
    private portNumber;
    /** Start in progress, shared by every caller that arrives while it runs. */
    private starting;
    private tail;
    constructor(options: CrispServerOptions);
    /**
     * Build the arguments for one server start, preferring an explicit provider-specific list.
     * @param port - loopback port to listen on.
     * @returns arguments after the executable name.
     */
    private argumentList;
    /** @returns the port it listens on, when running. */
    get port(): number | undefined;
    /** @returns the process id, when running. */
    get pid(): number | undefined;
    /** @returns true while the process is alive. */
    get running(): boolean;
    /**
     * Start the server and wait until it accepts requests.
     * @param signal - cancellation.
     * @returns the port it listens on.
     * @throws when the process exits, cannot start, or never becomes ready.
     */
    start(signal: AbortSignal): Promise<number>;
    /**
     * Spawn the process and wait for it to answer its health endpoint.
     * @param signal - cancellation.
     * @returns the port it listens on.
     */
    private spawn;
    /**
     * Transcribe one recording over the OpenAI-compatible HTTP endpoint.
     *
     * Long recordings keep CrispASR's 30-second slices, but with `chunk_overlap=0`. MiMo's backend
     * does not return token or word timestamps, so the generic overlap-save dedup cannot trim the
     * text repeated at each 3-second seam. Zero overlap avoids those repeats. A single unchunked
     * pass is not a substitute: on a two-minute recording it either stops early or starts repeating.
     * @param audio - WAV bytes.
     * @param signal - cancellation.
     * @param language - provider language hint.
     * @returns the transcript.
     * @throws when the server is not running or answers with an error.
     */
    transcribe(audio: Uint8Array, signal: AbortSignal, language: string): Promise<string>;
    /**
     * Probe the server without running a transcription.
     * @param signal - cancellation.
     * @throws when the server does not answer healthily.
     */
    ping(signal: AbortSignal): Promise<void>;
    /**
     * Stop the process and release its memory.
     *
     * Terminates politely first, then escalates if it ignores SIGTERM. A server whose spawn failed
     * has no pid and is simply forgotten.
     */
    stop(): Promise<void>;
}
