/** Deployment configuration for the local recognizers. */
import { cpus, homedir, totalmem } from 'node:os'
import { isAbsolute, join, resolve } from 'node:path'
import z from '@deepseek-ai/schemastery'

/** Registered provider ids; the lock whitelist and device tiers are expressed in these ids. */
export type ModelId = 'multi-xasr' | 'multi-funasr'

const MODEL_IDS: readonly ModelId[] = ['multi-xasr', 'multi-funasr']

/**
 * Model ids in priority order.
 * @returns the ordered id list.
 */
export function modelIds(): readonly ModelId[] {
  return MODEL_IDS
}

/**
 * Whether a value is one of this plugin's model ids.
 * @param value - candidate id.
 * @returns true when the catalog contains it.
 */
export function isModelId(value: string): value is ModelId {
  return (MODEL_IDS as readonly string[]).includes(value)
}

/** Largest delay `setTimeout` accepts. */
const MAX_TIMER_DELAY_MS = 2_147_483_647

/** Most hotword terms a configuration may hold. */
const HOTWORD_CONFIG_LIMIT = 400

/** Preferred GPU backend. */
export type GpuBackend = 'metal' | 'hip' | 'cuda' | 'vulkan' | 'opencl'

/** Release that serves the archives listed in `runtime/assets.json`. */
export const DEFAULT_RELEASE_BASE_URL = 'https://github.com/744855705/dsh-speech-multi/releases/download/models-v1'

/** Expand a leading `~` against the operating-system home. */
function expandHome(value: string, home: string): string {
  if (value === '~') return home
  if (value.startsWith('~/') || value.startsWith('~\\')) return join(home, value.slice(2))
  return value
}

/**
 * Resolve the harness home shared by every profile: `$DSH_HOME`, otherwise `~/.dsh`.
 * @param env - environment to read.
 * @param home - operating-system home.
 * @returns the absolute harness home.
 */
export function defaultHarnessHome(env: Record<string, string | undefined> = process.env, home: string = homedir()): string {
  const configured = env.DSH_HOME?.trim()
  return resolve(configured === undefined || configured.length === 0 ? join(home, '.dsh') : expandHome(configured, home))
}

/**
 * Cache root shared by every profile, independent of the profile directory.
 * @param env - environment to read.
 * @param home - operating-system home.
 * @returns the absolute model root.
 */
export function defaultDataRoot(env: Record<string, string | undefined> = process.env, home: string = homedir()): string {
  return join(defaultHarnessHome(env, home), 'speech-to-text', 'multi')
}

/**
 * Lock file outside the profile, so a profile refresh cannot remove it.
 * @param env - environment to read.
 * @param home - operating-system home.
 * @returns the absolute lock-file path.
 */
export function defaultLockFile(env: Record<string, string | undefined> = process.env, home: string = homedir()): string {
  return join(defaultHarnessHome(env, home), 'speech-multi-lock.json')
}

/** Tier selection: `auto` reads the machine's memory. */
export type DeviceTierChoice = 'auto' | 'light' | 'standard' | 'large'

