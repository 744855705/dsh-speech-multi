import type { Config } from '../config.ts';
import { type PlatformProfile } from './platform.ts';
/**
 * The profile for the host this process is running on.
 * @param config - configuration, which may point at an unpacked runtime.
 * @param platform - host platform as Node reports it.
 * @returns the profile to use.
 */
export declare function hostProfile(config?: Pick<Config, 'gpuRuntimeDir' | 'gpuToolchainRoot'> | undefined, platform?: NodeJS.Platform): PlatformProfile;
/**
 * The runtime directory the App hands over, when it does.
 *
 * Outside Android nothing sets this variable, and honouring it there would let an environment
 * variable redirect a desktop install at a runtime the user never configured.
 * @param environment - process environment.
 * @param android - whether the host is Android.
 * @returns the directory, or undefined.
 */
export declare function runtimeDirectoryFromEnvironment(environment?: NodeJS.ProcessEnv, android?: boolean): string | undefined;
/**
 * Fold a runtime supplied by the environment into the configuration.
 *
 * Done once at entry so that detection, the build, the providers and the runtime lookup all read the
 * same value; setting it only where the probe happens would find the GPU and then fail to start it.
 * @param config - configuration as given.
 * @param environment - process environment.
 * @returns configuration that names a runtime directory when one was supplied.
 */
export declare function withSuppliedRuntime(config: Config, environment?: NodeJS.ProcessEnv): Config;
