/**
 * What each operating system needs the GPU path to do differently.
 *
 * The plugin runs the same way everywhere, but the tools that answer "is there a GPU", the file name
 * a built runtime carries, the variable a loader reads, and the way a stray process is stopped all
 * differ. Keeping those differences behind one interface means the detection and build code never
 * asks which platform it is on, and a new platform is one more implementation rather than a new
 * branch in five files.
 */
import { execFileSync } from 'node:child_process'
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { delimiter, dirname, join } from 'node:path'
import type { GpuBackend } from './backend.ts'

/** One running process whose command line names a runtime this plugin starts. */
export interface ProcessEntry {
  /** Operating-system process id. */
  readonly pid: number
  /** Full command line, used to confirm the process is ours before stopping it. */
  readonly commandLine: string
}

/** Everything the GPU path needs from the operating system. */
export interface PlatformProfile {
  /** Platform id, for logs and tests. */
  readonly id: 'linux' | 'darwin' | 'win32'
  /** Suffix an executable carries here. */
  readonly executableSuffix: string
  /** Smallest file that can plausibly be a finished runtime. */
  readonly minimumBinaryBytes: number
  /** Directory holding the ROCm tools, when this platform has them. */
  rocmBin(): string | undefined
  /** Directory holding the CUDA tools, when this platform has them. */
  cudaBin(): string | undefined
  /** Vulkan tools a source build needs. */
  vulkanTools(): { readonly glslc?: string | undefined; readonly vulkaninfo?: string | undefined }
  /**
   * Environment entries that let a locally built runtime find its own libraries.
   * @param binary - the runtime executable.
   */
  libraryEnvironment(binary: string): Record<string, string>
  /**
   * Extra configure arguments for a backend build.
   * @param backend - backend being compiled.
   * @param amdTargets - GPU architectures to compile for, when the platform needs them named.
   */
  configureArguments(backend: GpuBackend, amdTargets?: string | undefined): readonly string[]
  /** Extra build arguments, such as the configuration a multi-config generator needs. */
  buildArguments(): readonly string[]
  /**
   * Command line of one process.
   * @param pid - process id.
   * @returns the command line, or undefined when the process is gone.
   */
  commandLine(pid: number): string | undefined
  /**
   * Processes whose executable matches a name.
   * @param executable - file name without a directory.
   */
  processes(executable: string): readonly ProcessEntry[]
  /**
   * Stop a process and its children.
   * @param pid - process id.
   * @returns true when it is gone.
   */
  terminateTree(pid: number, graceMs?: number): Promise<boolean>
}

/**
 * Run a command and return its standard output.
 * @param command - executable.
 * @param argv - arguments.
 * @returns standard output, or undefined when the command is missing or fails.
 */
export function probe(command: string, argv: readonly string[]): string | undefined {
  try {
    return execFileSync(command, [...argv], { encoding: 'utf8', timeout: 20_000, stdio: ['ignore', 'pipe', 'ignore'] })
  } catch {
    return undefined
  }
}

/**
 * Look a command up the way the shell would.
 *
 * A POSIX host resolves the bare name through PATH, but Windows needs the executable suffix tried
 * explicitly, and `PATHEXT` is what says which ones count.
 * @param command - command name without an extension.
 * @param environment - environment to search; defaults to the process's own.
 * @returns an absolute path, or undefined when nothing matches.
 */
export function which(command: string,
  environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform): string | undefined {
  const extensions = platform === 'win32'
    ? (environment.PATHEXT ?? '.EXE;.CMD;.BAT;.COM').split(';').filter((extension) => extension.length > 0)
    : ['']
  for (const directory of (environment.PATH ?? '').split(delimiter)) {
    if (directory.length === 0) continue
    for (const extension of extensions) {
      const candidate = join(directory, command + extension)
      if (existsSync(candidate)) return candidate
    }
  }
  return undefined
}

/**
 * Environment that lets one runtime find the libraries built beside it.
 *
 * The three platforms disagree on both the variable and the separator, and a child started with the
 * wrong one fails to load without saying why.
 * @param key - variable name.
 * @param separator - entry separator.
 * @param binary - runtime executable.
 * @returns the entries to merge into the child environment.
 */
function libraryPath(key: string, separator: string, binary: string): Record<string, string> {
  const directory = dirname(binary)
  return { [key]: [directory, process.env[key]].filter(Boolean).join(separator) }
}

