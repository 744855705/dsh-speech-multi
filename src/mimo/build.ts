/**
 * Build the MiMo CrispASR runtime from its pinned source on this machine.
 *
 * A prebuilt CrispASR binary is tied to the host's ROCm/CUDA/Vulkan ABI. Building the same pinned
 * release locally removes that tie: each machine compiles against the toolchain it actually has.
 * The runtime is staged into `<dataRoot>/crisp` only after a successful build, so a failed upgrade
 * cannot damage the working copy.
 */
import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { chmod, copyFile, cp, lstat, mkdir, readdir, readlink, rename, rm, symlink, writeFile } from 'node:fs/promises'
import { basename, dirname, join } from 'node:path'
import type { Config } from '../config.ts'
import { assetFor, type AssetManifest } from '../runtime/assets.ts'
import type { DownloadProgress } from '../runtime/download.ts'
import { fetchArchive } from '../runtime/prepare.ts'
import { extractZip } from '../runtime/zip.ts'
import { cudaArchitecture, amdGpuTargets, type GpuBackend } from '../gpu/backend.ts'
import { backendFlags, forgetIncompatibleCache, isUsableBinary, notifyRuntimeAvailable, sharedBuild } from '../gpu/build.ts'
import { acquirePrepareLock } from '../engine/prepare-lock.ts'
import { hostProfile } from '../gpu/host.ts'
import { probe, terminateTree, type PlatformProfile } from '../gpu/platform.ts'

/** CrispASR release this plugin's runtime build is pinned to. */
export const CRISPASR_VERSION = '0.8.60'

/** One pinned source archive and where its single root directory is unpacked. */
export interface MimoSourceArchive {
  /** Stable cache name below `<dataRoot>/.cache`. */
  readonly name: string
  /** Directory below the CrispASR source root; empty for the main source tree. */
  readonly path: string
}

/**
 * Release archives for CrispASR v0.8.60 and the two exact submodules that release pins.
 *
 * The manifest pins the bytes the build expects; the source directory itself stays unmodified.
 */
export const MIMO_SOURCE_ARCHIVES: readonly MimoSourceArchive[] = [
  {
    name: 'crispasr-v0.8.60.zip',
    path: '',
  },
  {
    name: 'ggml-b2c04a7.zip',
    path: 'ggml',
  },
  {
    name: 'c2pa-audio-e40329b.zip',
    path: 'third_party/c2pa-audio',
  },
]

/** Backends CrispASR can be compiled for by this plugin. */
export function supportsCrispSourceBuild(backend: GpuBackend): boolean {
  return backend === 'hip' || backend === 'cuda' || backend === 'vulkan'
}

/** Name of the Node launcher written below the CrispASR work directory on Windows HIP builds. */
export const HIPCC_QUOTE_LAUNCHER_FILE = 'hipcc-quotes.cjs'

/**
 * Source of the Windows HIP compiler launcher.
 *
 * CMake writes a quoted compile definition as `-DNAME=\"value\"`. Windows argument parsing gives
 * hipcc one argument carrying the quotes, but hipcc drops them again when it composes the clang
 * command line: the macro then expands to bare tokens (a version looks like a floating constant, a
 * quant list looks like identifiers). hipcc passes an argument whose quotes are already escaped
 * through to clang, so escape them once more before handing the command over.
 */
export const HIPCC_QUOTE_LAUNCHER_SOURCE = [
  "'use strict'",
  "const { spawnSync } = require('node:child_process')",
  "const quote = String.fromCharCode(34)",
  "const backslash = String.fromCharCode(92)",
  "const [compiler, ...args] = process.argv.slice(2)",
  "const escaped = args.map((arg) => arg.startsWith('-D') && arg.includes(quote) ? arg.replaceAll(quote, backslash + quote) : arg)",
  "const child = spawnSync(compiler, escaped, { stdio: 'inherit', env: process.env })",
  "if (child.error) { console.error(child.error); process.exit(1) }",
  "process.exit(child.status ?? 1)",
  "",
].join('\n')

