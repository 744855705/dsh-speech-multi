import { type DeviceTier } from '../device.ts';
import { type ModelDescriptor } from '../catalog.ts';
import { type GpuDevice } from '../gpu/backend.ts';
import { type DeviceCapabilities, type GpuModelSpec } from '../gpu/spec.ts';
import { type MimoModelSpec } from '../mimo/spec.ts';
import { type XasrModelSpec } from '../xasr/spec.ts';
import type { Config } from '../config.ts';
/** Which provider implementation backs a descriptor. */
export type EngineProviderKind = 'onnx' | 'gpu' | 'mimo' | 'xasr';
/** Runtime a provider needs. */
export type EngineRuntime = 'sherpa-onnx' | 'llama.cpp' | 'crispasr';
/**
 * Provider ids withdrawn from registration.
 *
 * Fun-ASR was abandoned, and the CrispASR-backed X-ASR providers measured slower and less
 * accurate than the ONNX provider. They stay in the source tree for a future reconsideration;
 * there is deliberately no runtime switch.
 */
export declare const HIDDEN_PROVIDER_IDS: ReadonlySet<string>;
/** Everything a client or backend needs to know about one provider. */
export interface ProviderDescriptor {
    readonly id: string;
    readonly kind: EngineProviderKind;
    readonly runtime: EngineRuntime;
    readonly device: 'cpu' | 'gpu';
    readonly hidden: boolean;
    readonly displayName: string;
    readonly languages: readonly string[];
    /** Rough resident memory advertised to the speech host. */
    readonly expectedMemoryBytes: number;
    /** Measured GPU bytes, when the provider needs the card. */
    readonly requiredBytes?: number | undefined;
    /** Installed size on disk, when known. */
    readonly recommendedDiskBytes?: number | undefined;
    readonly model?: ModelDescriptor | undefined;
    readonly gpuSpec?: GpuModelSpec | undefined;
    readonly mimoSpec?: MimoModelSpec | undefined;
    readonly xasrSpec?: XasrModelSpec | undefined;
}
/** Logger shape used while making visibility decisions. */
export interface CatalogLogger {
    info(message: string): void;
    warn(message: string): void;
}
/** A visible provider plus the facts used to decide it. */
export interface ResolvedProvider {
    readonly descriptor: ProviderDescriptor;
    /** GPU device for GPU providers; a pending placeholder when the runtime must be built first. */
    readonly device?: GpuDevice | undefined;
    readonly capabilities?: DeviceCapabilities | undefined;
}
/** Result of resolving the visible provider set. */
export interface VisibleProviders {
    readonly all: readonly ResolvedProvider[];
    readonly byId: ReadonlyMap<string, ResolvedProvider>;
    readonly defaultImeProviderId: string | undefined;
    readonly tier: DeviceTier;
    readonly maxRecordingSeconds: number;
}
/** Options for resolving visibility. */
export interface VisibilityOptions {
    readonly logger?: CatalogLogger | undefined;
    readonly platform?: NodeJS.Platform | undefined;
    readonly totalMemoryBytes?: number | undefined;
    /** Overrides GPU detection; injected by tests that must not probe the host. */
    readonly detect?: ((config: Config) => GpuDevice | undefined) | undefined;
}
/** Every known provider, hidden or not, in catalog definition order. */
export declare const ALL_PROVIDERS: readonly ProviderDescriptor[];
/**
 * Look up a provider regardless of visibility; a backend still checks `hidden` before serving.
 * @param id - provider id.
 * @returns the descriptor or undefined.
 */
export declare function findProviderDescriptor(id: string): ProviderDescriptor | undefined;
/**
 * Resolve the providers this host should offer, in registration order.
 *
 * The order is preserved from the original registration path (GPU, MiMo, X-ASR, ONNX) so the
 * settings list does not reshuffle when the code is shared with the engine.
 * @param config - validated plugin or engine configuration.
 * @param options - optional logger, platform, memory and detection overrides.
 * @returns visible providers and the IME's default provider.
 */
export declare function resolveVisibleProviders(config: Config, options?: VisibilityOptions): VisibleProviders;
/**
 * Pick the IME's default provider: the visible CPU provider with the smallest advertised memory.
 * @param providers - visible providers.
 * @returns the provider id, or undefined when no CPU provider is visible.
 */
export declare function pickImeDefault(providers: readonly ResolvedProvider[]): string | undefined;
/** Ids of visible providers, in registration order. */
export declare function visibleProviderIds(config: Config, options?: VisibilityOptions): readonly string[];
/** Facts needed to build one backend provider. */
export interface BackendResolution {
    readonly provider: ResolvedProvider;
    readonly tier: DeviceTier;
    readonly maxRecordingSeconds: number;
    readonly visible: VisibleProviders;
}
/**
 * Resolve one provider for a backend without probing unrelated GPU subsystems.
 *
 * The plugin already filtered the roster for its own settings; the backend still re-checks the
 * shared gates (hidden flag, machine switches, device capacity) so a stale or forged client
 * request cannot start a provider the host does not offer. In particular it does not read the
 * plugin-only `enabledModels`, which must not hide a provider from the IME.
 * @param config - effective engine configuration.
 * @param providerId - provider to resolve.
 * @param options - logger, platform, memory and detection overrides.
 * @returns the resolved provider or undefined when it is not offered here.
 */
export declare function resolveBackendProvider(config: Config, providerId: string, options?: VisibilityOptions): BackendResolution | undefined;
/** Hidden descriptors, kept for diagnostics and tests; never offered to clients. */
export declare function hiddenProviderDescriptors(): readonly ProviderDescriptor[];
/** All ONNX model ids the catalog still knows (including hidden ones). */
export declare function knownModelIds(): readonly string[];
