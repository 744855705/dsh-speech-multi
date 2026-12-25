/**
 * Building llama.cpp on the machine that will run it.
 *
 * The runtime is compiled locally rather than downloaded as a binary: a build compiled here picks
 * the machine's own instruction set and GPU target, and avoids the ABI differences that break a
 * copied binary. The pinned source comes from the same release as the models, so a version bump is
 * one upload rather than a network fetch from a project nobody controls.
 */
import { execFileSync, spawn } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { access, constants, mkdir, readdir, rm, stat } from 'node:fs/promises'
import { basename, dirname, join } from 'node:path'
import type { Config } from '../config.ts'
import { acquirePrepareLock } from '../engine/prepare-lock.ts'
import { assetFor, type AssetManifest } from '../runtime/assets.ts'
import type { DownloadProgress } from '../runtime/download.ts'
import { fetchArchive } from '../runtime/prepare.ts'
import { extractZip } from '../runtime/zip.ts'
import { amdGpuTargets, cudaArchitecture, type GpuBackend } from './backend.ts'
import { currentPlatform, terminateTree, type PlatformProfile } from './platform.ts'
import { hostProfile } from './host.ts'

/** Pinned runtime source, published beside the models. */
export const LLAMA_SOURCE_ARCHIVE = 'llama.cpp-1.2.0.zip'

/** Prefix of every directory this module owns inside the data root. */
const SOURCE_PREFIX = 'llama.cpp-'

/**
 * Version of the pinned runtime, taken from the archive name.
 *
 * It keys the source tree, the build directory and the shared-build lock, so publishing a newer
 * archive in a later plugin release rebuilds instead of silently reusing the binary built from the
 * previous one.
 * @returns the version found in {@link LLAMA_SOURCE_ARCHIVE}.
 */
export function llamaVersion(): string {
  const match = /llama\.cpp-(.+)\.zip$/u.exec(LLAMA_SOURCE_ARCHIVE)
  if (match?.[1] === undefined) throw new Error(`speech-multi cannot read a version from ${LLAMA_SOURCE_ARCHIVE}`)
  return match[1]
}

/**
 * Directory holding the extracted source for one version.
 * @param config - plugin configuration.
 * @returns the absolute path.
 */
export function sourceDirectory(config: Config): string {
  return join(config.dataRoot, 'gpu', `${SOURCE_PREFIX}${llamaVersion()}`)
}

/**
 * The profile that governs this host.
 *
 * Not `currentPlatform()`: inside a PRoot Ubuntu the platform is linux while the machine is
 * Android, and every one of those differences — the cross toolchain, the loader check, a supplied
 * runtime being the fallback — lives in the profile. Asking the platform instead of the host is how
 * a build ends up compiled by the guest's gcc, which cannot reach the GPU.
 * @param config - plugin configuration.
 * @returns the profile to use.
 */
function hostProfileFor(config: Config): PlatformProfile {
  return hostProfile(config)
}

/** CMake flags per backend. */
/** Every backend a runtime can be built for. */
export const GPU_BACKENDS: readonly GpuBackend[] = ['metal', 'hip', 'cuda', 'vulkan', 'opencl']

const BACKEND_FLAGS: Readonly<Record<GpuBackend, readonly string[]>> = {
  metal: ['-DGGML_METAL=ON', '-DCMAKE_BUILD_RPATH_USE_ORIGIN=ON'],
  hip: ['-DGGML_HIP=ON'],
  cuda: ['-DGGML_CUDA=ON'],
  vulkan: ['-DGGML_VULKAN=ON'],
  // OpenCL is the only backend that produces correct results on Adreno: the Vulkan quantised
  // kernels mangle Q8 and Q4 there, while OpenCL handles every precision.
  opencl: ['-DGGML_OPENCL=ON', '-DGGML_VULKAN=OFF'],
}

/**
 * CMake flags that select one backend.
 * @param backend - backend to build.
 * @returns the flags, or an empty list for a backend that needs none.
 */
export function backendFlags(backend: GpuBackend): readonly string[] {
  return BACKEND_FLAGS[backend] ?? []
}

