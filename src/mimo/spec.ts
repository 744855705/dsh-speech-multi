/**
 * MiMo-V2.5-ASR variants served through the local CrispASR runtime.
 *
 * CrispASR reads the main GGUF and the audio-tokenizer GGUF as two files, so every
 * variant is a matched pair. The filenames below are the ones produced by the
 * conversion task in this repository's workspace.
 */
import { join } from 'node:path'
import type { Config } from '../config.ts'
import { hostProfile } from '../gpu/host.ts'
import type { DeviceCapabilities } from '../gpu/spec.ts'

/** One MiMo quantisation offered as a provider. */
export interface MimoModelSpec {
  readonly id: string
  readonly displayName: string
  readonly quant: 'q8_0' | 'q6_k'
  readonly mainFile: string
  readonly tokenizerFile: string
  /** Release archive holding the two GGUF files. */
  readonly archive: string
  /**
   * GPU bytes the model needs at CrispASR's 30-second slice.
   *
   * Measured on the RX 7900 XTX with ROCm: Q8_0 held 7494 MiB of weights and a 608 MiB KV
   * cache on the GPU, Q6_K held 5786 MiB plus the same cache. The values below include
   * runtime buffers and headroom so a device that cannot hold the model is not offered it.
   */
  readonly requiredBytes: number
}

/** Language hints MiMo accepts from the host. Unlisted hints fall back to auto. */
export const MIMO_LANGUAGES = ['auto', 'zh', 'en'] as const

/** Every MiMo provider this plugin knows how to run. */
export const MIMO_MODELS: readonly MimoModelSpec[] = [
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
]

/**
 * Which MiMo variants a GPU with this much memory can run.
 *
 * Both variants are quantised, so a Vulkan device that reports no integer dot product is not
 * offered them. Unknown capability stays offered, matching how the Qwen GPU models are filtered.
 * @param availableBytes - total GPU memory reported by the driver.
 * @param capabilities - what the device can do, when it was probed.
 * @returns runnable specs, largest first.
 */
export function runnableMimoModels(availableBytes: number,
  capabilities?: DeviceCapabilities | undefined): readonly MimoModelSpec[] {
  return MIMO_MODELS.filter((spec) => spec.requiredBytes <= availableBytes
    && capabilities?.integerDotProduct !== false)
}

/** Resolve the CrispASR executable, or the default place in the data root. */
export function mimoBinaryPath(config: Config): string {
  return config.mimoBinary ?? join(config.dataRoot, 'crisp', `crispasr${hostProfile(config).executableSuffix}`)
}

/** Resolve the directory holding the four GGUF files. */
export function mimoModelRoot(config: Config): string {
  return config.mimoLocalRoot ?? join(config.dataRoot, 'mimo')
}

/** Paths one transcription spawn needs. */
export interface MimoPaths {
  readonly binary: string
  readonly main: string
  readonly tokenizer: string
}

/** Resolve every path for one provider variant. */
export function mimoPaths(config: Config, spec: MimoModelSpec): MimoPaths {
  const root = mimoModelRoot(config)
  return {
    binary: mimoBinaryPath(config),
    main: join(root, spec.mainFile),
    tokenizer: join(root, spec.tokenizerFile),
  }
}

/**
 * Narrow a host language hint to what this runtime accepts.
 * @param language - hint from the speech host.
 * @returns the hint, or `auto` when the host sent something unlisted.
 */
export function mimoLanguage(language: string): string {
  return (MIMO_LANGUAGES as readonly string[]).includes(language) ? language : 'auto'
}
