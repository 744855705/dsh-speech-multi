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
import { open } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { kernelVramBytes, type GpuBackend } from './backend.ts'

/** One running process whose command line names a runtime this plugin starts. */
export interface ProcessEntry {
  /** Operating-system process id. */
  readonly pid: number
  /** Full command line, used to confirm the process is ours before stopping it. */
  readonly commandLine: string
}

/** What a configure step needs to know about the machine. */
export interface ConfigureContext {
  /** Backend being compiled. */
  readonly backend: GpuBackend
  /** GPU architectures to compile for, when the platform wants them named. */
  readonly amdTargets?: string | undefined
  /** The HIP compiler, when this machine has one. */
  readonly hipcc?: string | undefined
  /** Compute capability of the selected NVIDIA card, when it could be read. */
  readonly cudaArchitecture?: string | undefined
  /** Whether the vendor compiler environment was imported. */
  readonly msvc: boolean
}

/** Arguments the resident server takes beyond the ones every platform gets. */
export interface ServerTuning {
  /** Micro-batch size, when the default loses the device. */
  readonly ubatch?: number | undefined
  /** Whether the runtime should run its own warm-up pass. */
  readonly warmup?: boolean | undefined
  /**
   * Whether the audio tower may be placed on the GPU.
   *
   * False keeps it on the processor, which is where it is budgeted to run; a driver that faults
   * while loading it onto the device is what makes the distinction matter.
   */
  readonly mmprojOffload?: boolean | undefined
  /**
   * Parallel slots in the server's KV pool.
   *
   * Absent leaves llama.cpp's own default in place, which is four: that default is sized for a
   * shared endpoint with several concurrent clients, and it also switches the KV cache to its
   * unified mode. This plugin serves one dictation at a time, so each platform names the count it
   * actually wants instead of inheriting a server default.
   */
  readonly parallel?: number | undefined
}

/** A compiler that targets a different runtime than the one running the build. */
export interface CrossToolchain {
  /** C compiler wrapper, which knows how to start the real one. */
  readonly cc: string
  /** C++ compiler wrapper. */
  readonly cxx: string
  /** CMake file naming the compilers and the search roots. */
  readonly toolchainFile: string
  /** Prefix the toolchain was built for. */
  readonly root: string
}