/** Inputs for resolving the runtime binary. */
export interface BuildInput {
  readonly config: Config
  readonly manifest: AssetManifest
  readonly backend: GpuBackend
  /**
   * Name of the device the user selected.
   *
   * A HIP build compiles one kernel set per architecture it is told about, and asking for every
   * architecture the toolkit knows doubles the build for cards the machine does not have.
   */
  readonly deviceName?: string | undefined
  readonly signal: AbortSignal
  /** Reports a human-readable step, so the settings page can show what is happening. */
  readonly onStep?: ((step: string) => void) | undefined
  /** Reports download bytes while fetching the runtime archive. */
  readonly onDownload?: ((progress: DownloadProgress) => void) | undefined
  /** Reports something the user should know about but which did not stop the build. */
  readonly onNotice?: ((message: string) => void) | undefined
}

/**
 * Where the resident runtime lives for one backend.
 *
 * This is the server, not the batch CLI: the providers keep the weights loaded, and pointing them
 * at the CLI is what silently disabled residency for a whole round of testing.
 * @param config - plugin configuration.
 * @param backend - backend it was compiled for.
 * @returns the absolute path to `llama-server`.
 */
/** Names of the two runtimes a build produces. */
export type RuntimeKind = 'server' | 'batch'

/** File stem for each runtime. */
const RUNTIME_STEMS: Readonly<Record<RuntimeKind, string>> = {
  server: 'llama-server',
  batch: 'llama-mtmd-cli',
}

/**
 * Directories a finished build may have put its executables in.
 *
 * Single-configuration generators write beside each other; Visual Studio and Xcode insert the
 * configuration name, and it can appear on either side of `bin`. Rather than guess which generator
 * ran, every layout is tried and the first that exists is taken — on every platform, because the
 * generator is chosen by the machine and not by the operating system.
 */
const OUTPUT_DIRECTORIES: readonly (readonly string[])[] = [
  ['bin'],
  ['bin', 'Release'],
  ['bin', 'RelWithDebInfo'],
  ['bin', 'Debug'],
  ['Release', 'bin'],
  ['RelWithDebInfo', 'bin'],
  ['Debug', 'bin'],
]

/**
 * Every path a runtime may have been written to.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @param kind - which runtime.
 * @returns candidate absolute paths, most likely first.
 */
export function runtimePaths(config: Config, backend: GpuBackend, kind: RuntimeKind): string[] {
  const root = buildDirectory(config, backend)
  const file = `${RUNTIME_STEMS[kind]}${hostProfileFor(config).executableSuffix}`
  return OUTPUT_DIRECTORIES.map((segments) => join(root, ...segments, file))
}

/**
 * First candidate that exists, without touching the file system twice.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @param kind - which runtime.
 * @returns the path, or undefined when none of the layouts has it.
 */
export function findRuntimeSync(config: Config, backend: GpuBackend, kind: RuntimeKind): string | undefined {
  return runtimePaths(config, backend, kind).find((candidate) => existsSync(candidate))
}

/** Resolved runtimes, so the layout is decided once per build. */
const RESOLVED = new Map<string, string>()

/**
 * Resolve and remember where a runtime ended up.
 *
 * Repeats the search after a successful build, because the directory a generator chose is only known
 * once it has run.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @param kind - which runtime.
 * @returns the path, or undefined when it is not built.
 */
/**
 * Resolve a runtime from this build only, ignoring anything supplied.
 *
 * The distinction matters on a host that cross-compiles: there, a supplied runtime is a fallback,
 * and asking the preference-ordered resolver whether the build is done would answer yes whenever the
 * fallback exists and skip the build entirely.
 * @param config - plugin configuration.
 * @param backend - backend it serves.
 * @param kind - which runtime.
 * @returns the built binary, or undefined when the build has not produced one.
 */
export async function resolveBuiltRuntime(config: Config, backend: GpuBackend,
  kind: RuntimeKind): Promise<string | undefined> {
  const platform = hostProfileFor(config)
  for (const candidate of runtimePaths(config, backend, kind)) {
    if (await isUsableBinary(candidate, platform)) return candidate
  }
  return undefined
}

export async function resolveRuntime(config: Config, backend: GpuBackend, kind: RuntimeKind): Promise<string | undefined> {
  const key = `${config.dataRoot}|${backend}|${kind}`
  const platform = hostProfileFor(config)
  const cached = RESOLVED.get(key)
  if (cached !== undefined && (await isUsableBinary(cached, platform))) return cached
  for (const candidate of runtimeCandidates(config, backend, kind)) {
    if (await isUsableBinary(candidate, platform)) {
      RESOLVED.set(key, candidate)
      return candidate
    }
  }
  RESOLVED.delete(key)
  return undefined
}

