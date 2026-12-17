import type { Config } from '../config.ts';
import type { DeviceCapabilities } from '../gpu/spec.ts';
/** One MiMo quantisation offered as a provider. */
export interface MimoModelSpec {
    readonly id: string;
    readonly displayName: string;
    readonly quant: 'q8_0' | 'q6_k';
    readonly mainFile: string;
    readonly tokenizerFile: string;
    /** Release archive holding the two GGUF files. */
    readonly archive: string;
    /**
     * GPU bytes the model needs at CrispASR's 30-second slice.
     *
     * Measured on the RX 7900 XTX with ROCm: Q8_0 held 7494 MiB of weights and a 608 MiB KV
     * cache on the GPU, Q6_K held 5786 MiB plus the same cache. The values below include
     * runtime buffers and headroom so a device that cannot hold the model is not offered it.
     */
    readonly requiredBytes: number;
}
/** Language hints MiMo accepts from the host. Unlisted hints fall back to auto. */
export declare const MIMO_LANGUAGES: readonly ["auto", "zh", "en"];
/** Every MiMo provider this plugin knows how to run. */
export declare const MIMO_MODELS: readonly MimoModelSpec[];
/**
 * Which MiMo variants a GPU with this much memory can run.
 *
 * Both variants are quantised, so a Vulkan device that reports no integer dot product is not
 * offered them. Unknown capability stays offered, matching how the Qwen GPU models are filtered.
 * @param availableBytes - total GPU memory reported by the driver.
 * @param capabilities - what the device can do, when it was probed.
 * @returns runnable specs, largest first.
 */
export declare function runnableMimoModels(availableBytes: number, capabilities?: DeviceCapabilities | undefined): readonly MimoModelSpec[];
/** Resolve the CrispASR executable, or the default place in the data root. */
export declare function mimoBinaryPath(config: Config): string;
/** Resolve the directory holding the four GGUF files. */
export declare function mimoModelRoot(config: Config): string;
/** Paths one transcription spawn needs. */
export interface MimoPaths {
    readonly binary: string;
    readonly main: string;
    readonly tokenizer: string;
}
/** Resolve every path for one provider variant. */
export declare function mimoPaths(config: Config, spec: MimoModelSpec): MimoPaths;
/**
 * Narrow a host language hint to what this runtime accepts.
 * @param language - hint from the speech host.
 * @returns the hint, or `auto` when the host sent something unlisted.
 */
export declare function mimoLanguage(language: string): string;