/** How to find one external tool. */
export interface ToolSearch {
  /** File name without an extension. */
  readonly command: string
  /** Environment variables holding the install root, with the subdirectory the binary lives in. */
  readonly roots?: readonly { readonly variable: string; readonly subdirectory: string }[]
  /** Roots whose children are versioned installs, newest first; for vendors that install side by side. */
  readonly versionedRoots?: readonly { readonly path: string; readonly subdirectory: string }[]
  /** Conventional bin directories, tried last. */
  readonly conventional?: readonly string[]
}

/**
 * Names a command can have on a platform.
 * @param command - file name without an extension.
 * @param environment - environment supplying PATHEXT on Windows.
 * @param platform - host platform.
 * @returns candidate file names, most likely first.
 */
export function executableNames(command: string, environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform): string[] {
  if (platform !== 'win32') return [command]
  const extensions = (environment.PATHEXT ?? '.EXE;.CMD;.BAT;.COM').split(';')
    .filter((extension) => extension.length > 0)
  return extensions.map((extension) => command + extension.toLowerCase())
}

/**
 * Locate an external tool wherever the platform hides it.
 *
 * No platform owns a fixed path for these: a distribution installs the GPU tools into its own tree,
 * a vendor tarball goes wherever it was unpacked, Windows puts them behind a versioned directory
 * that changes with every driver release, and a package manager on a phone puts them somewhere else
 * again. So the search is ordered by how much the environment is expected to know: the variables a
 * toolchain sets, then the search path every shell shares, then the handful of places a conventional
 * installer uses.
 * @param search - what to look for and where it might be.
 * @param environment - environment to consult.
 * @param platform - host platform.
 * @returns an absolute path, or undefined when the tool is not installed.
 */
export function locateTool(search: ToolSearch, environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform): string | undefined {
  const names = executableNames(search.command, environment, platform)
  const firstUnder = (directory: string): string | undefined => {
    for (const name of names) {
      const candidate = join(directory, name)
      if (existsSync(candidate)) return candidate
    }
    return undefined
  }
  for (const root of search.roots ?? []) {
    const value = environment[root.variable]
    if (value === undefined || value.length === 0) continue
    const found = firstUnder(join(value, root.subdirectory))
    if (found !== undefined) return found
  }
  const onPath = which(search.command, environment, platform)
  if (onPath !== undefined) return onPath
  for (const root of search.versionedRoots ?? []) {
    let versions: string[]
    try {
      versions = readdirSync(root.path).sort().reverse()
    } catch {
      continue
    }
    for (const version of versions) {
      const found = firstUnder(join(root.path, version, root.subdirectory))
      if (found !== undefined) return found
    }
  }
  for (const directory of search.conventional ?? []) {
    const found = firstUnder(directory)
    if (found !== undefined) return found
  }
  return undefined
}

/** Conventional locations per platform, tried only after the environment and PATH say nothing. */
export interface ConventionalLocations {
  /** ROCm bin directories. */
  readonly rocm: readonly string[]
  /** CUDA bin directories. */
  readonly cuda: readonly string[]
  /** Vulkan tool directories. */
  readonly vulkan: readonly string[]
  /** Versioned ROCm roots, newest install first. */
  readonly rocmVersioned: readonly string[]
}

/**
 * Find the directory holding the ROCm tools.
 *
 * The Windows package has no SMI, only `hipInfo`, and the sink lives wherever the tarball was
 * unpacked, so the environment says where to look before PATH is consulted.
 * @param environment - environment to search.
 * @param platform - host platform.
 * @returns the bin directory, or undefined.
 */
export function rocmBin(environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
  conventional: ConventionalLocations = conventionalFor(platform)): string | undefined {
  const hipcc = locateTool({
    command: 'hipcc',
    roots: [
      { variable: 'HIP_PATH', subdirectory: 'bin' },
      { variable: 'ROCM_PATH', subdirectory: 'bin' },
    ],
    versionedRoots: conventional.rocmVersioned.map((path) => ({ path, subdirectory: 'bin' })),
    conventional: conventional.rocm,
  }, environment, platform)
  return hipcc === undefined ? undefined : dirname(hipcc)
}

