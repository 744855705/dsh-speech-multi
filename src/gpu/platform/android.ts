/**
 * The Android host profile.
 *
 * The plugin's own process runs inside a PRoot Ubuntu on the phone, so `process.platform` says
 * linux and every tool the guest provides links against its own glibc loader. That loader cannot
 * reach the GPU driver: Adreno is only visible through Android's linker and `/vendor/lib64/hw`.
 * Probing with the guest's `vulkaninfo` therefore finds a software rasterizer and nothing else.
 *
 * Everything here exists to close that gap, and nothing here runs on another platform: this module
 * is only reached when the host says it is Android, and the profile it builds differs from Linux in
 * exactly four places — the probe environment, the Vulkan tools, the runtime source, and the server
 * tuning the driver needs.
 */
import { existsSync } from 'node:fs'
import { delimiter, dirname, join } from 'node:path'
import type { PlatformProfile } from '../platform.ts'

/** Marker the Android system image always carries, absent on an ordinary Linux desktop. */
const ANDROID_LIBC = '/system/lib64/libc.so'

/** Directory where the Vulkan driver's vendor implementation lives. */
const ANDROID_VENDOR_HW = '/vendor/lib64/hw'

/** Directories the Android loader searches for the Vulkan driver and its dependencies. */
export const ANDROID_LIBRARY_DIRECTORIES: readonly string[] = [
  '/system/lib64',
  '/vendor/lib64',
  ANDROID_VENDOR_HW,
]

/**
 * Whether this host is Android.
 *
 * A PRoot Ubuntu reports linux, so the decision cannot come from `process.platform`; it comes from
 * the system image the App binds into the guest. Both markers are required, because either alone
 * appears on some misconfigured desktop.
 * @param exists - file existence check, injected for tests.
 * @returns true when the host is an Android system image.
 */
export function isAndroidHost(exists: (path: string) => boolean = existsSync): boolean {
  return exists(ANDROID_LIBC) && exists(ANDROID_VENDOR_HW)
}

/**
 * Library path that reaches the Android Vulkan driver.
 * @param runtimeDirectory - unpacked runtime, when one is configured.
 * @param existing - library path already in force.
 * @returns the entries to merge into a child environment.
 */
export function androidLibraryPath(runtimeDirectory: string | undefined,
  existing: string | undefined, binaryDirectory?: string | undefined): Record<string, string> {
  return {
    LD_LIBRARY_PATH: [
      ...runtimeDirectory === undefined ? [] : [join(runtimeDirectory, 'lib')],
      ...ANDROID_LIBRARY_DIRECTORIES,
      ...binaryDirectory === undefined ? [] : [binaryDirectory],
      existing,
    ].filter(Boolean).join(delimiter),
  }
}

/**
 * Build the Android profile out of the Linux one.
 *
 * Composition rather than a second implementation: process handling, file layout and the executable
 * suffix are identical, and only what the driver forces is overridden.
 * @param base - the Linux profile.
 * @param runtimeDirectory - unpacked runtime the caller configured, if any.
 * @returns the Android profile.
 */
export function androidProfile(base: PlatformProfile, runtimeDirectory?: string | undefined): PlatformProfile {
  return {
    ...base,
    id: 'android',
    // A binary compiled in the guest binds the guest's loader, which cannot see the driver.
    runtimeSource: 'external',
    probeEnvironment: () => androidLibraryPath(runtimeDirectory, process.env.LD_LIBRARY_PATH),
    // The probe has to run under Android's loader, so the runtime's own copy wins over anything the
    // guest image carries, and the system image is the fallback.
    vulkanTools: () => {
      // The system image is read-only and ships neither of these, so the runtime is the only place
      // they are actually found; the system paths stay as a fallback for an image that has them.
      const fromRuntime = (name: string): readonly string[] =>
        runtimeDirectory === undefined ? [] : [join(runtimeDirectory, 'bin', name)]
      return {
        vulkaninfo: [...fromRuntime('vulkaninfo'), '/system/bin/vulkaninfo']
          .find((candidate) => existsSync(candidate)),
        glslc: [...fromRuntime('glslc'), '/system/bin/glslc', '/vendor/bin/glslc']
          .find((candidate) => existsSync(candidate)),
      }
    },
    // A bionic binary resolves nothing without the Android system directories, and the runtime's own
    // libraries come first; the binary's directory covers a wrapper placed outside the runtime.
    libraryEnvironment: (binary) => androidLibraryPath(runtimeDirectory, process.env.LD_LIBRARY_PATH,
      dirname(binary)),
    // Adreno loses the device with the default ubatch and spends memory warming up.
    serverTuning: () => ({ ubatch: 128, warmup: false }),
    // A phone has little headroom for prompt tokens; the tail is dropped rather than provoking a
    // device loss in the middle of a dictation.
    hotwordLimit: (terms) => terms.slice(0, 32),
  }
}
