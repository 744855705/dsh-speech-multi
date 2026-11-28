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
import { execFileSync } from 'node:child_process'
import { accessSync, constants, readFileSync } from 'node:fs'
import { totalmem } from 'node:os'

/** Backend llama.cpp is built against. */
export type GpuBackend = 'metal' | 'hip' | 'cuda' | 'vulkan'

/** What the machine can offer. */
export interface GpuDevice {
  /** Backend to build llama.cpp with. */
  readonly backend: GpuBackend
  /** Total device memory in bytes; 0 when the driver will not say. */
  readonly vramBytes: number
  /** Driver-provided device name, for the log line only. */
  readonly name: string
}

/** One device as a driver reported it, before any filtering. */
export interface RawDevice {
  /** Driver-provided name. */
  readonly name: string
  /** Total memory in bytes. */
  readonly vramBytes: number
  /** Set when the driver itself says the device is integrated. */
  readonly integrated?: boolean | undefined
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
  let best: RawDevice | undefined
  for (const device of devices) {
    if (device.integrated === true) continue
    if (isIntegratedName(device.name)) continue
    if (!Number.isFinite(device.vramBytes) || device.vramBytes <= 0) continue
    if (best === undefined || device.vramBytes > best.vramBytes) best = device
  }
  return best
}

/**
 * Whether a path exists and is executable.
 * @param path - absolute path.
 * @returns true when it can be executed.
 */
function executable(path: string): boolean {
  try {
    accessSync(path, constants.X_OK)
    return true
  } catch {
    return false
  }
}

/**
 * Run a probe command and return its standard output.
 * @param command - executable name.
 * @param argv - arguments.
 * @returns standard output, or undefined when the command is missing or fails.
 */
function probe(command: string, argv: readonly string[]): string | undefined {
  try {
    return execFileSync(command, [...argv], { encoding: 'utf8', timeout: 15_000, stdio: ['ignore', 'pipe', 'ignore'] })
  } catch {
    return undefined
  }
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
      devices.push({ name: typeof series === 'string' && series.length > 0 ? series : 'AMD GPU', vramBytes })
    }
    return devices.length > 0 ? devices : undefined
  } catch {
    return undefined
  }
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
    if (name !== undefined && Number.isFinite(vramBytes) && vramBytes > 0) devices.push({ name, vramBytes })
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
    devices.push({ name, vramBytes, integrated: unified ? false : shared || builtin })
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
function vulkanDevices(): readonly RawDevice[] | undefined {
  const stdout = probe('vulkaninfo', ['--summary'])
  if (stdout === undefined) return undefined
  const devices: RawDevice[] = []
  const blocks = stdout.split(/GPU\d+:/u)
  for (const block of blocks) {
    const name = /deviceName\s*=\s*(.+)/u.exec(block)?.[1]?.trim()
    if (name === undefined) continue
    const type = /deviceType\s*=\s*(\S+)/u.exec(block)?.[1] ?? ''
    let vramBytes = 0
    for (const match of block.matchAll(/(\d+)\s*MiB/gu)) vramBytes = Math.max(vramBytes, Number(match[1]) * 1024 * 1024)
    const integrated = type.includes('INTEGRATED')
    if (vramBytes === 0 && !integrated) vramBytes = kernelVramBytes()
    devices.push({ name, vramBytes, integrated })
  }
  return devices.length > 0 ? devices : undefined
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
 * @returns the device, or undefined when no discrete GPU is available.
 */
export function detectGpu(prefer?: GpuBackend | undefined): GpuDevice | undefined {
  const candidates: readonly {
    backend: GpuBackend
    ready: () => boolean
    list: () => readonly RawDevice[] | undefined
  }[] = [
    // Metal ships with macOS: there is no toolchain to install, so the platform is the condition.
    { backend: 'metal', ready: () => process.platform === 'darwin', list: () => metalDevices() },
    { backend: 'hip', ready: () => executable('/opt/rocm/bin/hipcc'), list: rocmDevices },
    {
      backend: 'cuda',
      ready: () => executable('/usr/local/cuda/bin/nvcc') || executable('/opt/cuda/bin/nvcc'),
      list: cudaDevices,
    },
    {
      backend: 'vulkan',
      ready: () => executable('/usr/bin/glslc') && executable('/usr/bin/vulkaninfo'),
      list: vulkanDevices,
    },
  ]
  const usable = (candidate: (typeof candidates)[number]): GpuDevice | undefined => {
    if (!candidate.ready()) return undefined
    const devices = candidate.list()
    if (devices === undefined) return undefined
    const device = pickDiscreteDevice(devices)
    if (device === undefined) return undefined
    return { backend: candidate.backend, vramBytes: device.vramBytes, name: device.name }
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
