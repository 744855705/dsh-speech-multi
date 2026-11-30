import type { PlatformProfile } from '../platform.ts';
/** Directories the Android loader searches for the Vulkan driver and its dependencies. */
export declare const ANDROID_LIBRARY_DIRECTORIES: readonly string[];
/**
 * Whether this host is Android.
 *
 * A PRoot Ubuntu reports linux, so the decision cannot come from `process.platform`; it comes from
 * the system image the App binds into the guest. Both markers are required, because either alone
 * appears on some misconfigured desktop.
 * @param exists - file existence check, injected for tests.
 * @returns true when the host is an Android system image.
 */
export declare function isAndroidHost(exists?: (path: string) => boolean): boolean;
/**
 * Library path that reaches the Android Vulkan driver.
 * @param runtimeDirectory - unpacked runtime, when one is configured.
 * @param existing - library path already in force.
 * @returns the entries to merge into a child environment.
 */
export declare function androidLibraryPath(runtimeDirectory: string | undefined, existing: string | undefined, binaryDirectory?: string | undefined): Record<string, string>;
/**
 * Build the Android profile out of the Linux one.
 *
 * Composition rather than a second implementation: process handling, file layout and the executable
 * suffix are identical, and only what the driver forces is overridden.
 * @param base - the Linux profile.
 * @param runtimeDirectory - unpacked runtime the caller configured, if any.
 * @returns the Android profile.
 */
export declare function androidProfile(base: PlatformProfile, runtimeDirectory?: string | undefined): PlatformProfile;
