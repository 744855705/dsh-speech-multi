/**
 * Which platform profile governs this host.
 *
 * The plugin process does not always run on the platform it looks like: on a phone it runs inside a
 * PRoot Ubuntu, where every answer from `process.platform` describes the guest rather than the
 * machine. Deciding in one place keeps that knowledge out of detection, building and serving, and
 * keeps each platform's behaviour independent of the others.
 */
import { join } from 'node:path'
import type { Config } from '../config.ts'
import { androidProfile, isAndroidHost } from './platform/android.ts'
import { currentPlatform, type PlatformProfile } from './platform.ts'

/**
 * The profile for the host this process is running on.
 * @param config - configuration, which may point at an unpacked runtime.
 * @param platform - host platform as Node reports it.
 * @returns the profile to use.
 */
export function hostProfile(config?: Pick<Config, 'gpuRuntimeDir'> | undefined,
  platform: NodeJS.Platform = process.platform): PlatformProfile {
  const base = currentPlatform(platform)
  if (base.id === 'linux' && isAndroidHost()) {
    return androidProfile({ ...base, libraryEnvironment: (binary) => libraryEnvironmentFor(base, binary, config) },
      config?.gpuRuntimeDir)
  }
  if (config?.gpuRuntimeDir === undefined) return base
  // A supplied runtime needs its libraries on the search path everywhere, not only on a phone.
  return { ...base, libraryEnvironment: (binary) => libraryEnvironmentFor(base, binary, config) }
}

/**
 * Library environment that includes a supplied runtime's own libraries.
 * @param base - platform profile.
 * @param binary - runtime executable.
 * @param config - configuration naming the runtime.
 * @returns the entries to merge into a child environment.
 */
function libraryEnvironmentFor(base: PlatformProfile, binary: string,
  config: Pick<Config, 'gpuRuntimeDir'> | undefined): Record<string, string> {
  const inherited = base.libraryEnvironment(binary)
  const runtime = config?.gpuRuntimeDir
  if (runtime === undefined) return inherited
  const key = Object.keys(inherited)[0]
  if (key === undefined) return inherited
  const separator = base.id === 'win32' ? ';' : ':'
  const directory = join(runtime, 'lib')
  return { [key]: [inherited[key], directory].filter(Boolean).join(separator) }
}

