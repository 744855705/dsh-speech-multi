import type { Context } from '@deepseek-ai/cordis';
import type { SpeechPreparation, SpeechPreparationOptions, SpeechPreparationState, SpeechProviderInfo, SpeechInput, Transcript } from '@deepseek-ai/dsh-experimental-speech-to-text/types';
import type { Config } from '../config.ts';
import { type XasrModelSpec } from './spec.ts';
/** Info the settings page renders for one X-ASR variant. */
export declare function xasrProviderInfo(spec: XasrModelSpec): SpeechProviderInfo;
/** One recognizer provider. */
export declare class XasrProvider implements SpeechPreparation {
    private readonly ctx;
    private readonly config;
    readonly spec: XasrModelSpec;
    private readonly maxRecordingSeconds;
    private state;
    private readonly listeners;
    private readonly lifetime;
    private tail;
    private pending;
    private idle;
    /** Resident server for the CPU variant; GPU servers live in the shared GPU registry. */
    private cpuServer;
    constructor(ctx: Context, config: Config, spec: XasrModelSpec, maxRecordingSeconds: number);
    /** @returns the current Host-owned preparation state. */
    snapshot(): SpeechPreparationState;
    /** @param listener - invalidation callback. @returns its disposer. */
    subscribe(listener: () => void): () => void;
    private publish;
    /** Local files this provider needs. */
    private missing;
    /** Inspect local files without downloading or starting a process. */
    inspect(): void;
    /**
     * Start or join preparation. The shared CrispASR environment preparation owns acquisition, so
     * this only reports whether the local files are present.
     */
    prepare(options?: SpeechPreparationOptions): void;
    /** There is no acquisition task this provider owns; cancellation leaves the local state alone. */
    cancel(): Promise<void>;
    /** Re-inspect when the shared runtime becomes available. */
    refresh(): void;
    /**
     * Decode one recording.
     * @param input - WAV bytes and language hint.
     * @param signal - caller cancellation.
     * @returns the transcript and measured durations.
     */
    transcribe(input: SpeechInput, signal: AbortSignal, _options?: {
        readonly hotwords?: readonly string[] | undefined;
    }): Promise<Transcript>;
    private execute;
    private createServer;
    private runCpu;
    private runGpu;
    private armIdle;
    private stopCpuServer;
    /** Settle queued work and stop the CPU server this provider owns. */
    unload(): Promise<void>;
    /** Settle queued work and stop the CPU server this provider owns. */
    dispose(): Promise<void>;
}