/**
 * Everything a runtime may be, in the order it should be tried.
 *
 * An explicitly configured binary wins: on a machine that cannot build one, that is the only path
 * that works, and the batch fallback used to ignore it and hand an empty string to a spawn.
 * @param config - plugin configuration.
 * @param backend - backend it serves.
 * @param kind - which runtime.
 * @returns candidate paths, most specific first.
 */
export function runtimeCandidates(config: Config, backend: GpuBackend, kind: RuntimeKind): string[] {
  const supplied = config.gpuBinary
  const runtime = config.gpuRuntimeDir
  const stem = RUNTIME_STEMS[kind]
  const suffix = hostProfileFor(config).executableSuffix
  const fromBuild = runtimePaths(config, backend, kind)
  const fromOffer = [
    ...supplied === undefined ? [] : [supplied],
    ...runtime === undefined ? [] : [join(runtime, 'bin', `${stem}${suffix}`)],
  ]
  // A host that cross-compiles exists to produce its own runtime, so a supplied one only stands in
  // when the build cannot be had; everywhere else what the user supplied is the deliberate choice.
  return hostProfileFor(config).runtimePreference === 'build-first'
    ? [...fromBuild, ...fromOffer]
    : [...fromOffer, ...fromBuild]
}

/**
 * The path the build is expected to produce.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @returns the preferred path, whether or not it exists.
 */
export function builtBinary(config: Config, backend: GpuBackend): string {
  return runtimeCandidates(config, backend, 'server')[0]
    ?? join(buildDirectory(config, backend), 'bin', 'llama-server')
}

/**
 * Where the batch runtime lives, used when the resident server cannot start.
 * @param config - plugin configuration.
 * @param backend - backend it was compiled for.
 * @returns the absolute path to `llama-mtmd-cli`.
 */
export function batchBinary(config: Config, backend: GpuBackend): string {
  return runtimeCandidates(config, backend, 'batch')[0]
    ?? join(buildDirectory(config, backend), 'bin', 'llama-mtmd-cli')
}

/**
 * Where one version and backend are compiled.
 * @param config - plugin configuration.
 * @param backend - backend the build targets.
 * @returns the absolute path to the CMake binary directory.
 */
export function buildDirectory(config: Config, backend: GpuBackend): string {
  return join(config.dataRoot, 'gpu', `build-${llamaVersion()}-${backend}`)
}

/**
 * Whether a path is executable.
 * @param path - absolute path.
 * @returns true when the file exists and carries the execute bit.
 */
export async function isUsableBinary(path: string,
  platform: PlatformProfile): Promise<boolean> {
  try {
    // A build interrupted half way leaves a file behind. Treating mere existence as success would
    // hand that file to the runtime and fail on every transcription instead of rebuilding once.
    await access(path, constants.X_OK)
    const stats = await stat(path)
    if (!stats.isFile() || stats.size === 0) return false
    // The format decides, not the size: a Windows launcher is a few kilobytes with the engine in a
    // DLL beside it, so a size floor rejects a build that runs perfectly well.
    return await platform.isRunnableImage(path)
  } catch {
    return false
  }
}

/** One build in progress, shared by every provider that needs it. */
interface RunningBuild {
  /** Settles when the build does; assigned once the factory starts. */
  promise: Promise<string>
  readonly controller: AbortController
  /** Callers still interested; the build is abandoned when this reaches zero. */
  waiters: number
}

/**
 * Path of the HIP compiler, when this machine has one.
 * @param platform - profile supplying the tool location.
 * @returns the executable, or undefined.
 */
function hipCompiler(platform: PlatformProfile): string | undefined {
  const bin = platform.rocmBin()
  if (bin === undefined) return undefined
  const name = `hipcc${platform.executableSuffix}`
  return join(bin, name)
}

/**
 * Read the generator a build directory was configured with.
 * @param build - CMake binary directory.
 * @returns the generator name, or undefined when there is no cache.
 */
export function cachedGenerator(build: string): string | undefined {
  try {
    const text = readFileSync(join(build, 'CMakeCache.txt'), 'utf8')
    return /^CMAKE_GENERATOR:INTERNAL=(.*)$/mu.exec(text)?.[1]?.trim()
  } catch {
    return undefined
  }
}

