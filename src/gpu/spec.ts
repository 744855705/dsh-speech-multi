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
export type GpuQuant = 'bf16' | 'f16' | 'q8_0' | 'q6_k' | 'q4_k_m'

/** Wire protocol one GPU model is driven over. */
export type GpuInferenceProtocol = 'qwen3-completion' | 'openai-transcription'

/** Languages Cohere Transcribe 2.0 accepts, with `auto` for language detection. */
export const COHERE_LANGUAGES = ['auto', 'ar', 'de', 'el', 'en', 'es', 'fr', 'it', 'ja', 'ko', 'nl', 'pl', 'pt', 'vi', 'zh'] as const

/** One selectable GPU recognizer. */
export interface GpuModelSpec {
  /** Provider id, also the directory the files are installed under. */
  readonly id: string
  /** Shown in the settings list. */
  readonly label: string
  /** Published archive holding the model and its audio tower. */
  readonly archive: string
  /** Text model file name inside the archive. */
  readonly modelFile: string
  /** Audio tower file name inside the archive. */
  readonly mmprojFile: string
  /** Weight precision, which decides whether the device must support integer dot product. */
  readonly quant: GpuQuant
  /** Protocol the runtime speaks for this model. */
  readonly protocol: GpuInferenceProtocol
  /** Languages the model accepts; `auto` is listed when it can detect the language. */
  readonly languages: readonly string[]
  /** Whether a system-prompt hotword list biases this model. */
  readonly supportsHotwords: boolean
  /**
   * GPU bytes the weights, KV cache and compute buffers need at the 300 s ceiling.
   *
   * Measured, not estimated: a 65536-token default context inflated the 1.7B model to 13 GB until
   * the context was capped, which is why this number is tied to {@link CONTEXT_LONG}.
   */
  readonly requiredBytes: number
  /** Bytes the plugin reports as expected resident memory: GPU plus the CPU-side audio tower. */
  readonly expectedMemoryBytes: number
  /** Bytes on disk once installed. */
  readonly recommendedDiskBytes: number
}

/**
 * Context the runtime is given.
 *
 * Measured: 300 s of audio needs 8192 and nothing more, so a recording under two minutes is served
 * with half the KV cache. These are the only two values the plugin ever passes.
 */
export const CONTEXT_SHORT = 4096

/** Context for a recording longer than the short threshold. */
export const CONTEXT_LONG = 8192

/** Recording length at or below which {@link CONTEXT_SHORT} is enough. */
export const SHORT_RECORDING_SECONDS = 120

