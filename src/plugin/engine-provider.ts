/**
 * DSH-side adapter over one provider backend.
 *
 * DeepSeek Harness still sees a normal `SpeechProvider` with preparation state and transcription.
 * The adapter holds no worker or model server: preparation and transcription are requests to the
 * provider backend, which every client of that provider shares.
 */
import type { Context } from '@deepseek-ai/cordis'
import type {
  SpeechInput,
  SpeechPreparation,
  SpeechPreparationOptions,
  SpeechPreparationState,
  SpeechPreparationStep,
  SpeechProviderInfo,
  Transcript,
} from '@deepseek-ai/dsh-experimental-speech-to-text/types'
import type { Config } from '../config.ts'
import type { ProviderDescriptor, ResolvedProvider } from '../engine/catalog.ts'
import { EngineClient } from '../engine/client.ts'
import { inspectProviderLocal } from '../engine/local-inspect.ts'
import { mergeHotwords } from '../hotwords.ts'
import { providerInfo } from '../provider.ts'
import { gpuProviderInfo } from '../gpu/provider.ts'
import { mimoProviderInfo } from '../mimo/provider.ts'
import { xasrProviderInfo } from '../xasr/provider.ts'

function infoFor(descriptor: ProviderDescriptor, resolved: ResolvedProvider): SpeechProviderInfo {
  switch (descriptor.kind) {
    case 'onnx':
      if (descriptor.model === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no model`)
      return providerInfo(descriptor.model)
    case 'gpu':
      if (descriptor.gpuSpec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no GPU spec`)
      return gpuProviderInfo(descriptor.gpuSpec, resolved.capabilities)
    case 'mimo':
      if (descriptor.mimoSpec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no MiMo spec`)
      return mimoProviderInfo(descriptor.mimoSpec)
    case 'xasr':
      if (descriptor.xasrSpec === undefined) throw new Error(`speech-multi provider ${descriptor.id} has no X-ASR spec`)
      return xasrProviderInfo(descriptor.xasrSpec)
  }
}

function initialSteps(descriptor: ProviderDescriptor): SpeechPreparationStep[] {
  if (descriptor.kind === 'mimo' || descriptor.kind === 'xasr') return []
  return (['check', 'model', 'verify', 'load'] as const).map((kind) => ({ kind, status: kind === 'check' ? 'complete' : 'pending' }))
}

function hotwordsFor(descriptor: ProviderDescriptor, config: Config): readonly string[] | undefined {
  switch (descriptor.kind) {
    case 'onnx':
      return config.hotwordsEnabled && descriptor.model !== undefined
        && config.hotwordsModels.includes(descriptor.model.family)
        ? mergeHotwords(config.hotwords)
        : []
    case 'gpu':
      return config.hotwordsEnabled ? mergeHotwords(config.hotwords) : []
    case 'mimo':
    case 'xasr':
      return undefined
  }
}

/** One registered DSH provider whose inference runs in the shared backend. */
export class EngineSpeechProvider implements SpeechPreparation {
  readonly info: SpeechProviderInfo
  private readonly client: EngineClient
  private readonly listeners = new Set<() => void>()
  private state: SpeechPreparationState
  private availabilityError: string | undefined
  private recheckHandler: (() => Promise<void>) | undefined
  private live = false
  private disposed = false
  private lastLivePhase: string | undefined
  private readonly stopEvents: () => void

  constructor(
    private readonly ctx: Context,
    private readonly config: Config,
    readonly descriptor: ProviderDescriptor,
    private readonly resolved: ResolvedProvider,
    options: {
      readonly role?: 'plugin' | 'ime' | undefined
      readonly clientId?: string | undefined
      readonly onReady?: (() => void) | undefined
      readonly onStateChange?: (() => void) | undefined
    } = {},
  ) {
    this.info = infoFor(descriptor, resolved)
    this.state = { phase: 'unprepared', steps: initialSteps(descriptor) } as SpeechPreparationState
    this.client = new EngineClient({
      dataRoot: config.dataRoot,
      providerId: descriptor.id,
      role: options.role ?? 'plugin',
      clientId: options.clientId,
    })
    this.stopEvents = this.client.onEvent((event) => {
      if (event.event !== 'state') return
      const next = event.data
      if (typeof next !== 'object' || next === null || typeof (next as { phase?: unknown }).phase !== 'string') return
      this.state = next as SpeechPreparationState
      this.live = true
      const phase = (next as { phase: string }).phase
      if (phase === 'ready' && this.lastLivePhase !== 'ready') options.onReady?.()
      this.lastLivePhase = phase
      this.publish()
      options.onStateChange?.()
    })
    void this.refreshLocal()
  }

  /** Refresh the disk-only state when no backend has answered yet. */
  async refreshLocal(): Promise<void> {
    if (this.disposed) return
    if (this.live && this.state.phase === 'ready') return
    try {
      const local = await inspectProviderLocal(this.descriptor, this.config, this.resolved)
      if (this.disposed || this.live) return
      this.state = local as unknown as SpeechPreparationState
      this.publish()
    } catch (error) {
      this.ctx.logger.debug?.(`speech-multi could not inspect ${this.descriptor.id}: ${String(error)}`)
    }
  }

  /** @returns the current preparation state, or the VRAM availability failure for this selection. */
  snapshot(): SpeechPreparationState {
    if (this.availabilityError !== undefined) return { phase: 'failed', message: this.availabilityError }
    return this.state
  }

  /** @param listener - invalidation callback. @returns its disposer. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /**
   * Mark this provider unusable after a failed GPU pre-check, or clear that state.
   * @param message - failure text, or undefined to clear.
   */
  setUnavailable(message: string | undefined): void {
    if (this.availabilityError === message) return
    this.availabilityError = message
    this.publish()
  }

  /** Register a callback invoked to re-check GPU VRAM availability before failing. */
  setRecheckHandler(handler: (() => Promise<void>) | undefined): void {
    this.recheckHandler = handler
  }

  private publish(): void {
    for (const listener of this.listeners) listener()
  }

  prepare(options: SpeechPreparationOptions = {}): void {
    if (options.downloadSource !== undefined) throw new Error('speech-multi download source is unavailable')
    if (this.availabilityError !== undefined) {
      if (this.recheckHandler !== undefined) {
        void this.recheckHandler().then(() => {
          if (!this.disposed && this.availabilityError === undefined) this.prepare(options)
        }).catch(() => undefined)
      }
      this.publish()
      return
    }
    const steps = this.state.steps ?? initialSteps(this.descriptor)
    this.state = {
      phase: 'loading',
      step: 'check',
      startedAt: Date.now(),
      steps: steps.map((step): SpeechPreparationStep => step.kind === 'check' ? { kind: step.kind, status: 'running', startedAt: Date.now() } : step),
    } as SpeechPreparationState
    this.publish()
    void this.client.prepare().then(async () => {
      const status = await this.client.status().catch(() => undefined)
      if (this.disposed || status === undefined) return
      if (typeof status.preparation === 'object' && status.preparation !== null
        && typeof (status.preparation as { phase?: unknown }).phase === 'string') {
        this.state = status.preparation as SpeechPreparationState
        this.live = true
        this.publish()
      }
    }).catch((error: unknown) => {
      if (this.disposed) return
      this.state = { phase: 'failed', message: error instanceof Error ? error.message : String(error) }
      this.publish()
    })
  }

  async cancel(): Promise<void> {
    if (this.disposed) return
    try {
      await this.client.cancel()
    } catch (error) {
      this.ctx.logger.warn(`speech-multi could not cancel ${this.descriptor.id} preparation: ${String(error)}`)
    }
  }

  async transcribe(input: SpeechInput, signal: AbortSignal): Promise<Transcript> {
    if (this.availabilityError !== undefined) await this.recheckHandler?.()
    if (this.availabilityError !== undefined) throw new Error(this.availabilityError)
    const hotwords = hotwordsFor(this.descriptor, this.config)
    const result = await this.client.transcribe({
      audio: input.audio,
      language: input.language,
      ...hotwords === undefined ? {} : { hotwords },
    }, signal)
    return {
      text: result.text,
      audioSeconds: result.audioSeconds,
      inferenceSeconds: result.inferenceSeconds,
    }
  }

  /** Ask the already-running backend to unload its model; never starts one. */
  async unloadExisting(): Promise<void> {
    await this.client.unloadExisting().catch(() => false)
  }

  /** Drop the active socket without disposing the adapter so idle backends can exit. */
  disconnect(): void {
    this.client.disconnect()
  }

  /** Disconnect from the backend without stopping it. */
  async dispose(): Promise<void> {
    this.disposed = true
    this.stopEvents()
    this.client.close()
    this.listeners.clear()
  }
}