/**
 * Drop a build directory that was configured with a different generator.
 *
 * CMake refuses to reuse one, and the object files are worth nothing anyway: the directory is keyed
 * by version and backend, so a machine that once configured with one generator could otherwise never
 * build that backend again without the user finding and deleting the directory by hand.
 * @param build - CMake binary directory.
 * @param generator - arguments that select the generator now in use.
 * @returns true when an incompatible directory was removed.
 */
export async function forgetIncompatibleCache(build: string,
  generator: readonly string[] | undefined): Promise<boolean> {
  const previous = cachedGenerator(build)
  if (previous === undefined || generator === undefined) return false
  const index = generator.indexOf('-G')
  const requested = index < 0 ? 'Unix Makefiles' : generator[index + 1]
  if (requested === undefined || previous === requested) return false
  await rm(build, { recursive: true, force: true })
  return true
}

/**
 * Whether this machine can compile Metal shaders.
 *
 * The compiler comes with Xcode rather than with the command line tools, so a machine can look
 * ready — `xcrun` exists — and still be unable to build the backend.
 * @returns true when `xcrun` can find the Metal front end.
 */
export function hasMetalCompiler(): boolean {
  if (currentPlatform().id !== 'darwin') return false
  try {
    execFileSync('xcrun', ['-sdk', 'macosx', '-f', 'metal'], { encoding: 'utf8', timeout: 15_000, stdio: ['ignore', 'pipe', 'ignore'] })
    return true
  } catch {
    return false
  }
}

/** Builds already under way, keyed by data root and backend. */
const RUNNING = new Map<string, RunningBuild>()

/** Listeners told when a runtime became available. */
const BUILT = new Set<() => void>()

/**
 * Subscribe to runtime availability.
 *
 * The runtime is shared, so the provider that happened to prepare first builds it for every model.
 * Without this, the other providers keep the "unprepared" state they published at activation until
 * the user prepares each of them in turn.
 * @param listener - called after a successful build or when an existing binary is found.
 * @returns its disposer.
 */
export function onRuntimeAvailable(listener: () => void): () => void {
  BUILT.add(listener)
  return () => {
    BUILT.delete(listener)
  }
}

/**
 * Announce that a runtime is usable.
 *
 * Called from the build path: the first provider to prepare pays for the compile, and every other
 * provider needs to re-check the disk once that finishes.
 */
export function notifyRuntimeAvailable(): void {
  for (const listener of BUILT) listener()
}

/**
 * Join an in-flight build instead of starting a second one.
 *
 * Several GPU providers share one binary, and preparing two models at once must not extract the
 * source twice or run two compilers over the same build directory. Cancellation is counted rather
 * than forwarded: a provider that gives up stops waiting, and the build itself is only stopped once
 * nobody is waiting for it, so cancelling one preparation cannot destroy another's work.
 * @param key - data root and backend identifying the binary.
 * @param factory - starts the build; receives the signal that governs its lifetime.
 * @param signal - the caller's cancellation.
 * @returns the binary path.
 */
export async function sharedBuild(key: string, factory: (signal: AbortSignal) => Promise<string>,
  signal?: AbortSignal | undefined): Promise<string> {
  let running = RUNNING.get(key)
  if (running === undefined) {
    const controller = new AbortController()
    const created: RunningBuild = { controller, waiters: 0, promise: Promise.resolve('') }
    created.promise = factory(controller.signal).finally(() => {
      RUNNING.delete(key)
    })
    RUNNING.set(key, created)
    running = created
  }
  const joined = running
  joined.waiters += 1
  let released = false
  const release = (): void => {
    if (released) return
    released = true
    joined.waiters -= 1
    if (joined.waiters <= 0 && !joined.controller.signal.aborted) joined.controller.abort()
  }
  if (signal === undefined) {
    try {
      return await joined.promise
    } finally {
      release()
    }
  }
  return await new Promise<string>((resolve, reject) => {
    const abort = (): void => {
      release()
      reject(new Error('speech-multi build cancelled'))
    }
    if (signal.aborted) {
      abort()
      return
    }
    signal.addEventListener('abort', abort, { once: true })
    joined.promise.then((value) => {
      signal.removeEventListener('abort', abort)
      release()
      resolve(value)
    }, (error: unknown) => {
      signal.removeEventListener('abort', abort)
      release()
      reject(error)
    })
  })
}

/**
 * Resolve the runtime binary, compiling it when needed.
 * @param input - configuration, manifest, backend and cancellation.
 * @returns the absolute path to `llama-mtmd-cli`.
 * @throws when the source is missing, the toolchain rejects the build, or cancellation fired.
 */