/**
 * The CMake compiler-launcher list that re-escapes quoted -D definitions for Windows hipcc.
 * @param platform - host platform id.
 * @param backend - GPU backend being built.
 * @param node - executable that runs the launcher (the current Node runtime).
 * @param work - CrispASR work directory holding the launcher file.
 * @returns the launcher list, or undefined when the toolchain does not need it.
 */
export function windowsHipQuoteLauncher(platform: NodeJS.Platform, backend: GpuBackend, node: string, work: string): string | undefined {
  if (platform !== 'win32' || backend !== 'hip') return undefined
  return `${node};${join(work, HIPCC_QUOTE_LAUNCHER_FILE)}`
}

/** CMake include written on Windows HIP builds that supplies clang's compiler-rt builtins. */
export const HIPCC_BUILTINS_CMAKE_FILE = 'hipcc-builtins.cmake'

/**
 * The compiler-rt builtins archive behind the Windows hipcc toolchain.
 *
 * hipcc links Windows binaries with -nostdlib, so clang's builtins are not pulled in implicitly.
 * CrispASR's host code calls __builtin_cpu_supports, which needs __cpu_model from that archive;
 * without it the DLLs fail to link with an undefined symbol.
 * @param platform - host platform whose ROCm toolchain is queried.
 * @returns the archive path, or undefined when the toolchain does not expose one.
 */
export function windowsHipCompilerBuiltins(platform: PlatformProfile): string | undefined {
  const hipcc = hipCompiler(platform)
  if (hipcc === undefined) return undefined
  const resourceDir = probe(hipcc, ['-print-resource-dir'])?.trim()
  if (resourceDir === undefined || resourceDir.length === 0) return undefined
  const archive = join(resourceDir, 'lib', 'windows', 'clang_rt.builtins-x86_64.lib')
  return existsSync(archive) ? archive : undefined
}

/**
 * CMake include that appends the clang builtins archive to the C++ standard libraries.
 *
 * It is included through CMAKE_PROJECT_INCLUDE and has to append rather than assign:
 * CMAKE_CXX_STANDARD_LIBRARIES already holds the Windows system libraries CMake selected,
 * and replacing it would leave every DLL unable to resolve kernel32 or advapi32.
 * @param archive - absolute path to clang_rt.builtins-x86_64.lib.
 * @returns CMake source to write and pass to CMAKE_PROJECT_INCLUDE.
 */
export function windowsHipBuiltinsInclude(archive: string): string {
  const path = archive.replaceAll('\\', '/')
  return [
    '# speech-multi: Windows hipcc links with -nostdlib, so clang builtins are not linked',
    '# implicitly; CrispASR host code needs __cpu_model for __builtin_cpu_supports.',
    'if(NOT SPEECH_MULTI_HIPCC_BUILTINS_ADDED)',
    '  set(SPEECH_MULTI_HIPCC_BUILTINS_ADDED TRUE)',
    `  string(APPEND CMAKE_CXX_STANDARD_LIBRARIES " ${path}")`,
    'endif()',
    '',
  ].join('\n')
}

/** Working root for source and compiler output, outside the installed runtime directory. */
export function mimoWorkDirectory(config: Config): string {
  return join(config.dataRoot, 'crisp-work')
}

/** Directory holding the unpacked pinned source for this CrispASR release. */
export function mimoSourceDirectory(config: Config): string {
  return join(mimoWorkDirectory(config), `source-${CRISPASR_VERSION}`)
}

/** CMake build directory for one backend. */
export function mimoBuildDirectory(config: Config, backend: GpuBackend): string {
  return join(mimoWorkDirectory(config), `build-${CRISPASR_VERSION}-${backend}`)
}

/** Default runtime directory managed by the plugin when no explicit mimoBinary is configured. */
export function mimoRuntimeDirectory(config: Config): string {
  return join(config.dataRoot, 'crisp')
}

