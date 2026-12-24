import type { Context } from '@deepseek-ai/cordis';
import type { SpeechPreparation, SpeechPreparationOptions, SpeechPreparationState, SpeechProviderInfo, SpeechInput, Transcript } from '@deepseek-ai/dsh-experimental-speech-to-text/types';
import type { Config } from '../config.ts';
import type { AssetManifest } from '../runtime/assets.ts';
import { type MimoModelSpec } from './spec.ts';
/** Info the settings page renders for one MiMo variant. */
export declare function mimoProviderInfo(spec: MimoModelSpec): SpeechProviderInfo;
/** One recognizer provider. */
export declare class MimoProvider implements SpeechPreparation {
    private readonly ctx;
    private readonly config;
    readonly spec: MimoModelSpec;
    private readonly maxRecordingSeconds;
    /** Shipped asset manifest; absent only in direct unit tests. */
    private readonly manifest?;
    private tail;
    private pending;
    private readonly lifetime;
    private state;
    private readonly listeners;
    /** The active preparation (source download/compile) when one is running. */
    private running;
    /** Usable device memory learned while preparing or probing. */
    private capacityBytes;
    constructor(ctx: Context, config: Config, spec: MimoModelSpec, maxRecordingSeconds: number, 
    /** Shipped asset manifest; absent only in direct unit tests. */
    manifest?: AssetManifest | undefined);
    /** @returns the current Host-owned preparation state. */
    snapshot(): SpeechPreparationState;
    /** @param listener - invalidation callback. @returns its disposer. */
    subscribe(listener: () => void): () => void;
    private publish;
    /** Files missing from the local runtime/model paths. */
    private missing;
    /** Model files missing for this variant. */
    private missingModels;
    /** Inspect local files without downloading or starting a process. */
    inspect(): void;
    /** Start or join preparation, building the pinned CrispASR runtime when needed. */
    prepare(options?: SpeechPreparationOptions): void;
    /** Download the model and pinned source; compile and stage the runtime; publish completion. */
    private install;
    /** Cancel a running source build; otherwise cancel a transient state. */
    cancel(): Promise<void>;
    /** Re-inspect when another provider finishes building the shared runtime. */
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
    /** Resolve usable device memory, caching the detection performed while preparing. */
    private resolveCapacity;
    /** Stop the resident GPU server and clear its VRAM reservation. */
    unload(): Promise<void>;
    /** Settle queued work; the resident server is stopped by the shared GPU registry. */
    dispose(): Promise<void>;
}