/**
 * Find the CUDA toolkit's binary directory.
 * @param environment - environment to search.
 * @param platform - host platform.
 * @returns the bin directory, or undefined.
 */
export function cudaBin(environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
  conventional: ConventionalLocations = conventionalFor(platform)): string | undefined {
  const nvcc = locateTool({
    command: 'nvcc',
    roots: [
      { variable: 'CUDA_PATH', subdirectory: 'bin' },
      { variable: 'CUDA_HOME', subdirectory: 'bin' },
    ],
    conventional: conventional.cuda,
  }, environment, platform)
  return nvcc === undefined ? undefined : dirname(nvcc)
}

/**
 * Locate the Vulkan tools a source build needs.
 * @param environment - environment to search.
 * @param platform - host platform.
 * @returns absolute paths, each undefined when missing.
 */
export function vulkanTools(environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
  conventional: ConventionalLocations = conventionalFor(platform)): { glslc?: string | undefined; vulkaninfo?: string | undefined } {
  const search = (command: string): string | undefined => locateTool({
    command,
    roots: [{ variable: 'VULKAN_SDK', subdirectory: 'bin' }],
    conventional: conventional.vulkan,
  }, environment, platform)
  return { glslc: search('glslc'), vulkaninfo: search('vulkaninfo') }
}

/**
 * Conventional tool locations for one platform.
 *
 * Small on purpose: everything here is a last resort after the environment and PATH, because a
 * fixed path is exactly what breaks when a distribution or a vendor moves things.
 * @param platform - host platform.
 * @returns the tables to search.
 */
export function conventionalFor(platform: NodeJS.Platform = process.platform): ConventionalLocations {
  if (platform === 'win32') {
    return {
      rocm: [],
      cuda: [],
      vulkan: [],
      rocmVersioned: ['C:\\Program Files\\AMD\\ROCm'],
    }
  }
  if (platform === 'darwin') {
    return { rocm: [], cuda: [], vulkan: [], rocmVersioned: [] }
  }
  return {
    rocm: ['/opt/rocm/bin'],
    cuda: ['/usr/local/cuda/bin', '/opt/cuda/bin'],
    vulkan: ['/usr/bin', '/usr/local/bin'],
    rocmVersioned: [],
  }
}

/**
 * List processes by executable name, using the tool the platform provides.
 * @param name - executable file name.
 * @returns matching processes.
 */
export function listProcesses(name: string): readonly ProcessEntry[] {
  if (process.platform === 'win32') {
    const query = `Get-CimInstance Win32_Process | Where-Object { $_.Name -eq '${name}.exe' } | `
      + 'Select-Object ProcessId,CommandLine | ConvertTo-Json -Compress'
    const stdout = probe('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', query])
    if (stdout === undefined) return []
    try {
      const parsed: unknown = JSON.parse(stdout)
      const entries = Array.isArray(parsed) ? parsed : [parsed]
      const found: ProcessEntry[] = []
      for (const entry of entries) {
        const record = entry as { ProcessId?: unknown; CommandLine?: unknown }
        if (typeof record.ProcessId !== 'number' || typeof record.CommandLine !== 'string') continue
        found.push({ pid: record.ProcessId, commandLine: record.CommandLine })
      }
      return found
    } catch {
      return []
    }
  }
  const stdout = probe('ps', ['-eo', 'pid=,command='])
  if (stdout === undefined) return []
  const found: ProcessEntry[] = []
  for (const line of stdout.split('\n')) {
    const match = /^\s*(\d+)\s+(.*)$/u.exec(line)
    if (match?.[1] === undefined || match[2] === undefined) continue
    if (!match[2].includes(name)) continue
    found.push({ pid: Number(match[1]), commandLine: match[2].trim() })
  }
  return found
}

/**
 * Stop a process, politely first and forcefully if it will not go.
 * @param pid - process id.
 * @param graceMs - how long to wait before forcing.
 * @returns true when it is gone.
 */
