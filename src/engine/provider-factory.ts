/**
 * Build the engine's provider instance for a visible descriptor.
 *
 * The browser/plugin-facing classes stay as thin DSH adapters; the actual preparation and
 * transcription implementations from before the split live behind this factory and are used only
 * inside a provider backend process.
 */
import type { Context } from '@deepseek-ai/cordis'
import type { Config } from '../config.ts'
import type { AssetManifest } from '../runtime/assets.ts'
import { ModelProvider } from '../provider.ts'
import { GpuProvider } from '../gpu/provider.ts'
import { MimoProvider } from '../mimo/provider.ts'
import { XasrProvider } from '../xasr/provider.ts'
import type { ProviderDescriptor, ResolvedProvider, VisibleProviders } from './catalog.ts'

/** Input accepted by an engine provider transcription. */
export interface EngineProviderInput {
  readonly audio: Uint8Array
  readonly language: string
}

/** Per-request values that are client settings rather than machine settings. */
export interface EngineProviderTranscribeOptions {
  readonly hotwords?: readonly string[] | undefined
}

/** Result of one engine transcription. */
export interface EngineTranscript {
  readonly text: string
  readonly audioSeconds: number
  readonly inferenceSeconds: number
}

/** Structural shape shared by the four provider implementations. */
export interface EngineProvider {
  snapshot(): unknown
  subscribe(listener: () => void): () => void
  inspect?(): void
  prepare(options?: { readonly downloadSource?: string | undefined }): void
  cancel(): Promise<void>
  transcribe(input: EngineProviderInput, signal: AbortSignal, options?: EngineProviderTranscribeOptions): Promise<EngineTranscript>
  unload?(): Promise<void>
  dispose?(): Promise<void>
}

/**
 * Create one provider instance for a backend.
 * @param descriptor - visible provider descriptor.
 * @param config - effective engine configuration.
 * @param ctx - logger/subprocess object.
 * @param manifest - shipped asset manifest.
 * @param visible - resolved visible providers (device facts and tier).
 * @param resolved - the chosen provider's resolved facts.
 * @returns the provider implementation.
 */
export function createProviderInstance(descriptor: ProviderDescriptor, config: Config,
  ctx: { logger: unknown; subprocess: unknown }, manifest: AssetManifest,
  visible: VisibleProviders, resolved: ResolvedProvider): EngineProvider {
  const context = ctx as unknown as Context
  switch (descriptor.kind) {
    case 'onnx': {
      const model = descriptor.model
      if (model === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no model descriptor`)
      return new ModelProvider(context, config, model, {
        manifest,
        deviceTier: visible.tier,
        maxRecordingSeconds: visible.maxRecordingSeconds,
      }) as unknown as EngineProvider
    }
    case 'gpu': {
      const spec = descriptor.gpuSpec
      if (spec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no GPU spec`)
      if (resolved.device === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no resolved GPU device`)
      return new GpuProvider(context, config, spec, resolved.device, manifest, visible.maxRecordingSeconds) as unknown as EngineProvider
    }
    case 'mimo': {
      const spec = descriptor.mimoSpec
      if (spec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no MiMo spec`)
      return new MimoProvider(context, config, spec, visible.maxRecordingSeconds, manifest) as unknown as EngineProvider
    }
    case 'xasr': {
      const spec = descriptor.xasrSpec
      if (spec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no X-ASR spec`)
      return new XasrProvider(context, config, spec, visible.maxRecordingSeconds) as unknown as EngineProvider
    }
  }
}