/** Options for one local CrispASR build. */
export interface CrispBuildInput {
  readonly config: Config
  readonly backend: GpuBackend
  readonly deviceName?: string | undefined
  readonly signal: AbortSignal
  /** Release manifest holding the pinned source archives. */
  readonly manifest?: AssetManifest | undefined
  /** Coarse phase changes, for preparation state. */
  readonly onStep?: ((step: 'download' | 'extract' | 'compile' | 'done') => void) | undefined
  /** Per-archive byte progress while the source archives are fetched. */
  readonly onDownload?: ((archive: MimoSourceArchive, progress: DownloadProgress) => void) | undefined
  /** Notice while another process is preparing the shared CrispASR source/runtime. */
  readonly onNotice?: ((message: string) => void) | undefined
}

/**
 * Return the configured binary or make sure the default runtime has been built from source.
 * @param input - configuration, selected GPU backend and cancellation.
 * @returns absolute path to the CrispASR executable.
 */
export async function ensureCrispBinary(input: CrispBuildInput): Promise<string> {
  const { config } = input
  if (config.mimoBinary !== undefined) {
    if (!existsSync(config.mimoBinary)) throw new Error(`speech-multi CrispASR binary not found: ${config.mimoBinary}`)
    return config.mimoBinary
  }
  if (!supportsCrispSourceBuild(input.backend)) {
    throw new Error(`speech-multi cannot build CrispASR for the ${input.backend} backend; set mimoBinary to a compatible runtime`)
  }
  const platform = hostProfile(config)
  const runtime = join(mimoRuntimeDirectory(config), `crispasr${platform.executableSuffix}`)
  if (existsSync(runtime) && await isUsableBinary(runtime, platform)) {
    notifyRuntimeAvailable()
    return runtime
  }
  const key = `mimo-crisp|${config.dataRoot}|${input.backend}|${CRISPASR_VERSION}`
  const lock = await acquirePrepareLock(config.dataRoot, `crisp-${CRISPASR_VERSION.replace(/[^A-Za-z0-9._-]/gu, '_')}`, {
    purpose: `build CrispASR ${CRISPASR_VERSION} (${input.backend})`,
    fields: { provider: 'crispasr', backend: input.backend, version: CRISPASR_VERSION },
    signal: input.signal,
    ...input.onNotice === undefined ? {} : {
      onWaiting: (owner) => {
        input.onNotice?.(`speech-multi is waiting for ${owner?.purpose ?? 'another CrispASR preparation'} (pid ${owner?.pid ?? 'unknown'})`)
      },
    },
  })
  try {
    if (existsSync(runtime) && await isUsableBinary(runtime, platform)) {
      notifyRuntimeAvailable()
      return runtime
    }
    return await sharedBuild(key, async (signal) => await buildOnce({ ...input, signal }), input.signal)
  } finally {
    await lock.release()
  }
}

/**
 * Unpack a GitHub source archive and move its single top-level directory into place.
 * @param archive - archive path.
 * @param destination - final directory for the archive root contents.
 * @param work - scratch parent for the temporary unpack.
 */
async function unpackSource(archive: string, destination: string, work: string): Promise<void> {
  const temporary = join(work, `.unpack-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}`)
  await mkdir(temporary, { recursive: true })
  try {
    await extractZip(archive, temporary)
    const entries = await readdir(temporary, { withFileTypes: true })
    const roots = entries.filter((entry) => entry.isDirectory())
    if (roots.length !== 1) {
      throw new Error(`speech-multi CrispASR source archive ${archive} did not contain one root directory`)
    }
    const root = join(temporary, roots[0]!.name)
    await rm(destination, { recursive: true, force: true })
    await mkdir(dirname(destination), { recursive: true })
    await cp(root, destination, { recursive: true })
  } finally {
    await rm(temporary, { recursive: true, force: true })
  }
}

