import { type PlatformProfile } from './platform.ts';
/** Backend llama.cpp is built against. */
export type GpuBackend = 'metal' | 'hip' | 'cuda' | 'vulkan';
/** What the machine can offer. */
export interface GpuDevice {
    /** Backend to build llama.cpp with. */
    readonly backend: GpuBackend;
    /** Total device memory in bytes; 0 when the driver will not say. */
    readonly vramBytes: number;
    /** Driver-provided device name, for the log line only. */
    readonly name: string;
}
/** One device as a driver reported it, before any filtering. */
export interface RawDevice {
    /** Driver-provided name. */
    readonly name: string;
    /** Total memory in bytes. */
    readonly vramBytes: number;
    /** Set when the driver itself says the device is integrated. */
    readonly integrated?: boolean | undefined;
}
/**
 * Whether a device name belongs to an integrated GPU.
 * @param name - driver-reported product name.
 * @returns true when the device is part of the CPU package.
 */
export declare function isIntegratedName(name: string): boolean;
/**
 * Choose the device a model should run on.
 *
 * Integrated devices are dropped outright, then the largest remaining one wins: a machine with two
 * discrete cards should use the roomier one, and a machine with only an integrated GPU yields
 * undefined so the plugin offers no GPU provider at all.
 * @param devices - devices as reported by one driver.
 * @returns the selected device, or undefined when only integrated devices were reported.
 */
export declare function pickDiscreteDevice(devices: readonly RawDevice[]): RawDevice | undefined;
/**
 * Parse the device blocks `hipInfo` prints.
 *
 * The Windows ROCm package ships no SMI, so the same facts come from this tool instead: one block
 * per device, a name and a memory total, both plain text.
 * @param stdout - output of `hipInfo`.
 * @returns per-device name and memory, or undefined when no block carried both.
 */
export declare function parseHipInfo(stdout: string): readonly RawDevice[] | undefined;
/**
 * Largest device-local heap a full `vulkaninfo` run reports.
 *
 * The summary says nothing about memory, and Windows has no sysfs to fall back on, so the detailed
 * report is the only source left: each heap prints its size, and the device-local one is the card's
 * own memory rather than host-visible staging memory.
 * @param stdout - output of `vulkaninfo` without `--summary`.
 * @returns bytes, or undefined when no heap was found.
 */
export declare function parseVulkanHeaps(stdout: string): number | undefined;
/**
 * Parse the memory string the macOS profiler prints, such as `4 GB` or `1536 MB`.
 *
 * The units are binary on this platform, and the difference matters: reading "4 GB" as four billion
 * bytes would clear a 1.7B model that a four-gigabyte card cannot actually hold.
 * @param value - raw value from the profiler.
 * @returns bytes, or undefined when the field is absent or unparsable.
 */
export declare function parseMacMemory(value: unknown): number | undefined;
/**
 * Share of the nominal figure a Metal model may use.
 *
 * Ten percent is left for what the driver and the window server keep regardless, which is small
 * enough that a card's own size still decides what fits. The estimate is deliberately not tighter:
 * on a Mac whose discrete card drives no display, the system reports almost the whole device as
 * available, and a conservative fraction would hide models the card can hold. The choice of model
 * is the user's either way.
 */
export declare const METAL_USABLE_RATIO = 0.9;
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
export declare function parseMacDevices(stdout: string, unified: boolean, systemMemoryBytes?: number): readonly RawDevice[] | undefined;
export declare function kernelVramBytes(read?: (path: string) => string): number;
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
export declare function detectGpu(prefer?: GpuBackend | undefined, platform?: PlatformProfile): GpuDevice | undefined;
/**
 * The GPU architectures a Windows HIP build must target.
 *
 * Without this the compiler builds for every card the toolkit knows, which is many minutes of work
 * and a common source of failures for cards the machine does not have.
 * @param platform - profile supplying the tool location.
 * @returns the architecture list, or undefined when it cannot be read.
 */
export declare function amdGpuTargets(platform?: PlatformProfile): string | undefined;