export async function ensureLlamaBinary(input: BuildInput): Promise<string> {
  // A supplied binary is used as-is by compileRuntime, and an already built pair needs no work;
  // do not take the preparation lock just to rediscover either fact.
  if (input.config.gpuBinary !== undefined) return input.config.gpuBinary
  if (hostProfileFor(input.config).runtimePreference !== 'build-first') {
    const existing = await resolveRuntime(input.config, input.backend, 'server')
    if (existing !== undefined) return existing
  }
  const builtServer = await resolveBuiltRuntime(input.config, input.backend, 'server')
  const builtBatch = await resolveBuiltRuntime(input.config, input.backend, 'batch')
  if (builtServer !== undefined && builtBatch !== undefined) {
    notifyRuntimeAvailable()
    return builtServer
  }
  const key = `${input.config.dataRoot}|${input.backend}|${llamaVersion()}`
  // The extracted llama.cpp source tree is shared by every backend, so the lock must serialise
  // source download/extraction across backends too, not only a single backend's build directory.
  const lockName = `llama-${llamaVersion().replace(/[^A-Za-z0-9._-]/gu, '_')}`
  let announced = false
  const lock = await acquirePrepareLock(input.config.dataRoot, lockName, {
    purpose: `build llama.cpp ${llamaVersion()} (${input.backend})`,
    fields: { provider: 'llama.cpp', backend: input.backend, version: llamaVersion() },
    signal: input.signal,
    onWaiting: (owner) => {
      if (announced) return
      announced = true
      input.onNotice?.(`speech-multi is waiting for ${owner?.purpose ?? 'another llama.cpp preparation'} (pid ${owner?.pid ?? 'unknown'})`)
    },
  })
  try {
    return await sharedBuild(key, async (signal) => await buildOnce({ ...input, signal }), input.signal)
  } finally {
    await lock.release()
  }
}

/**
 * Perform one build.
 * @param input - configuration, manifest, backend and cancellation.
 * @returns the absolute path to `llama-mtmd-cli`.
 */
async function buildOnce(input: BuildInput): Promise<string> {
  try {
    return await compileRuntime(input)
  } catch (error) {
    if (input.signal.aborted) throw error
    // Only a host that cross-compiles treats a supplied runtime as the fallback, and only it reaches
    // here with one to fall back to; on every other platform a build failure is the answer.
    if (hostProfileFor(input.config).runtimePreference !== 'build-first') throw error
    const supplied = await resolveRuntime(input.config, input.backend, 'server')
    if (supplied === undefined) throw error
    input.onNotice?.(`speech-multi could not build the GPU runtime, using the supplied one: ${String(error)}`)
    notifyRuntimeAvailable()
    return supplied
  }
}