/** Whether all pinned source pieces are already unpacked. */
function sourceReady(source: string): boolean {
  return existsSync(join(source, 'CMakeLists.txt'))
    && existsSync(join(source, 'ggml', 'CMakeLists.txt'))
    && existsSync(join(source, 'third_party', 'c2pa-audio', 'CMakeLists.txt'))
}

/** Download and unpack the pinned source if any piece is missing. */
async function prepareSource(input: CrispBuildInput, source: string): Promise<void> {
  if (sourceReady(source)) return
  if (input.manifest === undefined) {
    throw new Error('speech-multi cannot download the CrispASR source: the release manifest is unavailable')
  }
  const work = mimoWorkDirectory(input.config)
  await mkdir(work, { recursive: true })
  await mkdir(join(input.config.dataRoot, '.cache'), { recursive: true })
  input.onStep?.('download')
  const archives: { archive: MimoSourceArchive; file: string }[] = []
  for (const archive of MIMO_SOURCE_ARCHIVES) {
    const record = assetFor(input.manifest, archive.name)
    const file = await fetchArchive({
      dataRoot: input.config.dataRoot,
      baseUrl: input.config.releaseBaseUrl,
      manifest: input.manifest,
      signal: input.signal,
      progressIntervalMs: input.config.progressIntervalMs,
      segments: input.config.downloadSegments,
      onProgress: (progress) => input.onDownload?.(archive, progress),
    }, archive.name, record)
    archives.push({ archive, file })
  }
  input.onStep?.('extract')
  await rm(source, { recursive: true, force: true })
  for (const { archive, file } of archives) {
    input.signal.throwIfAborted()
    const destination = archive.path.length === 0 ? source : join(source, archive.path)
    await unpackSource(file, destination, work)
  }
  if (!sourceReady(source)) throw new Error('speech-multi CrispASR source unpack is incomplete')
}

/** Find the installed executable suffix without importing platform Io again. */
function executableName(platform: PlatformProfile): string {
  return `crispasr${platform.executableSuffix}`
}

/** The HIP compiler next to the ROCm tools, when the platform has one. */
function hipCompiler(platform: PlatformProfile): string | undefined {
  const bin = platform.rocmBin()
  return bin === undefined ? undefined : join(bin, `hipcc${platform.executableSuffix}`)
}

/** AMD GPU architectures to compile HIP kernels for on Linux. */
function linuxAmdTargets(platform: PlatformProfile, deviceName?: string): string | undefined {
  const bin = platform.rocmBin()
  if (bin === undefined) return undefined
  const info = probe(join(bin, 'rocminfo'), [])
  if (info !== undefined) {
    const found = new Set<string>()
    for (const block of info.split(/^Agent\s+\d+\s*$/mu).slice(1)) {
      const marketing = /^\s*Marketing Name:\s*(.+?)\s*$/mu.exec(block)?.[1]
      if (marketing === undefined) continue
      if (deviceName !== undefined && marketing.trim() !== deviceName.trim()) continue
      const architecture = /^\s*Name:\s*(gfx[0-9a-z]+)\s*$/mu.exec(block)?.[1]
      if (architecture !== undefined) found.add(architecture)
    }
    if (found.size > 0) return [...found].join(';')
  }
  const names = probe(join(bin, 'rocm_agent_enumerator'), [])
  const targets = [...new Set((names ?? '').split(/\r?\n/u).map((line) => line.trim()).filter((line) => /^gfx[0-9a-z]+$/u.test(line)))]
  return targets.length === 0 ? undefined : targets.join(';')
}

/** The target architecture string for a HIP build. */
function amdTargets(platform: PlatformProfile, deviceName?: string): string | undefined {
  return platform.id === 'win32' ? amdGpuTargets(platform, deviceName) : linuxAmdTargets(platform, deviceName)
}

