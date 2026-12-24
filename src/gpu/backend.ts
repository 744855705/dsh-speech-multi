/**
 * GPU backend detection.
 *
 * The plugin cannot assume a vendor: the same build has to light up on a ROCm workstation, a CUDA
 * box, and an older card that only has Vulkan. Detection therefore probes the toolchains that are
 * actually installed and reports the best one, plus how much memory the device has, so the catalog
 * can decide which models to offer.
 *
 * macOS is the exception on both counts. There is no installable toolchain: Metal ships with the
 * system, so the platform itself is the readiness condition. And its GPUs are described by
 * `system_profiler` rather than by a vendor tool, with the integrated part listed beside the card
 * and the two using different keys.
 *
 * Integrated GPUs are excluded, not just deprioritised. Every modern desktop ships one, the drivers
 * list it next to the discrete card, and its shared memory reads as a large number; a model placed
 * there would run an order of magnitude slower while the discrete card sat idle.
 */
import { readFileSync } from 'node:fs'
import { totalmem } from 'node:os'
import { join } from 'node:path'
import { currentPlatform, probe, vulkanIntegerDotProduct, type PlatformProfile } from './platform.ts'

/** Backend llama.cpp is built against. */
export type GpuBackend = 'metal' | 'hip' | 'cuda' | 'vulkan' | 'opencl'

/** What the machine can offer. */
export interface GpuDevice {
  /** Backend to build llama.cpp with. */
  readonly backend: GpuBackend
  /**
   * What the device can do, when it was determined.
   *
   * Absent means unknown, and unknown never restricts the catalogue: only a device that definitely
   * lacks a feature is treated as unable to run the models that need it.
   */
  readonly capabilities?: { readonly integerDotProduct?: boolean | undefined } | undefined
  /** Total device memory in bytes; 0 when the driver will not say. */
  readonly vramBytes: number
  /** Driver-provided device name, for the log line only. */
  readonly name: string
}

/** What kind of device a probe found. */
export type DeviceKind = 'discrete' | 'integrated' | 'software'

/** One device as a driver reported it, before any filtering. */
export interface RawDevice {
  /** Driver-provided name. */
  readonly name: string
  /** Total memory in bytes. */
  readonly vramBytes: number
  /** Class the driver reported; absent when the probe cannot tell, and then the name decides. */
  readonly kind?: DeviceKind | undefined
}

/**
 * Names an integrated GPU reports on the AMD stack.
 *
 * An APU is enumerated as a card whose product name is the *CPU* — "AMD Ryzen 7 9700X 8-Core
 * Processor" — or as a bare "Radeon(TM) Graphics" with no model number, while a discrete card
 * always carries a model designation.
 */
const INTEGRATED_PATTERNS: readonly RegExp[] = [
  /\bRyzen\b/iu,
  /\bProcessor\b/iu,
  /\bAPU\b/iu,
  /Radeon(?:\(TM\)|™)?\s*Graphics\b/iu,
  /\bVega\s+\d+\b/iu,
  /\bIntel(?:\(R\)|®)?\b.*\b(?:UHD|HD|Iris)\b/iu,
  // A phone's GPU is part of the same package as the processor and shares its memory; the OpenCL
  // report says nothing about the class, so the name is what identifies it.
  /\bAdreno\b/iu,
  /\bMali\b/iu,
  /\bPowerVR\b/iu,
]

/**
 * Whether a device name belongs to an integrated GPU.
 * @param name - driver-reported product name.
 * @returns true when the device is part of the CPU package.
 */
export function isIntegratedName(name: string): boolean {
  return INTEGRATED_PATTERNS.some((pattern) => pattern.test(name))
}

/**
 * Choose the device a model should run on.
 *
 * Integrated devices are dropped outright, then the largest remaining one wins: a machine with two
 * discrete cards should use the roomier one, and a machine with only an integrated GPU yields
 * undefined so the plugin offers no GPU provider at all.
 * @param devices - devices as reported by one driver.
 * @returns the selected device, or undefined when only integrated devices were reported.
 */
export function pickDiscreteDevice(devices: readonly RawDevice[]): RawDevice | undefined {
  return pickDevice(devices, 'discrete')
}