/** Everything the GPU path needs from the operating system. */
export interface PlatformProfile {
  /** Platform id, for logs and tests. */
  readonly id: 'linux' | 'darwin' | 'win32' | 'android'
  /**
   * Whether a runtime is compiled here or supplied ready-made.
   *
   * Where the driver is only reachable through a loader the build host cannot use, compiling
   * produces a binary that never sees the GPU, so the runtime has to come from outside.
   */
  readonly runtimeSource: 'build' | 'external'
  /**
   * Which runtime wins when both a supplied one and a build are available.
   *
   * Every desktop platform prefers what the user supplied, because that is a deliberate choice. A
   * host that must cross-compile is the reverse: the supplied runtime is the fallback, and the build
   * is what the platform exists for.
   */
  readonly runtimePreference: 'supplied-first' | 'build-first'
  /**
   * The cross-compiler a host cannot build with its own compiler needs.
   *
   * Undefined everywhere a native build works. Where it is defined the build also becomes a cross
   * build, with the toolchain file the returned record names.
   * @param scratchDirectory - directory the build owns for generated files.
   */
  toolchain(scratchDirectory: string): Promise<CrossToolchain | undefined>
  /**
   * Finish the runtime once it is built.
   *
   * A cross build targets a system whose libraries live outside the tree, so a few of them have to
   * be pointed at before the binary can start. Everywhere else this does nothing.
   * @param directory - the directory holding the built executables.
   * @returns what was placed there.
   */
  afterBuild(directory: string): Promise<readonly string[]>
  /**
   * Extra environment for probe commands.
   *
   * A probe on a platform whose loader differs from the host's needs to be told where the driver
   * libraries are; everywhere else this is empty.
   * @param runtimeDirectory - unpacked runtime, when one is configured.
   */
  probeEnvironment(runtimeDirectory?: string | undefined): Record<string, string>
  /**
   * Extra arguments for the resident server.
   *
   * Only platforms with a known driver quirk set these; an empty object adds nothing.
   */
  serverTuning(): ServerTuning
  /**
   * Terms to actually send to a model.
   *
   * A long list costs prompt tokens the device may not have; platforms where that matters trim it,
   * and everywhere else the list passes through unchanged.
   * @param terms - merged hotword list.
   */
  hotwordLimit(terms: readonly string[]): readonly string[]
  /** Suffix an executable carries here. */
  readonly executableSuffix: string
  /**
   * Whether a file is a runnable image for this platform.
   *
   * Judged by the format, not the size: llama.cpp's launcher on Windows is a thin executable of a
   * few kilobytes and the engine lives in a DLL beside it, so a size floor rejects a perfectly good
   * build. A truncated or half-written file fails the format check instead.
   * @param path - candidate file.
   */
  isRunnableImage(path: string): Promise<boolean>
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
   * Device memory of the Vulkan adapter, when the summary does not state it.
   *
   * Vulkan's own summary never reports memory, so each platform has its own cheapest source: the
   * kernel on Linux, the detailed report everywhere else.
   * @returns bytes, or zero when nothing could be read.
   */
  vulkanMemory(): number
  /**
   * CMake arguments that select a generator capable of compiling GPU code.
   *
   * The Visual Studio generator hands every `.cu` file to `cl.exe` regardless of the language the
   * project declares, so a HIP build there fails with a hundred compiler errors instead of compiling
   * with `hipcc`. The generators that implement CMake's HIP language are the single-configuration
   * ones, so one of those is required.
   * @returns generator arguments, or undefined when the platform has no usable one.
   */
  generatorArguments(buildEnvironment?: Record<string, string> | undefined): readonly string[] | undefined
  /**
   * Environment a build needs, when the host process is not enough.
   *
   * Single-configuration generators on Windows need the compiler on PATH and the SDK variables set,
   * which a process started from the desktop does not have.
   * @returns entries to merge into the build environment, or undefined when nothing extra is needed.
   */
  buildEnvironment(): Record<string, string> | undefined
  /**
   * Extra configure arguments for a backend build.
   * @param context - what the build is for and what the machine offers.
   */
  configureArguments(context: ConfigureContext): readonly string[]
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
export function probe(command: string, argv: readonly string[],
  options: { readonly windowsVerbatimArguments?: boolean; readonly env?: Record<string, string> } = {}): string | undefined {
  try {
    const { env, ...rest } = options
    return execFileSync(command, [...argv], {
      encoding: 'utf8',
      timeout: 20_000,
      stdio: ['ignore', 'pipe', 'ignore'],
      ...rest,
      ...env === undefined ? {} : { env: { ...process.env, ...env } },
    })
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
  const pathKey = Object.keys(environment).find((key) => key.toLowerCase() === 'path')
  const pathValue = pathKey === undefined ? '' : (environment[pathKey] ?? '')
  const pathSeparator = platform === 'win32' ? ';' : ':'
  for (const directory of pathValue.split(pathSeparator)) {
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
      // Numeric order: as text, "9.1" sorts after "10.2" and the older toolkit would win.
      versions = readdirSync(root.path).sort(compareVersions).reverse()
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
      // A pip-installed ROCm lives inside the environment, which is not on PATH unless activated;
      // an activated environment therefore outranks whatever is installed system-wide.
      { variable: 'VIRTUAL_ENV', subdirectory: 'Scripts' },
      { variable: 'VIRTUAL_ENV', subdirectory: 'bin' },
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
    const exeName = name.toLowerCase().endsWith('.exe') ? name : `${name}.exe`
    const escaped = exeName.replaceAll("'", "''")
    const query = `Get-CimInstance Win32_Process | Where-Object { $_.Name -eq '${escaped}' } | `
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
 * Read the command line of any live process by PID, regardless of executable name.
 * @param pid - process id.
 * @param platform - host platform.
 * @returns the command line, or undefined when the process is gone or unreadable.
 */
export function processCommandLine(pid: number, platform: NodeJS.Platform = process.platform): string | undefined {
  if (!Number.isInteger(pid) || pid <= 0) return undefined
  if (platform === 'linux' && process.platform === 'linux') {
    try {
      return readFileSync(`/proc/${pid}/cmdline`, 'utf8').replaceAll('\0', ' ').trim() || undefined
    } catch {
      return undefined
    }
  }
  if (platform === 'win32' && process.platform === 'win32') {
    const query = `Get-CimInstance Win32_Process -Filter "ProcessId = ${pid}" | Select-Object -ExpandProperty CommandLine`
    const stdout = probe('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', query])?.trim()
    return stdout === undefined || stdout.length === 0 ? undefined : stdout
  }
  if (process.platform === 'win32') return undefined
  const stdout = probe('ps', ['-p', String(pid), '-o', 'command='])?.trim()
  return stdout === undefined || stdout.length === 0 ? undefined : stdout
}

/**
 * Stop a process, politely first and forcefully if it will not go.
 * @param pid - process id.
 * @param graceMs - how long to wait before forcing.
 * @returns true when it is gone.
 */
export async function terminateTree(pid: number, graceMs = 5_000): Promise<boolean> {
  const alive = (): boolean => {
    if (!Number.isInteger(pid) || pid <= 0) return false
    try {
      process.kill(pid, 0)
      return true
    } catch (error) {
      return (error as NodeJS.ErrnoException).code === 'EPERM'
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
 * Environment variables worth taking from a developer command prompt.
 *
 * Only the ones the compiler needs to find its headers, libraries and tools; the rest of the
 * environment belongs to the caller.
 */
const BUILD_VARIABLES: readonly string[] = ['PATH', 'INCLUDE', 'LIB', 'LIBPATH', 'VCToolsInstallDir', 'WindowsSdkDir']

/**
 * Import the MSVC environment, if this machine has Visual Studio.
 *
 * A process started from the desktop has neither `cl.exe` on its path nor the SDK variables set, and
 * the single-configuration generators need both. `vswhere` locates the installation and `VsDevCmd`
 * prints the environment it would have set.
 * @param environment - environment to search for `vswhere`.
 * @returns the variables to merge, or undefined when Visual Studio is absent.
 */
export function windowsBuildEnvironment(environment: NodeJS.ProcessEnv = process.env): Record<string, string> | undefined {
  const vswhere = join(environment['ProgramFiles(x86)'] ?? 'C:\\Program Files (x86)',
    'Microsoft Visual Studio', 'Installer', 'vswhere.exe')
  if (!existsSync(vswhere)) return undefined
  const install = probe(vswhere, ['-latest', '-products', '*', '-property', 'installationPath'])?.trim()
  if (install === undefined || install.length === 0) return undefined
  const command = join(install, 'Common7', 'Tools', 'VsDevCmd.bat')
  if (!existsSync(command)) return undefined
  // `cmd.exe` does not understand a backslash-escaped quote, which is what Node produces by default,
  // so the whole command failed silently and no environment came back; `call` plus verbatim
  // arguments is what actually runs the batch file.
  const stdout = probe('cmd.exe',
    ['/c', `call "${command}" -arch=amd64 -host_arch=amd64 && set`],
    { windowsVerbatimArguments: true })
  if (stdout === undefined) return undefined
  const merged: Record<string, string> = {}
  for (const line of stdout.split(/\r?\n/u)) {
    const separator = line.indexOf('=')
    if (separator <= 0) continue
    const key = line.slice(0, separator)
    // Windows stores the search path as `Path`, so the comparison cannot be case-sensitive and the
    // name kept is the one already in the environment, so merging actually overrides it.
    const wanted = BUILD_VARIABLES.find((variable) => variable.toLowerCase() === key.toLowerCase())
    if (wanted === undefined) continue
    const existing = Object.keys(environment).find((name) => name.toLowerCase() === wanted.toLowerCase())
    merged[existing ?? wanted] = line.slice(separator + 1)
  }
  return Object.keys(merged).length === 0 ? undefined : merged
}

/**
 * Largest device-local heap a full `vulkaninfo` run reports.
 *
 * The summary says nothing about memory, and Windows has no sysfs to fall back on, so the detailed
 * report is the only source left: each heap prints its size, and the device-local one is the card's
 * own memory rather than host-visible staging memory.
 * @param stdout - output of `vulkaninfo` without `--summary`.
 * @returns bytes, or undefined when no heap was found.
 */
export function parseVulkanHeaps(stdout: string): number | undefined {
  let largest: number | undefined
  const blocks = stdout.split(/memoryHeaps\[\d+\]:/u).slice(1)
  for (const block of blocks) {
    if (!block.includes('DEVICE_LOCAL')) continue
    const size = /size\s*=\s*(\d+)/u.exec(block)?.[1]
    if (size === undefined) continue
    const bytes = Number(size)
    if (!Number.isFinite(bytes) || bytes <= 0) continue
    if (largest === undefined || bytes > largest) largest = bytes
  }
  return largest
}

/**
 * Device memory from the detailed Vulkan report.
 *
 * The summary only describes adapters, so the sizes are read from a full run; `vulkaninfo` prints one
 * block per memory heap and marks the device-local one.
 * @returns bytes, or zero when the report cannot be read.
 */
export function vulkanHeapBytes(tool?: string | undefined,
  environment: Record<string, string> = {}): number {
  const command = tool ?? 'vulkaninfo'
  const stdout = probe(command, [], { env: environment })
  return stdout === undefined ? 0 : parseVulkanHeaps(stdout) ?? 0
}

/**
 * Read the integer-dot-product feature of the Vulkan device.
 *
 * Without it a quantised model produces garbage rather than an error, so the models that need it are
 * marked unusable instead of failing mid-recognition. Absent from the report means unknown, which is
 * treated as supported: only a definite `false` restricts the catalogue.
 * @param tool - vulkaninfo executable.
 * @param environment - environment the probe needs.
 * @returns false when the device definitely lacks the feature, true or undefined otherwise.
 */
export function vulkanIntegerDotProduct(tool?: string | undefined,
  environment: Record<string, string> = {}): boolean | undefined {
  const command = tool ?? 'vulkaninfo'
  const stdout = probe(command, [], { env: environment })
  if (stdout === undefined) return undefined
  const value = /shaderIntegerDotProduct\s*=\s*(\w+)/iu.exec(stdout)?.[1]?.toLowerCase()
  if (value === undefined) return undefined
  return value === 'true' ? true : value === 'false' ? false : undefined
}

/** Magic bytes that start an ELF image. */
const ELF_MAGIC: readonly (readonly number[])[] = [[0x7f, 0x45, 0x4c, 0x46]]

/** Magic bytes that start a Mach-O image, in its 64- and 32-bit, big- and little-endian forms. */
const MACHO_MAGICS: readonly (readonly number[])[] = [
  [0xfe, 0xed, 0xfa, 0xce],
  [0xce, 0xfa, 0xed, 0xfe],
  [0xfe, 0xed, 0xfa, 0xcf],
  [0xcf, 0xfa, 0xed, 0xfe],
  [0xca, 0xfe, 0xba, 0xbe],
]

/**
 * Read the first bytes of a file.
 * @param path - file to read.
 * @param length - how many bytes.
 * @returns the bytes, or undefined when the file cannot be read.
 */
async function head(path: string, length: number): Promise<Buffer | undefined> {
  try {
    const handle = await open(path, 'r')
    try {
      const buffer = Buffer.alloc(length)
      const { bytesRead } = await handle.read(buffer, 0, length, 0)
      return buffer.subarray(0, bytesRead)
    } finally {
      await handle.close()
    }
  } catch {
    return undefined
  }
}

/**
 * Whether a file starts with one of the accepted magics, or is a script.
 * @param path - candidate file.
 * @param magics - accepted signatures.
 * @param scriptPrefix - leading bytes that mark an interpreter script.
 * @returns true when the file looks runnable.
 */
async function hasImage(path: string, magics: readonly (readonly number[])[], scriptPrefix: string): Promise<boolean> {
  const bytes = await head(path, Math.max(4, scriptPrefix.length))
  if (bytes === undefined || bytes.length === 0) return false
  if (bytes.toString('utf8', 0, Math.min(bytes.length, scriptPrefix.length)) === scriptPrefix) return true
  return magics.some((magic) => magic.every((byte, index) => bytes[index] === byte))
}

/**
 * Whether a file is a Windows executable or DLL.
 *
 * The launcher this plugin runs is a few kilobytes because the engine sits in a DLL beside it, so
 * the check is the format: `MZ` at the start, and the PE signature where that header points.
 * @param path - candidate file.
 * @returns true when the file is a valid portable executable.
 */
export async function hasPortableExecutable(path: string): Promise<boolean> {
  const header = await head(path, 64)
  if (header === undefined || header.length < 64) return false
  if (header[0] !== 0x4d || header[1] !== 0x5a) return false
  const offset = header.readUInt32LE(0x3c)
  if (offset < 0x40 || offset > 0x1000_0000) return false
  const signature = await head(path, offset + 4)
  if (signature === undefined || signature.length < offset + 4) return false
  return signature[offset] === 0x50 && signature[offset + 1] === 0x45
    && signature[offset + 2] === 0x00 && signature[offset + 3] === 0x00
}

/**
 * Compare two version-like directory names numerically.
 * @param left - first name.
 * @param right - second name.
 * @returns negative, zero or positive, as a sort comparator expects.
 */
export function compareVersions(left: string, right: string): number {
  const parts = (value: string): number[] => value.split(/[.\-_]/u).map((part) => Number.parseInt(part, 10))
  const a = parts(left)
  const b = parts(right)
  for (let index = 0; index < Math.max(a.length, b.length); index += 1) {
    const difference = (a[index] ?? 0) - (b[index] ?? 0)
    if (difference !== 0 && Number.isFinite(difference)) return difference
  }
  return left.localeCompare(right)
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
export const LINUX: PlatformProfile = {
  id: 'linux',
  afterBuild: async () => [],
  runtimePreference: 'supplied-first',
  toolchain: async () => undefined,
  runtimeSource: 'build',
  probeEnvironment: () => ({}),
  serverTuning: () => ({ parallel: 2 }),
  hotwordLimit: (terms) => terms,
  vulkanMemory: () => kernelVramBytes() || vulkanHeapBytes(),
  executableSuffix: '',
  isRunnableImage: async (path) => await hasImage(path, ELF_MAGIC, '#!'),
  generatorArguments: () => [],
  buildEnvironment: () => undefined,
  rocmBin: () => rocmBin(process.env, 'linux'),
  cudaBin: () => cudaBin(process.env, 'linux'),
  vulkanTools: () => vulkanTools(process.env, 'linux'),
  libraryEnvironment: (binary) => libraryPath('LD_LIBRARY_PATH', ':', binary),
  configureArguments: () => [],
  buildArguments: () => [],
  commandLine: (pid) => processCommandLine(pid, 'linux'),
  processes: (executable) => listProcesses(executable),
  terminateTree: async (pid, graceMs) => await terminateTree(pid, graceMs),
}

/** macOS: Metal ships with the system, there is no toolchain to look for. */
const DARWIN: PlatformProfile = {
  id: 'darwin',
  afterBuild: async () => [],
  runtimePreference: 'supplied-first',
  toolchain: async () => undefined,
  runtimeSource: 'build',
  probeEnvironment: () => ({}),
  // One speaker, one dictation at a time: a fourth slot only reserves a cache nobody uses.
  serverTuning: () => ({ parallel: 1 }),
  hotwordLimit: (terms) => terms,
  vulkanMemory: () => vulkanHeapBytes(),
  executableSuffix: '',
  isRunnableImage: async (path) => await hasImage(path, MACHO_MAGICS, '#!'),
  generatorArguments: () => [],
  buildEnvironment: () => undefined,
  rocmBin: () => undefined,
  cudaBin: () => undefined,
  vulkanTools: () => ({ glslc: undefined, vulkaninfo: undefined }),
  libraryEnvironment: (binary) => libraryPath('DYLD_LIBRARY_PATH', ':', binary),
  configureArguments: () => [],
  buildArguments: () => [],
  commandLine: (pid) => processCommandLine(pid, 'darwin'),
  processes: (executable) => listProcesses(executable),
  terminateTree: async (pid, graceMs) => await terminateTree(pid, graceMs),
}

/** Windows: executable suffix, PATH lookup, multi-config CMake, taskkill. */
const WINDOWS: PlatformProfile = {
  id: 'win32',
  afterBuild: async () => [],
  runtimePreference: 'supplied-first',
  toolchain: async () => undefined,
  runtimeSource: 'build',
  probeEnvironment: () => ({}),
  serverTuning: () => ({ parallel: 2 }),
  hotwordLimit: (terms) => terms,
  vulkanMemory: () => vulkanHeapBytes(),
  executableSuffix: '.exe',
  isRunnableImage: async (path) => await hasPortableExecutable(path),
  // Ninja first because it is a single command, then the makefile generator that ships with MSVC.
  generatorArguments: (buildEnvironment) => {
    // Searched against the build environment, because that is where nmake appears.
    const searchPath = buildEnvironment?.PATH ?? buildEnvironment?.Path ?? process.env.PATH
    const environment = { ...process.env, ...buildEnvironment, PATH: searchPath }
    if (which('ninja', environment, 'win32') !== undefined) return ['-G', 'Ninja']
    if (which('nmake', environment, 'win32') !== undefined) return ['-G', 'NMake Makefiles']
    return undefined
  },
  buildEnvironment: () => windowsBuildEnvironment(),
  // Windows treats any existing file as executable, so a truncated link would pass the permission
  // check; a real runtime is megabytes.
  rocmBin: () => rocmBin(process.env, 'win32'),
  cudaBin: () => cudaBin(process.env, 'win32'),
  vulkanTools: () => vulkanTools(process.env, 'win32'),
  libraryEnvironment: (binary) => libraryPath('PATH', ';', binary),
  // HIP builds every architecture by default on Windows, which is minutes of work per card nobody
  // owns; the target is named explicitly instead.
  // The compiler is pinned when the MSVC environment is present, because a ROCm install puts its own
  // clang on the path and CMake would otherwise pick whichever comes first.
  // Two names for AMDGPU targets: llama.cpp reads the first, newer hip-config reads the second.
  configureArguments: ({ backend, amdTargets, hipcc, cudaArchitecture, msvc }) => [
    // llama.cpp sets CXX_IS_HIPCC on Windows and compiles the HIP sources as ordinary C++, so the
    // C++ compiler has to be hipcc: MSVC cannot parse the GCC extensions in the HIP headers. The
    // MSVC environment is still exported, because hipcc borrows its headers and libraries.
    ...backend === 'hip' && hipcc !== undefined
      ? [`-DCMAKE_C_COMPILER=${hipcc}`, `-DCMAKE_CXX_COMPILER=${hipcc}`]
      : msvc
        ? ['-DCMAKE_C_COMPILER=cl', '-DCMAKE_CXX_COMPILER=cl']
        : [],
    ...backend === 'hip' && amdTargets !== undefined
      ? [`-DAMDGPU_TARGETS=${amdTargets}`, `-DGPU_TARGETS=${amdTargets}`]
      : [],
    // Left to the default, CUDA compiles for whatever card the build machine has, which is not a
    // decision the build should have to guess at.
    ...backend === 'cuda' && cudaArchitecture !== undefined
      ? [`-DCMAKE_CUDA_ARCHITECTURES=${cudaArchitecture}`]
      : [],
  ],
  // Visual Studio generators ignore CMAKE_BUILD_TYPE and want the configuration at build time.
  buildArguments: () => ['--config', 'Release'],
  commandLine: (pid) => processCommandLine(pid, 'win32'),
  processes: (executable) => listProcesses(executable),
  terminateTree: async (pid, graceMs) => await terminateTree(pid, graceMs),
}

const PROFILES: Partial<Record<NodeJS.Platform, PlatformProfile>> = {
  linux: LINUX,
  darwin: DARWIN,
  win32: WINDOWS,
}
