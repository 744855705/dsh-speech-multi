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
export function hostProfile(config?: Pick<Config, 'gpuRuntimeDir' | 'gpuToolchainRoot'> | undefined,
  platform: NodeJS.Platform = process.platform): PlatformProfile {
  const base = currentPlatform(platform)
  if (base.id === 'linux' && isAndroidHost()) {
    // The Android profile supplies its own spawn environment; wrapping it in the Linux one would drop
    // the system directories the bionic loader needs and leave libc itself unresolved.
    return androidProfile(base, config)
  }
  if (config?.gpuRuntimeDir === undefined) return base
  // A supplied runtime needs its libraries on the search path everywhere, not only on a phone.
  return { ...base, libraryEnvironment: (binary) => libraryEnvironmentFor(base, binary, config) }
}

/**
 * The runtime directory the App hands over, when it does.
 *
 * Outside Android nothing sets this variable, and honouring it there would let an environment
 * variable redirect a desktop install at a runtime the user never configured.
 * @param environment - process environment.
 * @param android - whether the host is Android.
 * @returns the directory, or undefined.
 */
export function runtimeDirectoryFromEnvironment(environment: NodeJS.ProcessEnv = process.env,
  android: boolean = isAndroidHost()): string | undefined {
  if (!android) return undefined
  const supplied = environment.DSH_GPU_RUNTIME
  return supplied !== undefined && supplied.length > 0 ? supplied : undefined
}

/**
 * Fold a runtime supplied by the environment into the configuration.
 *
 * Done once at entry so that detection, the build, the providers and the runtime lookup all read the
 * same value; setting it only where the probe happens would find the GPU and then fail to start it.
 * @param config - configuration as given.
 * @param environment - process environment.
 * @returns configuration that names a runtime directory when one was supplied.
 */
export function withSuppliedRuntime(config: Config, environment: NodeJS.ProcessEnv = process.env): Config {
  if (config.gpuRuntimeDir !== undefined) return config
  const supplied = runtimeDirectoryFromEnvironment(environment)
  return supplied === undefined ? config : { ...config, gpuRuntimeDir: supplied }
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