/** Runtime settings shared by all four providers. */
export interface Config {
  /** Models to register, in registration order; unknown ids are rejected. */
  enabledModels: string[]
  /** Absolute directory holding verified model files and the download cache. */
  dataRoot: string
  /** Release base URL serving the archives named by `runtime/assets.json`. */
  releaseBaseUrl: string
  /** Absolute lock-file path; the plugin only reads it. */
  lockFile: string
  /** Memory tier, or `auto` to derive it from total system memory. */
  deviceTier: DeviceTierChoice
  /** CPU intra-operation threads handed to every worker. */
  threads: number
  /** Extra hotwords appended to the built-in list. */
  hotwords: string[]
  /** Turns the hotword list off without losing it. */
  hotwordsEnabled: boolean
  /** Families that receive the hotword list. */
  hotwordsModels: string[]
  /** Speech probability threshold for voice-activity detection. */
  vadThreshold: number
  /** Silence that separates two speech regions. */
  minSilenceSeconds: number
  /** Shortest speech region kept. */
  minSpeechSeconds: number
  /** Longest speech region before the detector closes it. */
  maxSpeechSeconds: number
  /** Overrides the tier's recording ceiling. */
  maxRecordingSeconds?: number | undefined
  /** Largest WAV accepted from the recorder; 16 MiB covers five minutes of 16 kHz PCM16. */
  maxAudioBytes: number
  /** Deadline for download, expansion and cold model load. */
  prepareTimeoutMs: number
  /** Deadline for one recording after the worker is ready. */
  inferenceTimeoutMs: number
  /**
   * Idle period before a model releases its memory, two hours by default; zero keeps it warm.
   *
   * One setting covers both backends on purpose: a CPU worker and a resident GPU server differ in
   * how they hold memory, not in how long the user expects them to hold it.
   */
  idleTimeoutMs: number
  /** Maximum concurrent transcriptions per model. */
  maxPending: number
  /** Process termination grace period. */
  graceMs: number
  /** Maximum retained worker diagnostic bytes. */
  maxLogBytes: number
  /** Maximum transcript response bytes. */
  maxResponseBytes: number
  /** Minimum interval between download progress updates. */
  progressIntervalMs: number
  /** Parallel range requests for a large archive; 1 downloads in a single stream. */
  downloadSegments: number
  /**
   * Compiler processes used to build the GPU runtime.
   *
   * A HIP build keeps the machine busy for several minutes; using every core finishes it sooner,
   * and the build is a one-off rather than something that runs while the user is typing.
   */
  buildJobs: number
  /** Registers the GPU providers when a usable device is found. */
  gpuEnabled: boolean
  /**
   * Directory that already holds the GGUF files, checked before anything is downloaded.
   *
   * This is how a machine reuses a model set it obtained by other means, and how the plugin is
   * tested before a release exists.
   */
  gpuLocalRoot?: string | undefined
  /** An already-built `llama-mtmd-cli`; setting it skips compiling the runtime. */
  gpuBinary?: string | undefined
  /**
   * Seconds between minimal requests that keep a GPU model resident.
   *
   * On Intel Macs the Metal driver reclaims the weights about five seconds after the last GPU
   * command, so the next recording pays roughly a second to load them again. A one-token request
   * costs milliseconds and keeps them in place. Zero disables it; the default is on only where that
   * reclamation happens.
   */
  keepAliveSeconds: number
  /**
   * Which class of GPU to use.
   *
   * `auto` prefers a discrete card and falls back to the integrated one — a phone or a laptop
   * without a discrete card still has a GPU worth using. `discrete` refuses the integrated part
   * outright, and `integrated` picks it on purpose.
   */
  gpuDeviceClass: 'auto' | 'discrete' | 'integrated'
  /**
   * An already unpacked GPU runtime, with its binaries in `bin` and its libraries in `lib`.
   *
   * Set where the machine cannot build one — a phone, whose Vulkan driver is only reachable through
   * the Android loader — so the plugin uses what is there instead of compiling something that would
   * never see the GPU.
   */
  gpuRuntimeDir?: string | undefined
  /**
   * Root of the cross-compilation toolchain, where a host cannot compile for itself.
   *
   * A bionic toolchain bakes its own prefix into the compiler, so the directory cannot be chosen
   * freely; naming it here keeps the guess out of the build code.
   */
  gpuToolchainRoot?: string | undefined
  /**
   * Device memory to assume instead of the detected figure.
   *
   * The detection estimates how much of the nominal memory a model may use; on a small card that
   * estimate decides whether a model is offered at all. This lets a machine be pinned exactly, and
   * is the escape hatch when the estimate is wrong in either direction.
   */
  gpuVramOverrideBytes?: number | undefined
  /**
   * Preferred GPU backend.
   *
   * Tried first when it can be built on this machine, and ignored otherwise: a configuration that
   * names a backend the machine cannot build falls back to the probe rather than losing GPU support.
   */
  gpuBackend?: GpuBackend | undefined
  /** Registers the MiMo-V2.5-ASR providers backed by the local CrispASR runtime. */
  mimoEnabled: boolean
  /** Absolute path to the CrispASR executable; defaults to `<dataRoot>/crisp/crispasr(.exe)`. */
  mimoBinary?: string | undefined
  /** Directory holding the four MiMo GGUF files; defaults to `<dataRoot>/mimo`. */
  mimoLocalRoot?: string | undefined
}

const DEFAULT_MODELS: string[] = [...modelIds()]

/**
 * Keepalive interval appropriate for this machine.
 *
 * Only the Intel Mac Metal path needs it: the driver there reclaims an idle model, which costs about
 * a second on the next recording. Apple Silicon and the vendor stacks on other systems keep the
 * weights themselves, so the default is off rather than paying to hold memory nobody asked for.
 * @param platform - host platform.
 * @param architecture - host architecture.
 * @returns seconds between keepalive requests, or zero when it is not needed.
 */
export function defaultKeepAliveSeconds(platform: NodeJS.Platform = process.platform,
  architecture: string = process.arch): number {
  return platform === 'darwin' && architecture === 'x64' ? 3 : 0
}

/**
 * Compiler processes to use by default.
 *
 * One compiler per two gigabytes of memory, capped by the core count. A sixteen-core machine with
 * sixteen gigabytes spends its build swapping instead of compiling and finishes later than one
 * running eight at a time; a machine with ample memory keeps every core busy.
 * @param cores - available cores.
 * @param memoryBytes - total memory.
 * @returns a job count between one and the core count.
 */
export function defaultBuildJobs(cores = cpus().length, memoryBytes = totalmem()): number {
  const byMemory = Math.floor(memoryBytes / (2 * 1024 ** 3))
  return Math.max(1, Math.min(cores, byMemory))
}

