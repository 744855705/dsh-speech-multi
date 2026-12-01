import { type PlatformProfile } from './platform.ts';
/** Backend llama.cpp is built against. */
export type GpuBackend = 'metal' | 'hip' | 'cuda' | 'vulkan' | 'opencl';
/** What the machine can offer. */
export interface GpuDevice {
    /** Backend to build llama.cpp with. */
    readonly backend: GpuBackend;
    /**
     * What the device can do, when it was determined.
     *
     * Absent means unknown, and unknown never restricts the catalogue: only a device that definitely
     * lacks a feature is treated as unable to run the models that need it.
     */
    readonly capabilities?: {
        readonly integerDotProduct?: boolean | undefined;
    } | undefined;
    /** Total device memory in bytes; 0 when the driver will not say. */
    readonly vramBytes: number;
    /** Driver-provided device name, for the log line only. */
    readonly name: string;
}
/** What kind of device a probe found. */
export type DeviceKind = 'discrete' | 'integrated' | 'software';
/** One device as a driver reported it, before any filtering. */
export interface RawDevice {
    /** Driver-provided name. */
    readonly name: string;
    /** Total memory in bytes. */
    readonly vramBytes: number;
    /** Class the driver reported; absent when the probe cannot tell, and then the name decides. */
    readonly kind?: DeviceKind | undefined;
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
/** Which class of device a machine may use. */
export type DeviceClass = 'auto' | 'discrete' | 'integrated';
/**
 * Whether a device is integrated.
 *
 * The driver's own class wins when it reported one: a discrete card can carry a generic name like
 * "AMD Radeon Graphics", and guessing from the name would drop it. The name is only consulted when
 * the driver said nothing.
 * @param device - device as a probe reported it.
 * @returns true when the device shares memory with the processor.
 */
export declare function isIntegratedDevice(device: RawDevice): boolean;
/**
 * Class of a device, falling back to what its name implies.
 *
 * The driver is authoritative when it says something: a software rasterizer reports CPU and a phone
 * GPU reports integrated, neither of which a name would reveal.
 * @param device - device as a probe reported it.
 * @returns its class.
 */
export declare function deviceKind(device: RawDevice): DeviceKind;
/**
 * Class implied by a name, for the probes that report no class of their own.
 * @param name - device name as reported.
 * @returns integrated when the name reads like a shared-memory part, discrete otherwise.
 */
export declare function kindFromName(name: string): DeviceKind;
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
export declare function pickDevice(devices: readonly RawDevice[], preference: DeviceClass, systemMemoryBytes?: number): RawDevice | undefined;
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
export declare function usableDeviceMemory(reported: number, systemMemoryBytes: number, integrated: boolean): number;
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
 * Parse the device list llama.cpp prints for its OpenCL backend.
 *
 * The runtime is the only thing that can enumerate the vendor device, so its own report is the
 * source: one line per device, with the name and the memory it may use.
 * @param stdout - output of `--list-devices`.
 * @returns per-device name and memory, or undefined when no OpenCL device was listed.
 */
export declare function parseOpenClDevices(stdout: string): readonly RawDevice[] | undefined;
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
export declare function detectGpu(prefer?: GpuBackend | undefined, platform?: PlatformProfile, deviceClass?: DeviceClass, systemMemoryBytes?: number, openclBinary?: string | undefined): GpuDevice | undefined;
/**
 * Compute capability of the first NVIDIA card, in the form CMake wants.
 *
 * Without it CUDA compiles for whatever the build machine has, so a binary built on one card is
 * wrong for another, and the choice is invisible in the build output.
 * @returns a value such as `8.6`, or undefined when nvidia-smi cannot report it.
 */
export declare function cudaArchitecture(): string | undefined;
/**
 * The GPU architectures a Windows HIP build must target.
 *
 * Without this the compiler builds for every card the toolkit knows, which is many minutes of work
 * and a common source of failures for cards the machine does not have.
 * @param platform - profile supplying the tool location.
 * @returns the architecture list, or undefined when it cannot be read.
 */
export declare function amdGpuTargets(platform?: PlatformProfile, deviceName?: string | undefined): string | undefined;
