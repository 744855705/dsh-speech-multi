import type { Config } from '../config.ts';
import type { DeviceCapabilities } from '../gpu/spec.ts';
/** Where one X-ASR provider executes. */
export type XasrDevice = 'cpu' | 'gpu';
/** Weight precision offered for X-ASR. */
export type XasrQuant = 'q8_0' | 'f16';
/** One X-ASR provider variant. */
export interface XasrModelSpec {
    readonly id: string;
    readonly displayName: string;
    readonly quant: XasrQuant;
    readonly device: XasrDevice;
    /** GGUF filename below the X-ASR model root. */
    readonly file: string;
    /** Bytes the GPU needs for weights and runtime buffers; absent for the CPU provider. */
    readonly requiredBytes?: number;
    /** Installed model size, for the settings estimate. */
    readonly recommendedDiskBytes: number;
}
/** Language hints X-ASR accepts from the host. Unlisted hints fall back to auto. */
export declare const XASR_LANGUAGES: readonly ["auto", "zh", "en"];
/** Every X-ASR provider this plugin knows how to run. */
export declare const XASR_MODELS: readonly XasrModelSpec[];
/**
 * Resolve the CrispASR executable. X-ASR shares MiMo's runtime and its override.
 * @param config - validated configuration.
 * @returns absolute path to crispasr.
 */
export declare function xasrBinaryPath(config: Config): string;
/** Resolve the directory holding the X-ASR GGUF files. */
export declare function xasrModelRoot(config: Config): string;
/** Paths one CrispASR server start needs. */
export interface XasrPaths {
    readonly binary: string;
    readonly model: string;
}
/** Resolve every path for one X-ASR variant. */
export declare function xasrPaths(config: Config, spec: XasrModelSpec): XasrPaths;
/**
 * Which GPU X-ASR variants a device can hold.
 *
 * Q8_0 needs integer dot-product kernels on a Vulkan device; unknown capability stays offered,
 * matching how the other quantised GPU models are filtered.
 * @param availableBytes - total GPU memory reported by the driver, or zero when unknown.
 * @param capabilities - what the device can do, when it was probed.
 * @returns runnable GPU specs, in registration order.
 */
export declare function runnableXasrGpuModels(availableBytes: number, capabilities?: DeviceCapabilities | undefined): readonly XasrModelSpec[];
/**
 * Narrow a host language hint to what this provider accepts.
 * @param language - hint from the speech host.
 * @returns the hint, or `auto` when the host sent something unlisted.
 */
export declare function xasrLanguage(language: string): string;
