import type { Config } from '../config.ts';
import type { AssetManifest } from '../runtime/assets.ts';
import type { ProviderDescriptor, ResolvedProvider, VisibleProviders } from './catalog.ts';
/** Input accepted by an engine provider transcription. */
export interface EngineProviderInput {
    readonly audio: Uint8Array;
    readonly language: string;
}
/** Per-request values that are client settings rather than machine settings. */
export interface EngineProviderTranscribeOptions {
    readonly hotwords?: readonly string[] | undefined;
}
/** Result of one engine transcription. */
export interface EngineTranscript {
    readonly text: string;
    readonly audioSeconds: number;
    readonly inferenceSeconds: number;
}
/** Structural shape shared by the four provider implementations. */
export interface EngineProvider {
    snapshot(): unknown;
    subscribe(listener: () => void): () => void;
    inspect?(): void;
    prepare(options?: {
        readonly downloadSource?: string | undefined;
    }): void;
    cancel(): Promise<void>;
    transcribe(input: EngineProviderInput, signal: AbortSignal, options?: EngineProviderTranscribeOptions): Promise<EngineTranscript>;
    unload?(): Promise<void>;
    dispose?(): Promise<void>;
}
/**
 * Create one provider instance for a backend.
 * @param descriptor - visible provider descriptor.
 * @param config - effective engine configuration.
 * @param ctx - logger/subprocess object.
 * @param manifest - shipped asset manifest.
 * @param visible - resolved visible providers (device facts and tier).
 * @param resolved - the chosen provider's resolved facts.
 * @returns the provider implementation.
 */
export declare function createProviderInstance(descriptor: ProviderDescriptor, config: Config, ctx: {
    logger: unknown;
    subprocess: unknown;
}, manifest: AssetManifest, visible: VisibleProviders, resolved: ResolvedProvider): EngineProvider;
