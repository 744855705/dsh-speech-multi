/**
 * MiMo-V2.5-ASR variants served through the local CrispASR runtime.
 *
 * CrispASR reads the main GGUF and the audio-tokenizer GGUF as two files, so every
 * variant is a matched pair. The filenames below are the ones produced by the
 * conversion task in this repository's workspace.
 */
import { join } from 'node:path';
import { hostProfile } from "../gpu/host.js";
/** Language hints MiMo accepts from the host. Unlisted hints fall back to auto. */
export const MIMO_LANGUAGES = ['auto', 'zh', 'en'];
/** Every MiMo provider this plugin knows how to run. */
export const MIMO_MODELS = [
    {
        id: 'multi-mimo-q8',
        displayName: 'MiMo-V2.5-ASR Q8_0',
        quant: 'q8_0',
        mainFile: 'mimo-asr-q8_0.gguf',
        tokenizerFile: 'mimo-tokenizer-q8_0.gguf',
        archive: 'mimo-v2.5-asr-q8_0.tar.zst',
        requiredBytes: 9_700_000_000,
    },
    {
        id: 'multi-mimo-q6',
        displayName: 'MiMo-V2.5-ASR Q6_K',
        quant: 'q6_k',
        mainFile: 'mimo-asr-q6_k.gguf',
        tokenizerFile: 'mimo-tokenizer-q6_k.gguf',
        archive: 'mimo-v2.5-asr-q6_k.tar.zst',
        requiredBytes: 7_700_000_000,
    },
];
/**
 * Which MiMo variants a GPU with this much memory can run.
 *
 * Both variants are quantised, so a Vulkan device that reports no integer dot product is not
 * offered them. Unknown capability stays offered, matching how the Qwen GPU models are filtered.
 * @param availableBytes - total GPU memory reported by the driver.
 * @param capabilities - what the device can do, when it was probed.
 * @returns runnable specs, largest first.
 */
export function runnableMimoModels(availableBytes, capabilities) {
    return MIMO_MODELS.filter((spec) => spec.requiredBytes <= availableBytes
        && capabilities?.integerDotProduct !== false);
}
/** Resolve the CrispASR executable, or the default place in the data root. */
export function mimoBinaryPath(config) {
    return config.mimoBinary ?? join(config.dataRoot, 'crisp', `crispasr${hostProfile(config).executableSuffix}`);
}
/** Resolve the directory holding the four GGUF files. */
export function mimoModelRoot(config) {
    return config.mimoLocalRoot ?? join(config.dataRoot, 'mimo');
}
/** Resolve every path for one provider variant. */
export function mimoPaths(config, spec) {
    const root = mimoModelRoot(config);
    return {
        binary: mimoBinaryPath(config),
        main: join(root, spec.mainFile),
        tokenizer: join(root, spec.tokenizerFile),
    };
}
/**
 * Narrow a host language hint to what this runtime accepts.
 * @param language - hint from the speech host.
 * @returns the hint, or `auto` when the host sent something unlisted.
 */
export function mimoLanguage(language) {
    return MIMO_LANGUAGES.includes(language) ? language : 'auto';
}
//# sourceMappingURL=spec.js.map