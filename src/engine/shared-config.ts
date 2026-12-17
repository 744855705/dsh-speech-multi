/**
 * The machine-level configuration shared by the plugin, the engine and the IME.
 *
 * `<dataRoot>/config.json` is the runtime source of truth. The plugin is its single writer: it
 * mirrors its settings there on activation and whenever the host re-applies its configuration.
 * The engine and the IME only read the file; the IME keeps its own per-user settings elsewhere.
 */
import { readFile } from 'node:fs/promises'
import { mkdirSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { randomBytes } from 'node:crypto'
import { Config as ConfigSchema, type Config } from '../config.ts'
import { acquireFileLock } from './file-lock.ts'
import { writeJsonState } from './state-file.ts'

/** Version written into the shared file. */
export const SHARED_CONFIG_VERSION = 1

/** Fields that belong to the machine rather than to one client. */
export type SharedConfig = Pick<Config,
  | 'dataRoot' | 'releaseBaseUrl' | 'deviceTier' | 'threads'
  | 'vadThreshold' | 'minSilenceSeconds' | 'minSpeechSeconds' | 'maxSpeechSeconds'
  | 'maxRecordingSeconds' | 'maxAudioBytes' | 'prepareTimeoutMs' | 'inferenceTimeoutMs'
  | 'idleTimeoutMs' | 'maxPending' | 'graceMs' | 'maxLogBytes' | 'maxResponseBytes'
  | 'progressIntervalMs' | 'downloadSegments' | 'buildJobs'
  | 'gpuEnabled' | 'gpuLocalRoot' | 'gpuBinary' | 'keepAliveSeconds' | 'gpuDeviceClass'
  | 'gpuRuntimeDir' | 'gpuToolchainRoot' | 'gpuVramOverrideBytes' | 'gpuBackend'
  | 'mimoEnabled' | 'mimoBinary' | 'mimoLocalRoot'>

/** Raised when the shared file exists but cannot be trusted. */
export class SharedConfigError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options)
    this.name = 'SharedConfigError'
  }
}

/** Fields the plugin owns and never writes into the shared file. */
const PLUGIN_ONLY_KEYS = new Set([
  'enabledModels', 'lockFile', 'hotwords', 'hotwordsEnabled', 'hotwordsModels', 'schemaVersion',
])

/** Absolute path of the shared configuration file. */
export function sharedConfigPath(dataRoot: string): string {
  return join(dataRoot, 'config.json')
}

function sharedConfigLockPath(dataRoot: string): string {
  return join(dataRoot, 'config.json.lock')
}

/**
 * Pick the shared subset out of a plugin configuration.
 * @param config - full plugin configuration.
 * @returns the machine-level fields.
 */
export function sharedConfigFromPlugin(config: Config): SharedConfig {
  return {
    dataRoot: config.dataRoot,
    releaseBaseUrl: config.releaseBaseUrl,
    deviceTier: config.deviceTier,
    threads: config.threads,
    vadThreshold: config.vadThreshold,
    minSilenceSeconds: config.minSilenceSeconds,
    minSpeechSeconds: config.minSpeechSeconds,
    maxSpeechSeconds: config.maxSpeechSeconds,
    ...config.maxRecordingSeconds === undefined ? {} : { maxRecordingSeconds: config.maxRecordingSeconds },
    maxAudioBytes: config.maxAudioBytes,
    prepareTimeoutMs: config.prepareTimeoutMs,
    inferenceTimeoutMs: config.inferenceTimeoutMs,
    idleTimeoutMs: config.idleTimeoutMs,
    maxPending: config.maxPending,
    graceMs: config.graceMs,
    maxLogBytes: config.maxLogBytes,
    maxResponseBytes: config.maxResponseBytes,
    progressIntervalMs: config.progressIntervalMs,
    downloadSegments: config.downloadSegments,
    buildJobs: config.buildJobs,
    gpuEnabled: config.gpuEnabled,
    ...config.gpuLocalRoot === undefined ? {} : { gpuLocalRoot: config.gpuLocalRoot },
    ...config.gpuBinary === undefined ? {} : { gpuBinary: config.gpuBinary },
    keepAliveSeconds: config.keepAliveSeconds,
    gpuDeviceClass: config.gpuDeviceClass,
    ...config.gpuRuntimeDir === undefined ? {} : { gpuRuntimeDir: config.gpuRuntimeDir },
    ...config.gpuToolchainRoot === undefined ? {} : { gpuToolchainRoot: config.gpuToolchainRoot },
    ...config.gpuVramOverrideBytes === undefined ? {} : { gpuVramOverrideBytes: config.gpuVramOverrideBytes },
    ...config.gpuBackend === undefined ? {} : { gpuBackend: config.gpuBackend },
    mimoEnabled: config.mimoEnabled,
    ...config.mimoBinary === undefined ? {} : { mimoBinary: config.mimoBinary },
    ...config.mimoLocalRoot === undefined ? {} : { mimoLocalRoot: config.mimoLocalRoot },
  }
}

/**
 * Default shared configuration for a standalone engine or IME install.
 * @param dataRoot - shared data directory.
 * @returns defaults as a full Config, then reduced to shared fields.
 */
