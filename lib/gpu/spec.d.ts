/**
 * The GPU model set: Qwen3-ASR and Cohere Transcribe 2.0 providers that differ in model size,
 * weight precision and wire protocol.
 *
 * The Qwen3-ASR numbers were measured on this machine against the 212 s professional-terms
 * recording, so `requiredBytes` is the resident GPU footprint at the 300 s recording ceiling rather
 * than a guess derived from the download size. The Cohere Transcribe 2.0 numbers were measured on
 * the real GPU with llama.cpp 1.2.0 against the same 212 s recording: `requiredBytes` is the peak
 * GPU footprint (including the multimodal projector when llama.cpp offloads it), and
 * `expectedMemoryBytes` adds the server's measured CPU RSS. `recommendedDiskBytes` covers the
 * installed model and audio-tower files.
 */
/** Weight precision of one GPU model. */
export type GpuQuant = 'bf16' | 'f16' | 'q8_0' | 'q6_k' | 'q4_k_m';
/** Wire protocol one GPU model is driven over. */
export type GpuInferenceProtocol = 'qwen3-completion' | 'openai-transcription';
/** Languages Cohere Transcribe 2.0 accepts, with `auto` for language detection. */
export declare const COHERE_LANGUAGES: readonly ["auto", "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh"];
/** One selectable GPU recognizer. */
export interface GpuModelSpec {
    /** Provider id, also the directory the files are installed under. */
    readonly id: string;
    /** Shown in the settings list. */
    readonly label: string;
    /** Published archive holding the model and its audio tower. */
    readonly archive: string;
    /** Text model file name inside the archive. */
    readonly modelFile: string;
    /** Audio tower file name inside the archive. */
    readonly mmprojFile: string;
    /** Weight precision, which decides whether the device must support integer dot product. */
    readonly quant: GpuQuant;
    /** Protocol the runtime speaks for this model. */
    readonly protocol: GpuInferenceProtocol;
    /** Languages the model accepts; `auto` is listed when it can detect the language. */
    readonly languages: readonly string[];
    /** Whether a system-prompt hotword list biases this model. */
    readonly supportsHotwords: boolean;
    /**
     * GPU bytes the weights, KV cache and compute buffers need at the 300 s ceiling.
     *
     * Measured, not estimated: a 65536-token default context inflated the 1.7B model to 13 GB until
     * the context was capped, which is why this number is tied to {@link CONTEXT_LONG}.
     */
    readonly requiredBytes: number;
    /** Bytes the plugin reports as expected resident memory: GPU plus the CPU-side audio tower. */
    readonly expectedMemoryBytes: number;
    /** Bytes on disk once installed. */
    readonly recommendedDiskBytes: number;
}
/**
 * Context the runtime is given.
 *
 * Measured: 300 s of audio needs 8192 and nothing more, so a recording under two minutes is served
 * with half the KV cache. These are the only two values the plugin ever passes.
 */
export declare const CONTEXT_SHORT = 4096;
/** Context for a recording longer than the short threshold. */
export declare const CONTEXT_LONG = 8192;
/** Recording length at or below which {@link CONTEXT_SHORT} is enough. */
export declare const SHORT_RECORDING_SECONDS = 120;
/** The seven GPU providers, ordered by the GPU memory they need. */
export declare const GPU_MODELS: readonly GpuModelSpec[];
/**
 * Pick the context for a recording.
 * @param audioSeconds - decoded recording length.
 * @returns the context size handed to the runtime.
 */
export declare function contextFor(audioSeconds: number): number;
/**
 * Which models a GPU with this much memory can run.
 *
 * The list is offered whole rather than auto-reduced to one entry: measured Q8_0 output matched
 * BF16 character for character, so the choice is the user's, and a machine that can hold a model
 * sees it.
 * @param availableBytes - total GPU memory reported by the driver.
 * @returns the runnable specs, largest first.
 */
export declare function runnableGpuModels(availableBytes: number, capabilities?: DeviceCapabilities | undefined): readonly GpuModelSpec[];
/** What a device can do, as far as it could be determined. */
export interface DeviceCapabilities {
    /** Shader integer dot product, which the quantised kernels rely on. */
    readonly integerDotProduct?: boolean | undefined;
}
/**
 * Whether a model can run on a device with these capabilities.
 *
 * Only a definite `false` excludes anything: unknown means the feature was not reported, and
 * assuming the worst would hide models on devices that run them perfectly well.
 * @param spec - model under consideration.
 * @param capabilities - what the device reported.
 * @returns true when the model may be offered.
 */
export declare function supports(spec: GpuModelSpec, capabilities?: DeviceCapabilities | undefined): boolean;
/**
 * Why a model is not offered, for the provider's label.
 * @param spec - model under consideration.
 * @param capabilities - what the device reported.
 * @returns a short reason, or undefined when it is fine.
 */
export declare function unsupportedReason(spec: GpuModelSpec, capabilities?: DeviceCapabilities | undefined): string | undefined;
