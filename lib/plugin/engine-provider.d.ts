/**
 * DSH-side adapter over one native provider backend.
 *
 * DeepSeek Harness still sees a normal `SpeechProvider` with preparation state and transcription.
 * The adapter holds no worker or model server: preparation and transcription are requests to the
 * native `dsh-speech-engine` backend, which every client of that provider shares.
 */
import type { Context } from '@deepseek-ai/cordis';
import type { SpeechInput, SpeechPreparation, SpeechPreparationOptions, SpeechPreparationState, SpeechProviderInfo, Transcript } from '@deepseek-ai/dsh-experimental-speech-to-text/types';
import type { Config } from '../config.ts';
/** One provider descriptor as serialized by the native engine catalog. */
export interface ProviderDescriptor {
    readonly id: string;
    readonly kind: 'onnx' | 'gpu' | 'mimo' | 'xasr';
    readonly runtime: string;
    readonly device: string;
    readonly hidden: boolean;
    readonly displayName: string;
    readonly languages: readonly string[];
    readonly expectedMemoryBytes: number;
    readonly requiredBytes?: number | undefined;
    readonly model?: {
        readonly family?: string | undefined;
    } | undefined;
    readonly gpuSpec?: unknown;
    readonly mimoSpec?: unknown;
    readonly xasrSpec?: unknown;
}
/** A visible provider together with the host facts behind its visibility. */
export interface ResolvedProvider {
    readonly descriptor: ProviderDescriptor;
    readonly info: SpeechProviderInfo;
    readonly device?: {
        readonly backend?: string;
        readonly name?: string;
        readonly vramBytes?: number;
    } | undefined;
    readonly capabilities?: unknown;
}
/** The provider set the engine resolved for this host. */
export interface VisibleProviders {
    readonly all: readonly ResolvedProvider[];
    readonly byId: ReadonlyMap<string, ResolvedProvider>;
    readonly defaultImeProviderId?: string | undefined;
    readonly tier: string;
    readonly maxRecordingSeconds: number;
}
/** One registered DSH provider whose inference runs in the shared native backend. */
export declare class EngineSpeechProvider implements SpeechPreparation {
    private readonly ctx;
    private readonly config;
    readonly info: SpeechProviderInfo;
    readonly descriptor: ProviderDescriptor;
    private readonly client;
    private readonly listeners;
    private state;
    private availabilityError;
    private recheckHandler;
    private live;
    private disposed;
    private lastLivePhase;
    private readonly stopEvents;
    constructor(ctx: Context, config: Config, resolved: ResolvedProvider, options?: {
        readonly role?: 'plugin' | 'ime' | undefined;
        readonly clientId?: string | undefined;
        readonly onReady?: (() => void) | undefined;
        readonly onStateChange?: (() => void) | undefined;
    });
    /** Refresh the disk-only state through the engine when no backend has answered yet. */
    refreshLocal(): Promise<void>;
    /** @returns the current preparation state, or the VRAM availability failure for this selection. */
    snapshot(): SpeechPreparationState;
    /** @param listener - invalidation callback. @returns its disposer. */
    subscribe(listener: () => void): () => void;
    /**
     * Mark this provider unusable after a failed GPU pre-check, or clear that state.
     * @param message - failure text, or undefined to clear.
     */
    setUnavailable(message: string | undefined): void;
    /** Register a callback invoked to re-check GPU VRAM availability before failing. */
    setRecheckHandler(handler: (() => Promise<void>) | undefined): void;
    private publish;
    prepare(options?: SpeechPreparationOptions): void;
    cancel(): Promise<void>;
    transcribe(input: SpeechInput, signal: AbortSignal): Promise<Transcript>;
    /** Ask the already-running backend to unload its model; never starts one. */
    unloadExisting(): Promise<void>;
    /** Drop the active socket without disposing the adapter so idle backends can exit. */
    disconnect(): void;
    /** Disconnect from the backend without stopping it. */
    dispose(): Promise<void>;
}