/** Which class of device a machine may use. */
export type DeviceClass = 'auto' | 'discrete' | 'integrated'

/**
 * Whether a device is integrated.
 *
 * The driver's own class wins when it reported one: a discrete card can carry a generic name like
 * "AMD Radeon Graphics", and guessing from the name would drop it. The name is only consulted when
 * the driver said nothing.
 * @param device - device as a probe reported it.
 * @returns true when the device shares memory with the processor.
 */
export function isIntegratedDevice(device: RawDevice): boolean {
  return deviceKind(device) === 'integrated'
}

/**
 * Class of a device, falling back to what its name implies.
 *
 * The driver is authoritative when it says something: a software rasterizer reports CPU and a phone
 * GPU reports integrated, neither of which a name would reveal.
 * @param device - device as a probe reported it.
 * @returns its class.
 */
export function deviceKind(device: RawDevice): DeviceKind {
  return device.kind ?? kindFromName(device.name)
}

/**
 * Class implied by a name, for the probes that report no class of their own.
 * @param name - device name as reported.
 * @returns integrated when the name reads like a shared-memory part, discrete otherwise.
 */
export function kindFromName(name: string): DeviceKind {
  return isIntegratedName(name) ? 'integrated' : 'discrete'
}

/**
 * Choose one device out of what the probes found.
 *
 * `auto` prefers the discrete card and falls back to the integrated one, which is what a phone or a
 * laptop without a discrete card has: refusing to use what is there would leave the plugin with no
 * GPU at all on those machines.
 * @param devices - devices as reported.
 * @param preference - which class to accept.
 * @returns the largest device of the accepted class, or undefined.
 */
export function pickDevice(devices: readonly RawDevice[], preference: DeviceClass,
  systemMemoryBytes = 0): RawDevice | undefined {
  // Normalize first: an integrated device that reports no heap of its own still has a budget, and
  // dropping it for reading zero would make that budget unreachable.
  const normalized = devices
    .filter((device) => deviceKind(device) !== 'software')
    .map((device) => ({
      ...device,
      vramBytes: usableDeviceMemory(device.vramBytes, systemMemoryBytes, isIntegratedDevice(device)),
    }))
    .filter((device) => Number.isFinite(device.vramBytes) && device.vramBytes > 0)
  const accepted = normalized.filter((device) => {
    const kind = deviceKind(device)
    if (preference === 'discrete') return kind === 'discrete'
    if (preference === 'integrated') return kind === 'integrated'
    return true
  })
  const largest = (list: readonly RawDevice[]): RawDevice | undefined => {
    let best: RawDevice | undefined
    for (const device of list) {
      if (best === undefined || device.vramBytes > best.vramBytes) best = device
    }
    return best
  }
  if (preference !== 'auto') return largest(accepted)
  // Discrete first; the integrated part is only worth using when nothing better is present.
  return largest(accepted.filter((device) => deviceKind(device) === 'discrete'))
    ?? largest(accepted.filter((device) => deviceKind(device) === 'integrated'))
}

/**
 * Memory a device may use, when it shares system memory and reports none of its own.
 *
 * An integrated GPU on a phone reports an adapter but no dedicated heap, so a device rejected for
 * having zero bytes would leave those machines without a GPU despite the configuration asking for
 * one. Half of system memory is a deliberately cautious share: the operating system, the window
 * server and the model all draw on the same pool.
 * @param reported - memory the probe reported.
 * @param systemMemoryBytes - total system memory.
 * @param integrated - whether the device shares memory.
 * @returns the memory to plan with.
 */
export function usableDeviceMemory(reported: number, systemMemoryBytes: number, integrated: boolean): number {
  if (reported > 0) return reported
  if (!integrated) return reported
  return Math.floor(systemMemoryBytes * 0.5)
}

/**
 * List the devices the ROCm tooling reports.
 * @returns per-card name and memory, or undefined when rocm-smi is absent or unparsable.
 */