/** Arguments that differ from the llama.cpp configuration. */
function backendArguments(platform: PlatformProfile, backend: GpuBackend, targets: string | undefined, cuda: string | undefined): string[] {
  const args: string[] = []
  if (backend === 'hip' && platform.id === 'linux') {
    const bin = platform.rocmBin()
    if (bin !== undefined) args.push(`-DCMAKE_PREFIX_PATH=${dirname(bin)}`)
    if (targets !== undefined) args.push(`-DGPU_TARGETS=${targets}`)
  }
  if (backend === 'cuda' && platform.id === 'linux' && cuda !== undefined) {
    args.push(`-DCMAKE_CUDA_ARCHITECTURES=${cuda}`)
  }
  return args
}

/** Run one build command and turn a non-zero exit into an error carrying its tail. */
async function runCommand(command: string, argv: readonly string[], signal: AbortSignal, environment: NodeJS.ProcessEnv): Promise<void> {
  signal.throwIfAborted()
  await new Promise<void>((resolve, reject) => {
    const child = spawn(command, [...argv], { stdio: ['ignore', 'pipe', 'pipe'], env: environment, windowsHide: true })
    let tail = ''
    const collect = (chunk: Buffer): void => {
      tail = `${tail}${chunk.toString('utf8')}`.slice(-4_000)
    }
    child.stdout?.on('data', collect)
    child.stderr?.on('data', collect)
    let settled = false
    const finish = (error?: Error): void => {
      if (settled) return
      settled = true
      signal.removeEventListener('abort', abort)
      if (error === undefined) resolve()
      else reject(error)
    }
    const abort = (): void => {
      if (child.pid !== undefined) void terminateTree(child.pid, 5_000).catch(() => undefined)
    }
    signal.addEventListener('abort', abort, { once: true })
    child.once('error', (error) => finish(new Error(`speech-multi could not run ${command}: ${String(error)}`)))
    child.once('close', (code) => {
      if (signal.aborted) {
        finish(new Error(`speech-multi ${command} cancelled`))
        return
      }
      if (code !== 0) {
        finish(new Error(`speech-multi ${command} ${argv.slice(0, 3).join(' ')} failed: ${tail.trim().slice(-1_200)}`))
        return
      }
      finish()
    })
  })
}

/** Collect shared libraries produced by the build (not system dependencies). */
async function collectLibraries(build: string, platform: PlatformProfile, binaryDirectory: string): Promise<string[]> {
  const libraries = new Set<string>()
  const isLibrary = (name: string): boolean => platform.id === 'win32'
    ? /\.dll$/iu.test(name)
    : /^lib.*\.so(\..*)?$/u.test(name)
  const visit = async (directory: string, depth: number): Promise<void> => {
    let entries
    try {
      entries = await readdir(directory, { withFileTypes: true })
    } catch {
      return
    }
    for (const entry of entries) {
      const path = join(directory, entry.name)
      if (entry.isDirectory()) {
        if (['Release', 'RelWithDebInfo', 'Debug', 'MinSizeRel'].includes(entry.name) && depth > 0) {
          await visit(path, depth - 1)
        }
        continue
      }
      if (isLibrary(entry.name)) libraries.add(path)
    }
  }
  await visit(binaryDirectory, 0)
  await visit(join(build, 'src'), 1)
  await visit(join(build, 'ggml', 'src'), 1)
  return [...libraries]
}

/** Copy a runtime file preserving a symlink instead of resolving it. */
async function copyRuntimeEntry(source: string, destination: string): Promise<void> {
  const info = await lstat(source)
  if (info.isSymbolicLink()) {
    await symlink(await readlink(source), destination)
    return
  }
  if (!info.isFile()) return
  await copyFile(source, destination)
  await chmod(destination, info.mode)
}

/** Find the CLI binary in the usual single- and multi-config output locations. */
function findBinary(build: string, platform: PlatformProfile): string | undefined {
  const name = executableName(platform)
  for (const directory of [
    join(build, 'bin'),
    join(build, 'bin', 'Release'),
    join(build, 'bin', 'RelWithDebInfo'),
    join(build, 'bin', 'Debug'),
    build,
  ]) {
    const candidate = join(directory, name)
    if (existsSync(candidate)) return candidate
  }
  return undefined
}

