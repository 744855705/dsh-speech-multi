/**
 * X-ASR zh-en served through the local CrispASR runtime.
 *
 * The three providers share two GGUF files: Q8_0 runs on the processor and on the GPU, and F16
 * is offered on the GPU as the higher-precision reference. Model acquisition and runtime builds
 * belong to the shared CrispASR environment preparation; this module only names the local files
 * and decides which GPU variants a device can hold.
 */
import { join } from 'node:path'
import type { Config } from '../config.ts'
import type { DeviceCapabilities } from '../gpu/spec.ts'
import { mimoBinaryPath } from '../mimo/spec.ts'

/** Where one X-ASR provider executes. */
export type XasrDevice = 'cpu' | 'gpu'

/** Weight precision offered for X-ASR. */
export type XasrQuant = 'q8_0' | 'f16'

/** One X-ASR provider variant. */
export interface XasrModelSpec {
  readonly id: string
  readonly displayName: string
  readonly quant: XasrQuant
  readonly device: XasrDevice
  /** GGUF filename below the X-ASR model root. */
  readonly file: string
  /** Bytes the GPU needs for weights and runtime buffers; absent for the CPU provider. */
  readonly requiredBytes?: number
  /** Installed model size, for the settings estimate. */
  readonly recommendedDiskBytes: number
}

/** Language hints X-ASR accepts from the host. Unlisted hints fall back to auto. */
export const XASR_LANGUAGES = ['auto', 'zh', 'en'] as const

/** Every X-ASR provider this plugin knows how to run. */
export const XASR_MODELS: readonly XasrModelSpec[] = [
  {
    id: 'multi-xasr-q8-cpu',
    displayName: 'X-ASR zh-en Q8_0 (CPU, CrispASR)',
    quant: 'q8_0',
    device: 'cpu',
    file: 'x-asr-zh-en-q8_0.gguf',
    recommendedDiskBytes: 168_189_920,
  },
  {
    id: 'multi-xasr-q8-gpu',
    displayName: 'X-ASR zh-en Q8_0 (GPU, CrispASR)',
    quant: 'q8_0',
    device: 'gpu',
    file: 'x-asr-zh-en-q8_0.gguf',
    requiredBytes: 512_000_000,
    recommendedDiskBytes: 168_189_920,
  },
  {
    id: 'multi-xasr-f16-gpu',
    displayName: 'X-ASR zh-en F16 (GPU, CrispASR)',
    quant: 'f16',
    device: 'gpu',
    file: 'x-asr-zh-en-f16.gguf',
    requiredBytes: 768_000_000,
    recommendedDiskBytes: 309_797_536,
  },
]

/**
 * Resolve the CrispASR executable. X-ASR shares MiMo's runtime and its override.
 * @param config - validated configuration.
 * @returns absolute path to crispasr.
 */
export function xasrBinaryPath(config: Config): string {
  return mimoBinaryPath(config)
}

/** Resolve the directory holding the X-ASR GGUF files. */
export function xasrModelRoot(config: Config): string {
  return join(config.dataRoot, 'xasr')
}

/** Paths one CrispASR server start needs. */
export interface XasrPaths {
  readonly binary: string
  readonly model: string
}

/** Resolve every path for one X-ASR variant. */
export function xasrPaths(config: Config, spec: XasrModelSpec): XasrPaths {
  return {
    binary: xasrBinaryPath(config),
    model: join(xasrModelRoot(config), spec.file),
  }
}

/**
 * Which GPU X-ASR variants a device can hold.
 *
 * Q8_0 needs integer dot-product kernels on a Vulkan device; unknown capability stays offered,
 * matching how the other quantised GPU models are filtered.
 * @param availableBytes - total GPU memory reported by the driver, or zero when unknown.
 * @param capabilities - what the device can do, when it was probed.
 * @returns runnable GPU specs, in registration order.
 */
export function runnableXasrGpuModels(availableBytes: number,
  capabilities?: DeviceCapabilities | undefined): readonly XasrModelSpec[] {
  return XASR_MODELS.filter((spec) => spec.device === 'gpu'
    && spec.requiredBytes !== undefined
    && spec.requiredBytes <= availableBytes
    && (spec.quant !== 'q8_0' || capabilities?.integerDotProduct !== false))
}

/**
 * Narrow a host language hint to what this provider accepts.
 * @param language - hint from the speech host.
 * @returns the hint, or `auto` when the host sent something unlisted.
 */
export function xasrLanguage(language: string): string {
  return (XASR_LANGUAGES as readonly string[]).includes(language) ? language : 'auto'
}