function rocmDevices(): readonly RawDevice[] | undefined {
  const stdout = probe('rocm-smi', ['--showmeminfo', 'vram', '--showproductname', '--json'])
  if (stdout === undefined) return undefined
  try {
    const parsed: unknown = JSON.parse(stdout)
    if (typeof parsed !== 'object' || parsed === null) return undefined
    const devices: RawDevice[] = []
    for (const value of Object.values(parsed as Record<string, unknown>)) {
      if (typeof value !== 'object' || value === null) continue
      const record = value as Record<string, unknown>
      const vramBytes = Number(record['VRAM Total Memory (B)'])
      if (!Number.isFinite(vramBytes) || vramBytes <= 0) continue
      const series = record['Card Series']
      const name = typeof series === 'string' && series.length > 0 ? series : 'AMD GPU'
      devices.push({ name, vramBytes, kind: kindFromName(name) })
    }
    return devices.length > 0 ? devices : undefined
  } catch {
    return undefined
  }
}

/**
 * Parse the device blocks `hipInfo` prints.
 *
 * The Windows ROCm package ships no SMI, so the same facts come from this tool instead: one block
 * per device, a name and a memory total, both plain text.
 * @param stdout - output of `hipInfo`.
 * @returns per-device name and memory, or undefined when no block carried both.
 */