export function defaultSharedConfig(dataRoot: string): SharedConfig {
  const full = ConfigSchema({ dataRoot }) as unknown as Config
  return sharedConfigFromPlugin(full)
}

/**
 * Fill plugin-only fields so the engine's provider modules can use the same Config type.
 * @param shared - shared configuration.
 * @param pluginFields - optional hotword fields for a direct provider call.
 * @returns a complete Config.
 */
export function sharedToConfig(shared: SharedConfig, pluginFields?: {
  readonly hotwords?: readonly string[] | undefined
  readonly hotwordsEnabled?: boolean | undefined
  readonly hotwordsModels?: readonly string[] | undefined
}): Config {
  const defaults = ConfigSchema({ dataRoot: shared.dataRoot }) as unknown as Config
  return {
    ...shared,
    enabledModels: defaults.enabledModels,
    lockFile: defaults.lockFile,
    hotwords: [...pluginFields?.hotwords ?? defaults.hotwords],
    hotwordsEnabled: pluginFields?.hotwordsEnabled ?? defaults.hotwordsEnabled,
    hotwordsModels: [...pluginFields?.hotwordsModels ?? defaults.hotwordsModels],
  }
}

/**
 * Write the shared configuration file atomically.
 *
 * The plugin calls this; there is no merge with unknown keys because the plugin is the single
 * writer. Unknown keys are dropped, which keeps a stale hand-edit from lingering forever.
 * @param config - full plugin configuration.
 */
export async function writeSharedConfig(config: Config): Promise<void> {
  const shared = sharedConfigFromPlugin(config)
  await writeJsonState(sharedConfigPath(config.dataRoot), {
    schemaVersion: SHARED_CONFIG_VERSION,
    ...shared,
  })
}

/**
 * Synchronous write used at plugin activation, where the host expects `apply` to stay synchronous.
 * Atomic rename prevents half-written files; the plugin is the only writer, so no advisory lock
 * is needed here.
 * @param config - full plugin configuration.
 */
export function writeSharedConfigSync(config: Config): void {
  const path = sharedConfigPath(config.dataRoot)
  const temporary = `${path}.${process.pid}.${randomBytes(6).toString('hex')}.tmp`
  try {
    mkdirSync(config.dataRoot, { recursive: true })
    writeFileSync(temporary, `${JSON.stringify({ schemaVersion: SHARED_CONFIG_VERSION, ...sharedConfigFromPlugin(config) }, null, 2)}\n`, { encoding: 'utf8', mode: 0o600 })
    renameSync(temporary, path)
  } catch (error) {
    rmSync(temporary, { force: true })
    throw error
  }
}

/**
 * Read the shared configuration.
 *
 * A missing file means a fresh standalone install and yields defaults. A malformed or future
 * version is refused rather than silently ignored, so a client cannot run with settings the user
 * never chose.
 * @param dataRoot - shared data directory.
 * @returns the effective shared configuration.
 * @throws SharedConfigError when the file is present but damaged or from another schema version.
 */
export async function readSharedConfig(dataRoot: string): Promise<SharedConfig> {
  let text: string
  try {
    text = await readFile(sharedConfigPath(dataRoot), 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return defaultSharedConfig(dataRoot)
    throw new SharedConfigError(`speech-multi cannot read ${sharedConfigPath(dataRoot)}`, { cause: error })
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  } catch (error) {
    throw new SharedConfigError(`speech-multi ${sharedConfigPath(dataRoot)} is not valid JSON`, { cause: error })
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
    throw new SharedConfigError(`speech-multi ${sharedConfigPath(dataRoot)} is not a JSON object`)
  }
  const record = parsed as Record<string, unknown>
  if (record.schemaVersion !== SHARED_CONFIG_VERSION) {
    throw new SharedConfigError(`speech-multi ${sharedConfigPath(dataRoot)} has unsupported schemaVersion ${String(record.schemaVersion)}`)
  }
  const defaults = defaultSharedConfig(dataRoot)
  const effective: Record<string, unknown> = { ...defaults }
  for (const [key, value] of Object.entries(record)) {
    if (PLUGIN_ONLY_KEYS.has(key) || value === undefined) continue
    effective[key] = value
  }
  // Validate the merged result through the same schema the plugin uses. dataRoot cannot be
  // redirected by the file: callers selected it, and a file rewritten by mistake must not move
  // the engine to another directory.
  effective.dataRoot = dataRoot
  const validated = ConfigSchema(effective as Partial<Config>) as unknown as Config
  return sharedConfigFromPlugin(validated)
}

/**
 * Guard a writer against a concurrent writer from another process.
 * Kept here so clients that need a read-modify-write around the shared file use one helper.
 * @param dataRoot - shared data directory.
 * @param run - critical section.
 * @returns the section's result.
 */
export async function withSharedConfigLock<T>(dataRoot: string, run: () => Promise<T>): Promise<T> {
  const lock = await acquireFileLock(sharedConfigLockPath(dataRoot), {
    purpose: 'shared-config',
    waitMs: 10_000,
    pollMs: 25,
    stale: 'clear',
  })
  try {
    return await run()
  } finally {
    await lock.release()
  }
}