export async function terminateTree(pid: number, graceMs = 5_000): Promise<boolean> {
  const alive = (): boolean => {
    if (process.platform === 'win32') {
      return listProcesses('llama-server').some((entry) => entry.pid === pid)
    }
    try {
      process.kill(pid, 0)
      return true
    } catch {
      return false
    }
  }
  if (!alive()) return true
  if (process.platform === 'win32') {
    // A Windows runtime has no signal to catch, so the polite request is the point of `taskkill`.
    probe('taskkill', ['/PID', String(pid)])
  } else {
    try {
      process.kill(pid, 'SIGTERM')
    } catch {
      return !alive()
    }
  }
  const deadline = Date.now() + graceMs
  while (Date.now() < deadline) {
    if (!alive()) return true
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  if (process.platform === 'win32') {
    probe('taskkill', ['/PID', String(pid), '/T', '/F'])
  } else {
    try {
      process.kill(pid, 'SIGKILL')
    } catch {
      // Already gone.
    }
  }
  await new Promise((resolve) => setTimeout(resolve, 200))
  return !alive()
}

/**
 * The profile for a platform.
 * @param platform - host platform, injectable for tests.
 * @returns the matching profile.
 */
export function currentPlatform(platform: NodeJS.Platform = process.platform): PlatformProfile {
  return PROFILES[platform] ?? LINUX
}

/** Linux: the sinks the plugin was first written against. */
const LINUX: PlatformProfile = {
  id: 'linux',
  executableSuffix: '',
  minimumBinaryBytes: 1,
  rocmBin: () => rocmBin(process.env, 'linux'),
  cudaBin: () => cudaBin(process.env, 'linux'),
  vulkanTools: () => vulkanTools(process.env, 'linux'),
  libraryEnvironment: (binary) => libraryPath('LD_LIBRARY_PATH', ':', binary),
  configureArguments: () => [],
  buildArguments: () => [],
  commandLine: (pid) => {
    if (process.platform === 'linux') {
      try {
        // Cheap and exact: the kernel keeps the arguments NUL-separated.
        return readFileSync(`/proc/${pid}/cmdline`, 'utf8').replaceAll('\0', ' ').trim()
      } catch {
        return undefined
      }
    }
    return listProcesses('llama-server').find((entry) => entry.pid === pid)?.commandLine
  },
  processes: (executable) => listProcesses(executable),
  terminateTree: async (pid, graceMs) => await terminateTree(pid, graceMs),
}

/** macOS: Metal ships with the system, there is no toolchain to look for. */
const DARWIN: PlatformProfile = {
  id: 'darwin',
  executableSuffix: '',
  minimumBinaryBytes: 1,
  rocmBin: () => undefined,
  cudaBin: () => undefined,
  vulkanTools: () => ({ glslc: undefined, vulkaninfo: undefined }),
  libraryEnvironment: (binary) => libraryPath('DYLD_LIBRARY_PATH', ':', binary),
  configureArguments: () => [],
  buildArguments: () => [],
  commandLine: (pid) => listProcesses('llama-server').find((entry) => entry.pid === pid)?.commandLine,
  processes: (executable) => listProcesses(executable),
  terminateTree: async (pid, graceMs) => await terminateTree(pid, graceMs),
}

/** Windows: executable suffix, PATH lookup, multi-config CMake, taskkill. */
const WINDOWS: PlatformProfile = {
  id: 'win32',
  executableSuffix: '.exe',
  // Windows treats any existing file as executable, so a truncated link would pass the permission
  // check; a real runtime is megabytes.
  minimumBinaryBytes: 1024 * 1024,
  rocmBin: () => rocmBin(process.env, 'win32'),
  cudaBin: () => cudaBin(process.env, 'win32'),
  vulkanTools: () => vulkanTools(process.env, 'win32'),
  libraryEnvironment: (binary) => libraryPath('PATH', ';', binary),
  // HIP builds every architecture by default on Windows, which is minutes of work per card nobody
  // owns; the target is named explicitly instead.
  configureArguments: (backend, amdTargets) =>
    backend === 'hip' && amdTargets !== undefined ? [`-DAMDGPU_TARGETS=${amdTargets}`] : [],
  // Visual Studio generators ignore CMAKE_BUILD_TYPE and want the configuration at build time.
  buildArguments: () => ['--config', 'Release'],
  commandLine: (pid) => listProcesses('llama-server').find((entry) => entry.pid === pid)?.commandLine,
  processes: (executable) => listProcesses(executable),
  terminateTree: async (pid, graceMs) => await terminateTree(pid, graceMs),
}

const PROFILES: Partial<Record<NodeJS.Platform, PlatformProfile>> = {
  linux: LINUX,
  darwin: DARWIN,
  win32: WINDOWS,
}
