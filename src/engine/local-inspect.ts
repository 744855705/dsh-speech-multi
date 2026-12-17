/**
 * Disk-only inspection of a provider, without starting a worker or a backend.
 *
 * A client uses this to show the same ready/unprepared picture DeepSeek Harness showed before the
 * engine was split out. The backend still owns the authoritative state; this is only the initial
 * observation until the backend answers.
 */
import { existsSync } from 'node:fs'
import type { Config } from '../config.ts'
import type { ProviderDescriptor, ResolvedProvider } from './catalog.ts'
import { findRuntimeSync } from '../gpu/build.ts'
import { installedGpuFiles } from '../gpu/files.ts'
import { mimoPaths } from '../mimo/spec.ts'
import { xasrPaths } from '../xasr/spec.ts'
import { isInstalled, modelRoot } from '../runtime/prepare.ts'

export interface LocalPreparationStep {
  readonly kind: 'check' | 'model' | 'vad' | 'verify' | 'load'
  readonly status: 'pending' | 'running' | 'complete' | 'failed' | 'cancelled'
  readonly startedAt?: number
}

export interface LocalPreparationState {
  readonly phase: string
  readonly step?: string
  readonly steps?: readonly LocalPreparationStep[]
  readonly startedAt?: number
  readonly message?: string
  readonly resource?: string
  readonly completedBytes?: number
  readonly totalBytes?: number
}

const ONNX_STEPS: readonly LocalPreparationStep['kind'][] = ['check', 'model', 'verify', 'load']
const GPU_STEPS: readonly LocalPreparationStep['kind'][] = ['check', 'model', 'verify', 'load']

function pendingSteps(kinds: readonly LocalPreparationStep['kind'][], completed: boolean): LocalPreparationStep[] {
  return kinds.map((kind) => ({
    kind,
    status: kind === 'check' ? 'complete' : completed ? 'complete' : 'pending',
  }))
}

/**
 * Inspect one provider's local files.
 * @param descriptor - provider descriptor.
 * @param config - effective engine configuration.
 * @param resolved - resolved provider facts (device/capabilities).
 * @returns the initial preparation state.
 */
export async function inspectProviderLocal(descriptor: ProviderDescriptor, config: Config, resolved: ResolvedProvider): Promise<LocalPreparationState> {
  switch (descriptor.kind) {
    case 'onnx': {
      const model = descriptor.model
      if (model === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no model descriptor`)
      const installed = await isInstalled(modelRoot(config.dataRoot, model), model.family)
      return installed
        ? { phase: 'standby', steps: pendingSteps(ONNX_STEPS, true).map((step) => step.kind === 'load' ? { ...step, status: 'pending' } : step) }
        : { phase: 'unprepared', steps: pendingSteps(ONNX_STEPS, false) }
    }
    case 'gpu': {
      const spec = descriptor.gpuSpec
      if (spec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no GPU spec`)
      const backend = resolved.device?.backend ?? config.gpuBackend ?? 'opencl'
      const binary = config.gpuBinary ?? findRuntimeSync(config, backend, 'server')
      const files = installedGpuFiles(config, spec)
      const ready = binary !== undefined && existsSync(binary) && files !== undefined
      return ready
        ? { phase: 'standby', steps: pendingSteps(GPU_STEPS, true) }
        : {
          phase: 'unprepared',
          steps: GPU_STEPS.map((kind) => ({ kind, status: kind === 'check' ? 'complete' : 'pending' })),
        }
    }
    case 'mimo': {
      const spec = descriptor.mimoSpec
      if (spec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no MiMo spec`)
      const paths = mimoPaths(config, spec)
      const missing = [paths.binary, paths.main, paths.tokenizer].filter((path) => !existsSync(path))
      return missing.length === 0 ? { phase: 'ready' } : { phase: 'unprepared' }
    }
    case 'xasr': {
      const spec = descriptor.xasrSpec
      if (spec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no X-ASR spec`)
      const paths = xasrPaths(config, spec)
      const missing = [paths.binary, paths.model].filter((path) => !existsSync(path))
      return missing.length === 0 ? { phase: 'ready' } : { phase: 'unprepared' }
    }
  }
}
