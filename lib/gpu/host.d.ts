import type { Config } from '../config.ts';
import { type PlatformProfile } from './platform.ts';
/**
 * The profile for the host this process is running on.
 * @param config - configuration, which may point at an unpacked runtime.
 * @param platform - host platform as Node reports it.
 * @returns the profile to use.
 */
export declare function hostProfile(config?: Pick<Config, 'gpuRuntimeDir'> | undefined, platform?: NodeJS.Platform): PlatformProfile;