/** The seven GPU providers, ordered by the GPU memory they need. */
export const GPU_MODELS: readonly GpuModelSpec[] = [
  {
    id: 'multi-gpu-cohere2-bf16',
    quant: 'bf16',
    label: 'Cohere Transcribe 2.0 BF16 (GPU)',
    archive: 'cohere-transcribe-2-bf16.tar.zst',
    modelFile: 'cohere-transcribe-2.0-BF16.gguf',
    mmprojFile: 'mmproj-cohere-transcribe-2.0-BF16.gguf',
    protocol: 'openai-transcription',
    languages: COHERE_LANGUAGES,
    supportsHotwords: false,
    requiredBytes: 5_400_000_000,
    expectedMemoryBytes: 6_260_000_000,
    recommendedDiskBytes: 4_260_000_000,
  },
  {
    id: 'multi-gpu-qwen3-1.7b-bf16',
    quant: 'bf16',
    label: 'Qwen3-ASR 1.7B BF16 (GPU)',
    archive: 'qwen3-asr-1.7b-bf16.tar.zst',
    modelFile: 'Qwen3-ASR-1.7B-BF16.gguf',
    mmprojFile: 'mmproj-Qwen3-ASR-1.7B-BF16.gguf',
    protocol: 'qwen3-completion',
    languages: ['auto', 'zh', 'en'],
    supportsHotwords: true,
    requiredBytes: 4_630_000_000,
    expectedMemoryBytes: 5_200_000_000,
    recommendedDiskBytes: 4_710_000_000,
  },
  {
    id: 'multi-gpu-cohere2-q8',
    quant: 'q8_0',
    label: 'Cohere Transcribe 2.0 Q8_0 (GPU)',
    archive: 'cohere-transcribe-2-q8_0.tar.zst',
    modelFile: 'cohere-transcribe-2.0-Q8_0.gguf',
    mmprojFile: 'mmproj-cohere-transcribe-2.0-Q8_0.gguf',
    protocol: 'openai-transcription',
    languages: COHERE_LANGUAGES,
    supportsHotwords: false,
    requiredBytes: 3_360_000_000,
    expectedMemoryBytes: 4_160_000_000,
    recommendedDiskBytes: 2_270_000_000,
  },
  {
    id: 'multi-gpu-cohere2-q4',
    quant: 'q4_k_m',
    label: 'Cohere Transcribe 2.0 Q4_K_M (GPU)',
    archive: 'cohere-transcribe-2-q4_k_m.tar.zst',
    modelFile: 'cohere-transcribe-2.0-Q4_K_M.gguf',
    mmprojFile: 'mmproj-cohere-transcribe-2.0-Q8_0.gguf',
    protocol: 'openai-transcription',
    languages: COHERE_LANGUAGES,
    supportsHotwords: false,
    requiredBytes: 3_340_000_000,
    expectedMemoryBytes: 4_140_000_000,
    recommendedDiskBytes: 2_200_000_000,
  },
  {
    id: 'multi-gpu-qwen3-1.7b-q8',
    quant: 'q8_0',
    label: 'Qwen3-ASR 1.7B Q8_0 (GPU)',
    archive: 'qwen3-asr-1.7b-q8_0.tar.zst',
    modelFile: 'Qwen3-ASR-1.7B-Q8_0.gguf',
    mmprojFile: 'mmproj-Qwen3-ASR-1.7B-Q8_0.gguf',
    protocol: 'qwen3-completion',
    languages: ['auto', 'zh', 'en'],
    supportsHotwords: true,
    requiredBytes: 3_120_000_000,
    expectedMemoryBytes: 3_500_000_000,
    recommendedDiskBytes: 2_520_000_000,
  },
  {
    id: 'multi-gpu-qwen3-06b-bf16',
    quant: 'bf16',
    label: 'Qwen3-ASR 0.6B BF16 (GPU)',
    archive: 'qwen3-asr-06b-bf16.tar.zst',
    modelFile: 'Qwen3-ASR-0.6B-BF16.gguf',
    mmprojFile: 'mmproj-Qwen3-ASR-0.6B-BF16.gguf',
    protocol: 'qwen3-completion',
    languages: ['auto', 'zh', 'en'],
    supportsHotwords: true,
    requiredBytes: 2_530_000_000,
    expectedMemoryBytes: 2_850_000_000,
    recommendedDiskBytes: 1_890_000_000,
  },
  {
    id: 'multi-gpu-qwen3-06b-q8',
    quant: 'q8_0',
    label: 'Qwen3-ASR 0.6B Q8_0 (GPU)',
    archive: 'qwen3-asr-06b-q8_0.tar.zst',
    modelFile: 'Qwen3-ASR-0.6B-Q8_0.gguf',
    mmprojFile: 'mmproj-Qwen3-ASR-0.6B-Q8_0.gguf',
    protocol: 'qwen3-completion',
    languages: ['auto', 'zh', 'en'],
    supportsHotwords: true,
    requiredBytes: 2_010_000_000,
    expectedMemoryBytes: 2_200_000_000,
    recommendedDiskBytes: 1_020_000_000,
  },
]

/**
 * Pick the context for a recording.
 * @param audioSeconds - decoded recording length.
 * @returns the context size handed to the runtime.
 */
export function contextFor(audioSeconds: number): number {
  return audioSeconds <= SHORT_RECORDING_SECONDS ? CONTEXT_SHORT : CONTEXT_LONG
}

/**
 * Which models a GPU with this much memory can run.
 *
 * The list is offered whole rather than auto-reduced to one entry: measured Q8_0 output matched
 * BF16 character for character, so the choice is the user's, and a machine that can hold a model
 * sees it.
 * @param availableBytes - total GPU memory reported by the driver.
 * @returns the runnable specs, largest first.
 */
export function runnableGpuModels(availableBytes: number, capabilities?: DeviceCapabilities | undefined): readonly GpuModelSpec[] {
  return GPU_MODELS.filter((spec) => spec.requiredBytes <= availableBytes && supports(spec, capabilities))
}

/** What a device can do, as far as it could be determined. */
export interface DeviceCapabilities {
  /** Shader integer dot product, which the quantised kernels rely on. */
  readonly integerDotProduct?: boolean | undefined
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
export function supports(spec: GpuModelSpec, capabilities?: DeviceCapabilities | undefined): boolean {
  if (spec.quant === 'bf16' || spec.quant === 'f16') return true
  return capabilities?.integerDotProduct !== false
}

/**
 * Why a model is not offered, for the provider's label.
 * @param spec - model under consideration.
 * @param capabilities - what the device reported.
 * @returns a short reason, or undefined when it is fine.
 */
export function unsupportedReason(spec: GpuModelSpec, capabilities?: DeviceCapabilities | undefined): string | undefined {
  return supports(spec, capabilities) ? undefined : 'device lacks integer dot product'
}