/** Schema validated at plugin activation. */
export const Config: z<Partial<Config>, Config> = z.object({
  enabledModels: z.array(z.string().min(1)).default(DEFAULT_MODELS),
  dataRoot: z.string().min(1).default(defaultDataRoot()),
  releaseBaseUrl: z.string().min(1).default(DEFAULT_RELEASE_BASE_URL),
  lockFile: z.string().min(1).default(defaultLockFile()),
  deviceTier: z.union([z.const('auto'), z.const('light'), z.const('standard'), z.const('large')]).default('auto'),
  threads: z.natural().min(1).default(8),
  /** Extra hotwords appended to the built-in developer vocabulary. */
  hotwords: z.array(z.string().min(1)).max(HOTWORD_CONFIG_LIMIT).default([]),
  /** Turns the whole hotword list off, keeping the configuration intact. */
  hotwordsEnabled: z.boolean().default(true),
  /**
   * Families that receive the hotword list. Only Fun-ASR reads them as a prompt; X-ASR would
   * have to switch to beam search to use them, which measured worse than greedy on dictation.
   */
  hotwordsModels: z.array(z.string().min(1)).default(['funasr']),
  vadThreshold: z.number().min(0).max(1).default(0.5),
  minSilenceSeconds: z.number().min(0.01).default(0.8),
  minSpeechSeconds: z.number().min(0).default(0.1),
  maxSpeechSeconds: z.number().min(1).max(120).default(29.45),
  maxRecordingSeconds: z.union([z.natural().min(10), z.const(undefined)]),
  maxAudioBytes: z.natural().min(46).default(16 * 1024 * 1024),
  prepareTimeoutMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(3_600_000),
  inferenceTimeoutMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(600_000),
  idleTimeoutMs: z.natural().max(MAX_TIMER_DELAY_MS).default(7_200_000),
  maxPending: z.natural().min(1).default(2),
  graceMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(1000),
  maxLogBytes: z.natural().min(1).default(64 * 1024),
  maxResponseBytes: z.natural().min(1).default(256 * 1024),
  progressIntervalMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(150),
  downloadSegments: z.natural().min(1).max(16).default(8),
  buildJobs: z.natural().min(1).max(64).default(defaultBuildJobs()),
  gpuEnabled: z.boolean().default(true),
  gpuLocalRoot: z.union([z.string().min(1), z.const(undefined)]),
  gpuBinary: z.union([z.string().min(1), z.const(undefined)]),
  keepAliveSeconds: z.natural().max(60).default(defaultKeepAliveSeconds()),
  gpuDeviceClass: z.union([z.const('auto'), z.const('discrete'), z.const('integrated')]).default('auto'),
  gpuRuntimeDir: z.union([z.string().min(1), z.const(undefined)]),
  gpuToolchainRoot: z.union([z.string().min(1), z.const(undefined)]),
  gpuBackend: z.union([z.const('metal'), z.const('hip'), z.const('cuda'), z.const('vulkan'), z.const('opencl'), z.const(undefined)]),
  gpuVramOverrideBytes: z.union([z.natural(), z.const(undefined)]),
  mimoEnabled: z.boolean().default(true),
  mimoBinary: z.union([z.string().min(1), z.const(undefined)]),
  mimoLocalRoot: z.union([z.string().min(1), z.const(undefined)]),
})

/**
 * Validate deployment-varying choices before registration.
 * @param config - schema-validated configuration.
 * @throws when a path is relative, a model id is unknown, or the release URL is unusable.
 */
export function validateConfig(config: Config): void {
  // A relative path would resolve against wherever the engine was started, which is not a place the
  // user chose; the runtime and the data directory both have to be named outright.
  for (const path of [config.dataRoot, config.lockFile, config.gpuLocalRoot, config.gpuRuntimeDir,
    config.gpuToolchainRoot, config.gpuBinary, config.mimoBinary, config.mimoLocalRoot]
    .filter((value): value is string => value !== undefined)) {
    if (!isAbsolute(path)) throw new Error(`speech-multi paths must be absolute: ${path}`)
  }
  const known = new Set<string>(modelIds())
  for (const id of config.enabledModels) {
    if (!known.has(id)) throw new Error(`speech-multi does not register ${id}`)
  }
  if (config.enabledModels.length === 0) throw new Error('speech-multi requires at least one model')
  let url: URL
  try {
    url = new URL(config.releaseBaseUrl)
  } catch (error) {
    throw new Error('speech-multi releaseBaseUrl is not a valid URL', { cause: error })
  }
  if (url.protocol !== 'https:' || url.username !== '' || url.password !== '') {
    throw new Error('speech-multi releaseBaseUrl must be HTTPS without credentials')
  }
}

/**
 * Narrow the configured ids to real catalog ids.
 * @param ids - configured ids, already validated.
 * @returns the same list typed as model ids.
 */
export function enabledModelIds(ids: readonly string[]): readonly ModelId[] {
  return ids.filter((id): id is ModelId => modelIds().includes(id as ModelId))
}