async function compileRuntime(input: BuildInput): Promise<string> {
  if (input.config.gpuBinary !== undefined) return input.config.gpuBinary
  const server = await resolveBuiltRuntime(input.config, input.backend, 'server')
  const batch = await resolveBuiltRuntime(input.config, input.backend, 'batch')
  if (server !== undefined && batch !== undefined) {
    notifyRuntimeAvailable()
    return server
  }
  input.signal.throwIfAborted()

  const root = join(input.config.dataRoot, 'gpu')
  await mkdir(root, { recursive: true })
  // The archive is cached under the data root, and this path builds before any model has created it.
  await mkdir(join(input.config.dataRoot, '.cache'), { recursive: true })
  const source = sourceDirectory(input.config)
  if (!(await exists(join(source, 'CMakeLists.txt')))) {
    input.onStep?.('download')
    const record = assetFor(input.manifest, LLAMA_SOURCE_ARCHIVE)
    const archive = await fetchArchive({
      dataRoot: input.config.dataRoot,
      baseUrl: input.config.releaseBaseUrl,
      manifest: input.manifest,
      signal: input.signal,
      progressIntervalMs: input.config.progressIntervalMs,
      segments: input.config.downloadSegments,
      ...input.onDownload === undefined ? {} : { onProgress: input.onDownload },
    }, LLAMA_SOURCE_ARCHIVE, record)
    input.onStep?.('extract')
    await rm(source, { recursive: true, force: true })
    await extractZip(archive, root)
    await adoptSource(root, source)
  }

  input.signal.throwIfAborted()
  input.onStep?.('compile')
  if (input.backend === 'metal' && !hasMetalCompiler()) {
    // Xcode's command line tools do not ship the Metal front end, so the build would fail deep inside
    // ggml after a download and several minutes of compiling. Say what to install instead.
    throw new Error('speech-multi needs the Metal shader compiler: install Xcode, then prepare again')
  }
  const build = buildDirectory(input.config, input.backend)
  const platform = hostProfileFor(input.config)
  if (platform.runtimeSource === 'external') {
    // Compiling here would produce a binary that binds this host's loader and never sees the GPU,
    // so a supplied runtime is required and its absence is reported as such.
    const supplied = await resolveRuntime(input.config, input.backend, 'server')
      ?? await resolveRuntime(input.config, input.backend, 'batch')
    if (supplied === undefined) {
      throw new Error('speech-multi needs a supplied GPU runtime on this host: set gpuRuntimeDir or gpuBinary')
    }
    input.onStep?.('done')
    notifyRuntimeAvailable()
    return supplied
  }
  // The build environment comes first: on Windows nmake lives inside it, so choosing a generator
  // against the caller's PATH would miss the one that is actually available.
  const environment = platform.buildEnvironment()
  const generator = platform.generatorArguments(environment)
  await forgetIncompatibleCache(build, generator)
  if (generator === undefined) {
    // Configuring with the default generator would hand GPU sources to a compiler that cannot build
    // them, and the failure arrives twenty minutes later with no mention of the cause.
    throw new Error('speech-multi needs ninja or nmake to build the GPU runtime on Windows; install one and prepare again')
  }
  // A cross build names its compilers in a toolchain file; a native one has none and is unaffected.
  const toolchain = await platform.toolchain(join(root, 'toolchain'))
  await run('cmake', [
    '-S', source,
    '-B', build,
    ...generator,
    '-DCMAKE_BUILD_TYPE=Release',
    '-DLLAMA_CURL=OFF',
    ...toolchain === undefined ? [] : [`-DCMAKE_TOOLCHAIN_FILE=${toolchain.toolchainFile}`],
    ...BACKEND_FLAGS[input.backend],
    ...platform.configureArguments({
      backend: input.backend,
      amdTargets: input.backend === 'hip' ? amdGpuTargets(platform, input.deviceName) : undefined,
      hipcc: hipCompiler(platform),
      cudaArchitecture: input.backend === 'cuda' ? cudaArchitecture() : undefined,
      msvc: environment !== undefined,
    }),
  ], input.signal, environment)
  // Both targets are built: the server is what runs, and the CLI is the fallback used when it
  // cannot start, so neither may be missing from a finished build.
  await run('cmake', [
    '--build', build, '-j', String(input.config.buildJobs),
    '--target', 'llama-server', 'llama-mtmd-cli',
    ...platform.buildArguments(),
  ], input.signal, environment)
  const produced = await resolveRuntime(input.config, input.backend, 'server')
  if (produced === undefined) {
    throw new Error(`llama.cpp build finished without producing any of: ${runtimePaths(input.config, input.backend, 'server').join(', ')}`)
  }
  await platform.afterBuild(dirname(produced))
  await discardOtherVersions(input.config)
  notifyRuntimeAvailable()
  return produced
}

/**
 * Remove builds and sources left over from a previous version.
 *
 * Each version owns its own directories, so a bump would otherwise leave the previous compiler
 * output on disk forever. Deletion happens only after the new binary is proven usable, so a failed
 * upgrade still has the old tree to fall back on.
 * @param config - plugin configuration.
 * @returns the entries removed.
 */
export async function discardOtherVersions(config: Config): Promise<string[]> {
  const root = join(config.dataRoot, 'gpu')
  // Derived from the backend union rather than listed by hand: a backend added later would
  // otherwise be cleaned up as an unknown directory right after it finished building.
  const keep = new Set<string>([
    `${SOURCE_PREFIX}${llamaVersion()}`,
    ...GPU_BACKENDS.map((backend) => `build-${llamaVersion()}-${backend}`),
  ])
  const entries = await readdir(root, { withFileTypes: true }).catch(() => [])
  const removed: string[] = []
  for (const entry of entries) {
    if (!entry.isDirectory()) continue
    const owned = entry.name.startsWith(SOURCE_PREFIX) || entry.name.startsWith('build-')
    if (!owned || keep.has(entry.name)) continue
    await rm(join(root, entry.name), { recursive: true, force: true })
    removed.push(entry.name)
  }
  return removed
}

