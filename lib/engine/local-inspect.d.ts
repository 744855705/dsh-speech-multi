import type { Config } from '../config.ts';
import type { ProviderDescriptor, ResolvedProvider } from './catalog.ts';
export interface LocalPreparationStep {
    readonly kind: 'check' | 'model' | 'vad' | 'verify' | 'load';
    readonly status: 'pending' | 'running' | 'complete' | 'failed' | 'cancelled';
    readonly startedAt?: number;
}
export interface LocalPreparationState {
    readonly phase: string;
    readonly step?: string;
    readonly steps?: readonly LocalPreparationStep[];
    readonly startedAt?: number;
    readonly message?: string;
    readonly resource?: string;
    readonly completedBytes?: number;
    readonly totalBytes?: number;
}
/**
 * Inspect one provider's local files.
 * @param descriptor - provider descriptor.
 * @param config - effective engine configuration.
 * @param resolved - resolved provider facts (device/capabilities).
 * @returns the initial preparation state.
 */
export declare function inspectProviderLocal(descriptor: ProviderDescriptor, config: Config, resolved: ResolvedProvider): Promise<LocalPreparationState>;