export function parseHipInfo(stdout: string): readonly RawDevice[] | undefined {
  const devices: RawDevice[] = []
  for (const block of stdout.split(/device#\s*\d+/u).slice(1)) {
    const name = /Name:\s*(.+)/u.exec(block)?.[1]?.trim()
    const gb = /totalGlobalMem:\s*([\d.]+)\s*GB/u.exec(block)?.[1]
    if (name === undefined || gb === undefined) continue
    const vramBytes = Math.round(Number(gb) * 1024 ** 3)
    if (!Number.isFinite(vramBytes) || vramBytes <= 0) continue
    devices.push({ name, vramBytes, kind: kindFromName(name) })
  }
  return devices.length > 0 ? devices : undefined
}

/**
 * List the devices nvidia-smi reports.
 *
 * NVIDIA workstations expose only discrete cards, so the integrated-GPU filter is a no-op here;
 * it still runs, because a Jetson-style unified-memory device must not silently win the selection.
 * @returns per-card name and memory, or undefined when nvidia-smi is absent.
 */
function cudaDevices(): readonly RawDevice[] | undefined {
  const stdout = probe('nvidia-smi', ['--query-gpu=name,memory.total', '--format=csv,noheader,nounits'])
  if (stdout === undefined) return undefined
  const devices: RawDevice[] = []
  for (const line of stdout.trim().split('\n')) {
    const [name, mib] = line.split(',').map((part) => part.trim())
    const vramBytes = Number(mib) * 1024 * 1024
    if (name !== undefined && Number.isFinite(vramBytes) && vramBytes > 0) {
      devices.push({ name, vramBytes, kind: kindFromName(name) })
    }
  }
  return devices.length > 0 ? devices : undefined
}

/**
 * Parse the memory string the macOS profiler prints, such as `4 GB` or `1536 MB`.
 *
 * The units are binary on this platform, and the difference matters: reading "4 GB" as four billion
 * bytes would clear a 1.7B model that a four-gigabyte card cannot actually hold.
 * @param value - raw value from the profiler.
 * @returns bytes, or undefined when the field is absent or unparsable.
 */
export function parseMacMemory(value: unknown): number | undefined {
  if (typeof value !== 'string') return undefined
  const match = /^(\d+(?:\.\d+)?)\s*(GB|MB)$/iu.exec(value.trim())
  if (match?.[1] === undefined || match[2] === undefined) return undefined
  const scale = match[2].toUpperCase() === 'GB' ? 1024 ** 3 : 1024 ** 2
  return Math.round(Number(match[1]) * scale)
}

/**
 * Share of the nominal figure a Metal model may use.
 *
 * Ten percent is left for what the driver and the window server keep regardless, which is small
 * enough that a card's own size still decides what fits. The estimate is deliberately not tighter:
 * on a Mac whose discrete card drives no display, the system reports almost the whole device as
 * available, and a conservative fraction would hide models the card can hold. The choice of model
 * is the user's either way.
 */
export const METAL_USABLE_RATIO = 0.9

/**
 * GPUs as macOS reports them.
 *
 * Two shapes matter. An Intel Mac lists the integrated part beside the discrete PCIe card, and the
 * two carry different keys: the integrated one uses `_spdisplays_vram` plus
 * `spdisplays_vram_shared`, while the card uses `spdisplays_vram`. An Apple Silicon Mac lists one
 * GPU whose memory is the system memory, and filtering that out as integrated would leave every M
 * series machine without a GPU provider at all.
 * @param unified - true on Apple Silicon, where memory is shared with the CPU by design.
 * @returns per-device name, memory and class, or undefined when the profiler is unavailable.
 */
export function parseMacDevices(stdout: string, unified: boolean,
  systemMemoryBytes = totalmem()): readonly RawDevice[] | undefined {
  let entries: unknown
  try {
    entries = (JSON.parse(stdout) as { SPDisplaysDataType?: unknown }).SPDisplaysDataType
  } catch {
    return undefined
  }
  if (!Array.isArray(entries)) return undefined
  const devices: RawDevice[] = []
  for (const entry of entries) {
    if (typeof entry !== 'object' || entry === null) continue
    const record = entry as Record<string, unknown>
    const name = typeof record.sppci_model === 'string' ? record.sppci_model : undefined
    if (name === undefined) continue
    const nominal = parseMacMemory(record.spdisplays_vram ?? record._spdisplays_vram)
    const vramBytes = unified
      ? Math.floor(systemMemoryBytes * METAL_USABLE_RATIO)
      : Math.floor((nominal ?? 0) * METAL_USABLE_RATIO)
    const shared = record.spdisplays_vram_shared !== undefined
    const builtin = record.sppci_bus === 'spdisplays_builtin'
    devices.push({ name, vramBytes, kind: unified || shared || builtin ? 'integrated' : 'discrete' })
  }
  return devices.length > 0 ? devices : undefined
}

/**
 * GPUs as macOS reports them, from the live profiler.
 * @param unified - true on Apple Silicon, where memory is shared with the CPU by design.
 * @returns per-device name, memory and class, or undefined when the profiler is unavailable.
 */
function metalDevices(unified = process.arch === 'arm64'): readonly RawDevice[] | undefined {
  const stdout = probe('system_profiler', ['SPDisplaysDataType', '-json'])
  if (stdout === undefined) return undefined
  return parseMacDevices(stdout, unified)
}

export function kernelVramBytes(read: (path: string) => string = (path) => readFileSync(path, 'utf8')): number {
  let largest = 0
  for (const card of ['card0', 'card1', 'card2', 'card3', 'card4', 'card5']) {
    try {
      const raw = Number(read(`/sys/class/drm/${card}/device/mem_info_vram_total`).trim())
      if (Number.isFinite(raw) && raw > largest) largest = raw
    } catch {
      // Card absent or the driver does not publish the file.
    }
  }
  return largest
}

/**
 * List the devices Vulkan reports, using the driver's own device class.
 *
 * This is the one backend that states the device type explicitly, so its answer is taken as-is
 * rather than guessed from the name.
 * @returns per-device name, memory and class, or undefined when vulkaninfo is absent.
 */
function vulkanDevices(platform: PlatformProfile): readonly RawDevice[] | undefined {
  const tool = platform.vulkanTools().vulkaninfo
  if (tool === undefined) return undefined
  // The path and the environment both come from the profile: on Android the probe has to run under
  // the Android loader with the runtime's libraries on the path, and the guest's own binary would
  // only ever see the software rasterizer.
  const stdout = probe(tool, ['--summary'], { env: platform.probeEnvironment() })
  if (stdout === undefined) return undefined
  const devices: RawDevice[] = []
  const blocks = stdout.split(/GPU\d+:/u)
  for (const block of blocks) {
    const name = /deviceName\s*=\s*(.+)/u.exec(block)?.[1]?.trim()
    if (name === undefined) continue
    const type = /deviceType\s*=\s*(\S+)/u.exec(block)?.[1] ?? ''
    let vramBytes = 0
    for (const match of block.matchAll(/(\d+)\s*MiB/gu)) vramBytes = Math.max(vramBytes, Number(match[1]) * 1024 * 1024)
    // The driver states the class, which is the one place a software rasterizer can be told apart
    // from a real card: it reports CPU.
    const kind: DeviceKind = type.includes('INTEGRATED')
      ? 'integrated'
      : type.includes('CPU')
        ? 'software'
        : 'discrete'
    // The summary never states memory; the platform says where the real figure comes from.
    if (vramBytes === 0 && kind === 'discrete') vramBytes = platform.vulkanMemory()
    devices.push({ name, vramBytes, kind })
  }
  return devices.length > 0 ? devices : undefined
}

/**
 * Parse the device list llama.cpp prints for its OpenCL backend.
 *
 * The runtime is the only thing that can enumerate the vendor device, so its own report is the
 * source: one line per device, with the name and the memory it may use.
 * @param stdout - output of `--list-devices`.
 * @returns per-device name and memory, or undefined when no OpenCL device was listed.
 */
export function parseOpenClDevices(stdout: string): readonly RawDevice[] | undefined {
  const devices: RawDevice[] = []
  for (const line of stdout.split('\n')) {
    const match = /^\s*GPUOpenCL:\s*(.+?)\s*\((\d+)\s*MiB,\s*(\d+)\s*MiB free\)/u.exec(line)
    if (match?.[1] === undefined) continue
    const name = match[1].trim()
    const vramBytes = Number(match[2]) * 1024 * 1024
    if (!Number.isFinite(vramBytes) || vramBytes <= 0) continue
    // A phone's GPU shares memory with the processor; the driver reports it that way.
    devices.push({ name, vramBytes, kind: kindFromName(name) })
  }
  return devices.length > 0 ? devices : undefined
}

/**
 * Ask the runtime which OpenCL devices it can see.
 * @param platform - platform profile supplying the probe environment.
 * @param binary - runtime executable.
 * @returns the devices, or undefined when the probe failed.
 */
function openclDevices(platform: PlatformProfile, binary: string | undefined): readonly RawDevice[] | undefined {
  if (binary === undefined) return undefined
  const stdout = probe(binary, ['--list-devices'], { env: platform.probeEnvironment() })
  return stdout === undefined ? undefined : parseOpenClDevices(stdout)
}

/**
 * Probe the machine for a usable discrete GPU.
 *
 * Preference order is HIP, then CUDA, then Vulkan: the first two build against the vendor's own
 * math libraries and are measurably faster than the portable path, while Vulkan is what remains
 * usable on an older card that has no vendor stack installed.
 * A configured backend is a preference, not a requirement: if it cannot be built on this machine the
 * plugin falls back to whatever the probe finds rather than losing GPU support over a stale config
 * line. Silence is deliberate — the alternative is a plugin that refuses to start because a setting
 * describes a machine it is not running on.
 * @param prefer - backend to try first, for testing and for pinning a machine's choice.
 * @param platform - platform profile supplying the probes.
 * @param deviceClass - whether an integrated GPU may stand in for a discrete one.
 * @param systemMemoryBytes - total system memory, the budget an integrated GPU shares.
 * @returns the chosen device, or undefined when no acceptable one is available.
 */
export function detectGpu(prefer?: GpuBackend | undefined,
  platform: PlatformProfile = currentPlatform(),
  deviceClass: DeviceClass = 'auto',
  systemMemoryBytes = totalmem(),
  openclBinary?: string | undefined): GpuDevice | undefined {
  const hipDevices = (): readonly RawDevice[] | undefined =>
    platform.id === 'win32' ? windowsHipDevices(platform) : rocmDevices()
  const candidates: readonly {
    backend: GpuBackend
    ready: () => boolean
    list: () => readonly RawDevice[] | undefined
  }[] = [
    // Metal ships with macOS: there is no toolchain to install, so the platform is the condition.
    { backend: 'metal', ready: () => platform.id === 'darwin', list: () => metalDevices() },
    {
      backend: 'hip',
      ready: () => platform.id !== 'darwin' && platform.rocmBin() !== undefined,
      list: hipDevices,
    },
    {
      backend: 'cuda',
      ready: () => platform.id !== 'darwin' && platform.cudaBin() !== undefined,
      list: cudaDevices,
    },
    {
      backend: 'vulkan',
      ready: () => {
        // A host that cross-compiles does not build Vulkan at all: on Adreno its quantised kernels
        // return garbled text for everything but BF16, while OpenCL is correct at every precision.
        if (platform.runtimePreference === 'build-first') return false
        const tools = platform.vulkanTools()
        if (tools.vulkaninfo === undefined) return false
        // glslc only matters where the shaders are compiled from source; a supplied runtime carries
        // its backend already built, and requiring the compiler would hide a working GPU.
        return platform.runtimeSource === 'external' || tools.glslc !== undefined
      },
      list: () => vulkanDevices(platform),
    },
    {
      backend: 'opencl',
      // The only way to enumerate an OpenCL device is to ask the runtime, because no standalone tool
      // reports the vendor driver on this platform.
      ready: () => openclBinary !== undefined,
      list: () => openclDevices(platform, openclBinary),
    },
  ]
  const usable = (candidate: (typeof candidates)[number]): GpuDevice | undefined => {
    if (!candidate.ready()) return undefined
    const devices = candidate.list()
    if (devices === undefined) return undefined
    // The selection already normalized each device against the memory budget.
    const device = pickDevice(devices, deviceClass, systemMemoryBytes)
    if (device === undefined) return undefined
    // Only the Vulkan path needs the feature probe: on OpenCL the quantised kernels are correct, so
    // withholding them there would hide models the device runs perfectly well.
    const capabilities = candidate.backend === 'vulkan'
      ? { integerDotProduct: vulkanIntegerDotProduct(platform.vulkanTools().vulkaninfo, platform.probeEnvironment()) }
      : undefined
    return { backend: candidate.backend, vramBytes: device.vramBytes, name: device.name, ...capabilities === undefined ? {} : { capabilities } }
  }
  if (prefer !== undefined) {
    const chosen = candidates.find((candidate) => candidate.backend === prefer)
    const device = chosen === undefined ? undefined : usable(chosen)
    if (device !== undefined) return device
  }
  for (const candidate of candidates) {
    const device = usable(candidate)
    if (device !== undefined) return device
  }
  return undefined
}

/**
 * Devices as the Windows HIP tooling reports them.
 * @param platform - profile supplying the tool location.
 * @returns per-device name and memory, or undefined when `hipInfo` is unavailable.
 */
function windowsHipDevices(platform: PlatformProfile): readonly RawDevice[] | undefined {
  const bin = platform.rocmBin()
  if (bin === undefined) return undefined
  const stdout = probe(join(bin, 'hipInfo.exe'), [])
  return stdout === undefined ? undefined : parseHipInfo(stdout)
}

/**
 * Compute capability of the first NVIDIA card, in the form CMake wants.
 *
 * Without it CUDA compiles for whatever the build machine has, so a binary built on one card is
 * wrong for another, and the choice is invisible in the build output.
 * @returns a value such as `8.6`, or undefined when nvidia-smi cannot report it.
 */
export function cudaArchitecture(): string | undefined {
  const stdout = probe('nvidia-smi', ['--query-gpu=compute_cap', '--format=csv,noheader'])
  const value = stdout?.trim().split('\n')[0]?.trim()
  return value === undefined || !/^\d+\.\d+$/u.test(value) ? undefined : value
}

/**
 * The GPU architectures a Windows HIP build must target.
 *
 * Without this the compiler builds for every card the toolkit knows, which is many minutes of work
 * and a common source of failures for cards the machine does not have.
 * @param platform - profile supplying the tool location.
 * @returns the architecture list, or undefined when it cannot be read.
 */
export function amdGpuTargets(platform: PlatformProfile = currentPlatform(),
  deviceName?: string | undefined): string | undefined {
  const bin = platform.rocmBin()
  if (bin === undefined) return undefined
  const stdout = probe(join(bin, 'hipInfo.exe'), [])
  if (stdout === undefined) return undefined
  const blocks = stdout.split(/device#\s*\d+/u).slice(1)
  const wanted = deviceName === undefined
    ? blocks
    : blocks.filter((block) => block.includes(deviceName))
  const found = new Set<string>()
  for (const block of wanted.length === 0 ? blocks : wanted) {
    const arch = /gcnArchName:\s*(gfx[0-9a-z]+)/iu.exec(block)?.[1]
    if (arch !== undefined) found.add(arch)
  }
  return found.size === 0 ? undefined : [...found].join(';')
}
