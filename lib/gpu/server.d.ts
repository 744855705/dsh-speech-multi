import type { GpuFilePaths } from './files.ts';
import { type GpuInferenceProtocol } from './spec.ts';
import type { ServerTuning } from './platform.ts';
/** Where a resident server listens. */
export interface ServerOptions {
    /** Path to `llama-server` inside the built tree. */
    readonly binary: string;
    /** Model and audio tower. */
    readonly files: GpuFilePaths;
    /** Wire protocol the runtime serves; omitted keeps the Qwen3 completion path. */
    readonly protocol?: GpuInferenceProtocol | undefined;
    /** CPU threads for the audio tower and prompt work. */
    readonly threads: number;
    /** Library path the runtime needs; supplied by the caller, which knows the platform. */
    readonly environment?: Record<string, string> | undefined;
    /** Receives diagnostic lines; the caller decides where they go. */
    readonly onLog?: ((line: string) => void) | undefined;
    /** Terms to bias towards; already trimmed to the prompt limit by the caller. */
    readonly hotwords?: readonly string[] | undefined;
    /** Driver-specific arguments; absent means the defaults are fine. */
    readonly tuning?: ServerTuning | undefined;
    /** Called after the process is gone; providers release their memory reservation here. */
    readonly onStopped?: (() => void | Promise<void>) | undefined;
}
/**
 * Build the prompt that carries a recording.
 *
 * The transcription endpoint builds its prompt internally and has nowhere to put a system message,
 * which is why hotwords were silently ignored on this path. The completion endpoint takes the whole
 * prompt, so the terms go where the model was trained to read them.
 * @param marker - the server's media marker, read from its properties.
 * @param hotwords - terms to bias towards.
 * @returns the prompt string, ending where the answer begins.
 */
export declare function audioPrompt(marker: string, hotwords: readonly string[]): string;
/**
 * Ask the kernel for a free loopback port in the high range.
 *
 * Binding port zero lets the kernel pick, but the server needs a number in advance, so a throwaway
 * listener finds one and is closed again. The race that leaves is handled by the start retry.
 * @returns a free loopback port, as the operating system allocates it.
 */
export declare function freePort(): Promise<number>;
/**
 * Wait until the server reports itself healthy, cancelling immediately if `signal` aborts.
 *
 * The listener accepts connections well before the weights are on the device: `/health` answers 503
 * while the model loads, so a plain TCP probe would hand a request to a server that cannot serve it.
 * @param port - port to probe.
 * @param deadline - epoch milliseconds after which the wait fails.
 * @param signal - optional caller cancellation.
 * @returns true when the server answered 200 before the deadline.
 */
export declare function waitServerReady(port: number, deadline: number, signal?: AbortSignal | undefined): Promise<boolean>;
/** One resident model server. */
export declare class LlamaServer {
    private readonly options;
    private child;
    private portNumber;
    /** Start in progress, shared by every caller that arrives while it runs. */
    private starting;
    /** Marker the server substitutes with the audio; its value is random per process. */
    private marker;
    private tail;
    constructor(options: ServerOptions);
    /** The protocol this server speaks; callers that predate Cohere keep the Qwen3 path. */
    private get protocol();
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
     * @throws when the process exits, or never becomes ready.
     */
    start(signal: AbortSignal): Promise<number>;
    /**
     * Spawn the process and wait for it to answer.
     * @param signal - cancellation.
     * @returns the port it listens on.
     */
    private spawn;
    /**
     * Transcribe one recording over the HTTP API.
     * @param audio - WAV bytes.
     * @param signal - cancellation.
     * @returns the transcript.
     * @throws when the server is not running or answers with an error.
     */
    transcribe(audio: Uint8Array, signal: AbortSignal, maxTokens?: number, hotwords?: readonly string[], language?: string | undefined): Promise<string>;
    /**
     * Send one minimal completion, purely to keep the device busy.
     *
     * On the Intel Mac Metal path the driver reclaims an idle model within about five seconds, and the
     * next recording then pays around a second to put the weights back. One token costs milliseconds
     * and keeps them resident. The answer is discarded: nothing here is a transcription.
     * @param signal - cancellation.
     * @throws when the server does not answer, so a caller can stop trying.
     */
    ping(signal: AbortSignal): Promise<void>;
    /**
     * Stop the process and release its memory.
     *
     * Terminates politely first: llama.cpp frees the device buffers on SIGTERM, and a forced kill
     * would leave the driver reclaiming them on its own schedule.
     */
    stop(): Promise<void>;
}