/** Stage the built runtime and swap it into place only after it is proven usable. */
async function installRuntime(input: CrispBuildInput, build: string, binary: string, platform: PlatformProfile): Promise<string> {
  const work = mimoWorkDirectory(input.config)
  const staging = join(work, `runtime-${CRISPASR_VERSION}-${input.backend}-staging`)
  await rm(staging, { recursive: true, force: true })
  await mkdir(staging, { recursive: true })
  const name = executableName(platform)
  await copyRuntimeEntry(binary, join(staging, name))
  for (const library of await collectLibraries(build, platform, dirname(binary))) {
    await copyRuntimeEntry(library, join(staging, basename(library)))
  }
  const stagedBinary = join(staging, name)
  if (!(await isUsableBinary(stagedBinary, platform))) {
    throw new Error(`speech-multi CrispASR build finished without a runnable binary at ${stagedBinary}`)
  }
  const runtime = mimoRuntimeDirectory(input.config)
  const previous = join(work, `runtime-${CRISPASR_VERSION}-${input.backend}-previous`)
  await rm(previous, { recursive: true, force: true })
  const hadRuntime = existsSync(runtime)
  if (hadRuntime) await rename(runtime, previous)
  try {
    await rename(staging, runtime)
  } catch (error) {
    if (hadRuntime) await rename(previous, runtime).catch(() => undefined)
    throw error
  }
  if (hadRuntime) await rm(previous, { recursive: true, force: true })
  await discardOldCrispWork(input.config)
  return join(runtime, name)
}

/** Remove source/build trees belonging to older CrispASR versions after a successful install. */
async function discardOldCrispWork(config: Config): Promise<void> {
  const work = mimoWorkDirectory(config)
  const currentSource = `source-${CRISPASR_VERSION}`
  const currentBuildPrefix = `build-${CRISPASR_VERSION}-`
  const entries = await readdir(work, { withFileTypes: true }).catch(() => [])
  for (const entry of entries) {
    if (!entry.isDirectory()) continue
    const oldSource = entry.name.startsWith('source-') && entry.name !== currentSource
    const oldBuild = entry.name.startsWith('build-') && !entry.name.startsWith(currentBuildPrefix)
    if (oldSource || oldBuild) {
      await rm(join(work, entry.name), { recursive: true, force: true }).catch(() => undefined)
    }
  }
}

/**
 * Compile CrispASR once. The shared-build wrapper handles concurrent preparations.
 * @param input - build inputs with the build's own abort signal.
 * @returns absolute path to the installed executable.
 */
