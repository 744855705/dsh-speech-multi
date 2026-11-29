/**
 * The GPU model set: four providers that differ only in model size and weight precision.
 *
 * Everything here was measured on this machine against the 212 s professional-terms recording, so
 * `requiredBytes` is the resident GPU footprint at the 300 s recording ceiling rather than a guess
 * derived from the download size. The audio tower (`mmproj`) runs on the CPU, so it counts against
 * `expectedMemoryBytes` and not against the GPU budget.
 */

/** Weight precision of one GPU model. */
export type GpuQuant = 'bf16' | 'q8_0'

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

/** The four GPU providers, largest and most precise first. */
export const GPU_MODELS: readonly GpuModelSpec[] = [
  {
    id: 'multi-gpu-qwen3-1.7b-bf16',
    quant: 'bf16',
    label: 'Qwen3-ASR 1.7B BF16 (GPU)',
    archive: 'qwen3-asr-1.7b-bf16.tar.zst',
    modelFile: 'Qwen3-ASR-1.7B-BF16.gguf',
    mmprojFile: 'mmproj-Qwen3-ASR-1.7B-BF16.gguf',
    requiredBytes: 4_630_000_000,
    expectedMemoryBytes: 5_200_000_000,
    recommendedDiskBytes: 4_710_000_000,
  },
  {
    id: 'multi-gpu-qwen3-1.7b-q8',
    quant: 'q8_0',
    label: 'Qwen3-ASR 1.7B Q8_0 (GPU)',
    archive: 'qwen3-asr-1.7b-q8_0.tar.zst',
    modelFile: 'Qwen3-ASR-1.7B-Q8_0.gguf',
    mmprojFile: 'mmproj-Qwen3-ASR-1.7B-Q8_0.gguf',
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
  if (spec.quant === 'bf16') return true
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
