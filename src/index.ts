/**
 * Registers one DSH provider per visible engine provider.
 *
 * Activation asks the bundled `dsh-speech-engine catalog` for the visible providers, mirrors the
 * machine-level settings into `<dataRoot>/config.json`, and registers thin client adapters. No
 * model is downloaded and no worker or GPU server is started here; preparation and transcription
 * are routed by the native provider backends, so the plugin and the system IME share the same
 * backend for a provider.
 */
import { randomBytes } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import type { Context } from '@deepseek-ai/cordis'
import type {} from '@deepseek-ai/dsh-experimental-speech-to-text'
import type {} from '@deepseek-ai/dsh-subprocess'
import { Config, validateConfig, type ModelId } from './config.ts'
import { resolveEngineBinary } from './engine/binary.ts'
import { writeSharedConfigSync } from './engine/shared-config.ts'
import { installLock, readLock } from './lock.ts'
import {
  EngineSpeechProvider,
  type ResolvedProvider,
  type VisibleProviders,
} from './plugin/engine-provider.ts'
import { SelectionSync } from './plugin/selection-sync.ts'

export { Config } from './config.ts'
export const name = 'dsh-speech-multi'
export const inject = ['speechToText', 'subprocess']

interface CatalogResponse {
  readonly tier: string
  readonly maxRecordingSeconds: number
  readonly defaultImeProviderId?: string | null | undefined
  readonly all: readonly ResolvedProvider[]
}

/** Android hosts receive their GPU runtime from the app instead of compiling one locally. */
function withSuppliedRuntime(given: Config): Config {
  if (given.gpuRuntimeDir !== undefined) return given
  if (process.platform !== 'linux') return given
  if (!existsSync('/system/lib64/libc.so') || !existsSync('/vendor/lib64/hw')) return given
  const supplied = process.env.DSH_GPU_RUNTIME?.trim()
  if (supplied === undefined || supplied.length === 0) return given
  return { ...given, gpuRuntimeDir: supplied }
}

/** Resolve the visible provider catalog through the native engine. */
function resolveCatalog(dataRoot: string): VisibleProviders {
  const binary = resolveEngineBinary()
  const output = execFileSync(binary, ['catalog', '--data-root', dataRoot], { encoding: 'utf8', env: process.env, windowsHide: true })
  const parsed = JSON.parse(output) as CatalogResponse
  if (!Array.isArray(parsed.all)) throw new Error('speech-multi engine catalog returned no provider list')
  return {
    all: parsed.all,
    byId: new Map(parsed.all.map((entry) => [entry.descriptor.id, entry])),
    defaultImeProviderId: parsed.defaultImeProviderId ?? undefined,
    tier: parsed.tier,
    maxRecordingSeconds: parsed.maxRecordingSeconds,
  }
}

/**
 * Register the visible providers as separate DSH providers and install the selection lock.
 * @param ctx - host registry, subprocess owner and logger.
 * @param given - validated configuration.
 */
export function apply(ctx: Context, given: Config): void {
  const config = withSuppliedRuntime(given)
  validateConfig(config)
  try {
    // The plugin is the single writer of the shared machine configuration. Engine backends and
    // the IME read this file, so writing it before any provider can be asked to prepare is what
    // makes a plugin-side setting change visible to every client.
    writeSharedConfigSync(config)
  } catch (error) {
    ctx.logger.warn(`speech-multi could not write the shared configuration: ${String(error)}`)
  }
  const visible = resolveCatalog(config.dataRoot)
  const pluginClientId = `plugin:${process.pid}:${randomBytes(6).toString('hex')}`
  const providers = new Map<string, EngineSpeechProvider>()
  const refreshAll = (): void => {
    for (const provider of providers.values()) void provider.refreshLocal()
  }
  for (const resolved of visible.all) {
    const provider = new EngineSpeechProvider(ctx, config, resolved, {
      role: 'plugin',
      clientId: `${pluginClientId}:${resolved.descriptor.id}`,
      onReady: refreshAll,
    })
    providers.set(resolved.descriptor.id, provider)
  }
  const runnableOnnx = visible.all
    .filter((resolved) => resolved.descriptor.kind === 'onnx')
    .map((resolved) => resolved.descriptor.id as ModelId)
  const lock = readLock(config.lockFile, ctx.logger, runnableOnnx)
  ctx.effect(() => {
    const registrations = visible.all.map((resolved) => {
      const provider = providers.get(resolved.descriptor.id)
      if (provider === undefined) throw new Error(`speech-multi lost provider ${resolved.descriptor.id}`)
      return ctx.speechToText.register({
        info: provider.info,
        preparation: provider,
        transcribe: async (input, signal) => await provider.transcribe(input, signal),
      })
    })
    for (const provider of providers.values()) void provider.refreshLocal()
    if (lock !== undefined) {
      ctx.logger.info(`speech-multi lock active (${lock.mode}): ${lock.modelId} via ${config.lockFile}`)
    }
    const releaseLock = lock === undefined ? () => {} : installLock({
      speechToText: ctx.speechToText as never,
      logger: ctx.logger,
    }, lock)
    const selection = new SelectionSync(ctx, config, visible, providers, pluginClientId)
    selection.start()
    return async () => {
      releaseLock()
      await selection.dispose()
      const removals = registrations.map((unregister) => unregister())
      await Promise.all([...providers.values()].map(async (provider) => await provider.dispose()))
      await Promise.all(removals)
    }
  })
}