async function buildOnce(input: CrispBuildInput): Promise<string> {
  const { config } = input
  const platform = hostProfile(config)
  if (platform.runtimeSource !== 'build' || platform.id === 'darwin' || platform.id === 'android') {
    throw new Error('speech-multi cannot build CrispASR on this host; set mimoBinary to a compatible runtime')
  }
  if (input.backend === 'hip' && platform.rocmBin() === undefined) {
    throw new Error('speech-multi needs ROCm (rocmBin/hipconfig) to build CrispASR with HIP')
  }
  if (input.backend === 'cuda' && platform.cudaBin() === undefined) {
    throw new Error('speech-multi needs the CUDA toolkit to build CrispASR with CUDA')
  }
  if (input.backend === 'vulkan' && platform.vulkanTools().glslc === undefined) {
    throw new Error('speech-multi needs glslc (Vulkan SDK) to build CrispASR with Vulkan')
  }
  input.signal.throwIfAborted()
  const work = mimoWorkDirectory(config)
  await mkdir(work, { recursive: true })
  const source = mimoSourceDirectory(config)
  await prepareSource(input, source)
  input.signal.throwIfAborted()

  const environmentBase = platform.buildEnvironment()
  const environment: NodeJS.ProcessEnv = { ...process.env, ...environmentBase ?? {} }
  if (input.backend === 'hip' && platform.id === 'linux') {
    const bin = platform.rocmBin()
    if (bin !== undefined) {
      const hipconfig = join(bin, 'hipconfig')
      const llvm = probe(hipconfig, ['-l'])?.trim()
      const root = probe(hipconfig, ['-R'])?.trim() ?? dirname(bin)
      if (llvm !== undefined && llvm.length > 0) environment.HIPCXX = join(llvm, 'clang')
      environment.HIP_PATH = root
    }
  }
  const generator = platform.generatorArguments(environmentBase)
  if (generator === undefined) {
    throw new Error('speech-multi needs ninja or nmake to build CrispASR on Windows; install one and prepare again')
  }
  const build = mimoBuildDirectory(config, input.backend)
  await forgetIncompatibleCache(build, generator)
  const toolchain = await platform.toolchain(join(work, 'toolchain'))
  const targets = input.backend === 'hip' ? amdTargets(platform, input.deviceName) : undefined
  const cuda = input.backend === 'cuda' ? cudaArchitecture() : undefined
  const windowsHipArgs: string[] = []
  const quoteLauncher = windowsHipQuoteLauncher(platform.id, input.backend, process.execPath, work)
  if (quoteLauncher !== undefined) {
    await writeFile(join(work, HIPCC_QUOTE_LAUNCHER_FILE), HIPCC_QUOTE_LAUNCHER_SOURCE, 'utf8')
    const builtins = windowsHipCompilerBuiltins(platform)
    if (builtins === undefined) {
      throw new Error('speech-multi needs clang compiler-rt builtins for the Windows HIP build, but hipcc -print-resource-dir did not point at clang_rt.builtins-x86_64.lib')
    }
    const builtinsInclude = join(work, HIPCC_BUILTINS_CMAKE_FILE)
    await writeFile(builtinsInclude, windowsHipBuiltinsInclude(builtins), 'utf8')
    windowsHipArgs.push(
      `-DCMAKE_C_COMPILER_LAUNCHER=${quoteLauncher}`,
      `-DCMAKE_CXX_COMPILER_LAUNCHER=${quoteLauncher}`,
      `-DCMAKE_PROJECT_INCLUDE=${builtinsInclude}`,
    )
  }
  input.onStep?.('compile')
  await runCommand('cmake', [
    '-S', source,
    '-B', build,
    ...generator,
    '-DCMAKE_BUILD_TYPE=Release',
    '-DBUILD_SHARED_LIBS=ON',
    '-DGGML_BACKEND_DL=ON',
    '-DGGML_NATIVE=OFF',
    '-DGGML_CPU_ALL_VARIANTS=ON',
    '-DCRISPASR_BUILD_TESTS=OFF',
    '-DCRISPASR_BUILD_EXAMPLES=ON',
    '-DCRISPASR_BUILD_SERVER=OFF',
    '-DCRISPASR_OPUS=OFF',
    '-DCRISPASR_AMR=OFF',
    '-DCRISPASR_C2PA_FETCH=OFF',
    ...toolchain === undefined ? [] : [`-DCMAKE_TOOLCHAIN_FILE=${toolchain.toolchainFile}`],
    ...backendFlags(input.backend),
    ...platform.configureArguments({
      backend: input.backend,
      amdTargets: targets,
      hipcc: hipCompiler(platform),
      cudaArchitecture: cuda,
      msvc: environmentBase !== undefined,
    }),
    ...backendArguments(platform, input.backend, targets, cuda),
    ...windowsHipArgs,
  ], input.signal, environment)
  await runCommand('cmake', [
    '--build', build,
    '-j', String(config.buildJobs),
    '--target', 'crispasr-cli',
    ...platform.buildArguments(),
  ], input.signal, environment)
  const binary = findBinary(build, platform)
  if (binary === undefined) {
    throw new Error(`speech-multi CrispASR build finished without producing ${executableName(platform)}`)
  }
  const installed = await installRuntime(input, build, binary, platform)
  input.onStep?.('done')
  notifyRuntimeAvailable()
  return installed
}