/**
 * Check a path exists.
 * @param path - absolute path.
 * @returns true when it is present.
 */
async function exists(path: string): Promise<boolean> {
  try {
    await access(path)
    return true
  } catch {
    return false
  }
}

/**
 * Move the unpacked source tree to the directory the build expects.
 *
 * The archive wraps its contents in one directory whose name carries the version, and a plain rename
 * is not safe here: if the destination already exists the rename degrades into copying the source
 * *inside* it, which leaves no CMakeLists.txt at the top and turns a recoverable install into a
 * confusing build error. So the directory that actually holds CMakeLists.txt is found first, its
 * contents are copied to the destination, and the unpacked tree is removed.
 * @param root - directory the archive was expanded into.
 * @param source - destination the build will use.
 * @throws when no directory in the archive contains CMakeLists.txt.
 */
export async function adoptSource(root: string, source: string): Promise<void> {
  const { cp } = await import('node:fs/promises')
  const entries = await readdir(root, { withFileTypes: true })
  const candidates: string[] = []
  for (const entry of entries) {
    if (!entry.isDirectory()) continue
    const candidate = join(root, entry.name)
    if (await exists(join(candidate, 'CMakeLists.txt'))) candidates.push(candidate)
  }
  if (candidates.length === 0) {
    throw new Error(`${LLAMA_SOURCE_ARCHIVE} did not contain a directory with CMakeLists.txt`)
  }
  if (candidates.length > 1) {
    const names = candidates.map((candidate) => basename(candidate)).join(', ')
    throw new Error(`${LLAMA_SOURCE_ARCHIVE} contains several source trees (${names})`)
  }
  const candidate = candidates[0]
  if (candidate === undefined) throw new Error(`${LLAMA_SOURCE_ARCHIVE} did not contain a source tree`)
  // The archive may unpack straight into the directory the build expects. Deleting "the old tree"
  // then deletes the tree just extracted, and the copy that follows has nothing to read.
  if (candidate === source) return
  await rm(source, { recursive: true, force: true })
  await cp(candidate, source, { recursive: true })
  await rm(candidate, { recursive: true, force: true })
  if (!(await exists(join(source, 'CMakeLists.txt')))) {
    throw new Error(`speech-multi could not place the ${LLAMA_SOURCE_ARCHIVE} sources at ${source}`)
  }
}

/**
 * Expand a zip archive using the system tool.
 * @param archive - zip file.
 * @param destination - directory to unpack into.
 * @throws when `unzip` is unavailable.
 */

/**
 * Run a build command, surfacing the tail of its output on failure.
 * @param command - executable name.
 * @param argv - arguments.
 * @param signal - cancellation.
 * @throws when the command exits non-zero.
 */
async function run(command: string, argv: readonly string[], signal: AbortSignal,
  environment?: Record<string, string> | undefined): Promise<void> {
  signal.throwIfAborted()
  await new Promise<void>((resolve, reject) => {
    const child = spawn(command, [...argv], {
      stdio: ['ignore', 'pipe', 'pipe'],
      ...environment === undefined ? {} : { env: { ...process.env, ...environment } },
    })
    let tail = ''
    const abort = (): void => {
      // A build is a tree — cmake spawns the compiler — and signalling the parent alone leaves the
      // children writing into the same build directory, which the next attempt then fights over.
      if (child.pid !== undefined) void terminateTree(child.pid)
      else child.kill('SIGTERM')
    }
    signal.addEventListener('abort', abort, { once: true })
    const collect = (chunk: Buffer): void => {
      tail = `${tail}${chunk.toString('utf8')}`.slice(-4000)
    }
    child.stdout.on('data', collect)
    child.stderr.on('data', collect)
    child.on('error', (error) => {
      signal.removeEventListener('abort', abort)
      reject(new Error(`speech-multi could not run ${command}: ${String(error)}`))
    })
    child.on('close', (code) => {
      signal.removeEventListener('abort', abort)
      if (signal.aborted) {
        reject(new Error(`speech-multi ${command} cancelled`))
        return
      }
      if (code !== 0) {
        reject(new Error(`speech-multi ${command} ${argv.slice(0, 3).join(' ')} failed: ${tail.trim().slice(-600)}`))
        return
      }
      resolve()
    })
  })
}
