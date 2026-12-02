import type { Config } from '../../config.ts';
import type { CrossToolchain, PlatformProfile } from '../platform.ts';
/** Loader every bionic executable names as its interpreter. */
export declare const ANDROID_LOADER = "/system/bin/linker64";
/** Directories the Android loader searches for the driver and its dependencies. */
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
 * Library path that reaches the Android driver.
 * @param runtimeDirectory - unpacked runtime, when one is configured.
 * @param existing - library path already in force.
 * @param binaryDirectory - directory holding the executable being started.
 * @returns the entries to merge into a child environment.
 */
export declare function androidLibraryPath(runtimeDirectory: string | undefined, existing: string | undefined, binaryDirectory?: string | undefined): Record<string, string>;
/**
 * Read the interpreter an ELF executable names.
 *
 * The header layout is fixed by the format: the program header table offset sits at 0x20 and its
 * entry size and count at 0x36 and 0x38 for the 64-bit form. The entry of type 3 carries a file
 * offset and length for the interpreter path.
 * @param header - the first bytes of the file, at least 64 long.
 * @param read - reads a byte range of the file.
 * @returns the interpreter path, or undefined when the file is not a 64-bit ELF with one.
 */
export declare function elfInterpreter(header: Buffer, read: (offset: number, length: number) => Buffer | undefined): string | undefined;
/**
 * Where the bionic toolchain lives.
 *
 * An explicit setting wins, then the variable the App injects, and only then the path a Termux
 * install uses — which is a default, not a promise, and would go stale the moment the App installs
 * its toolchain somewhere else.
 * @param config - configuration that may name the root.
 * @param environment - process environment.
 * @returns the toolchain prefix.
 */
export declare function toolchainRootFor(config?: Pick<Config, 'gpuToolchainRoot'> | undefined, environment?: NodeJS.ProcessEnv): string;
/**
 * Write the compiler wrappers and the CMake toolchain file a bionic build needs.
 *
 * The wrappers exist because the bionic library path cannot be exported to the whole build: cmake
 * itself is a glibc program, and handing it Android's libc makes it fail to start. Only the compiler
 * sees the path, through a script the toolchain file points at.
 * @param scratchDirectory - directory the build owns, where the wrappers are written.
 * @param root - toolchain prefix, the directory clang was built for.
 * @returns the compiler paths and the toolchain file.
 */
export declare function prepareBionicToolchain(scratchDirectory: string, root: string): Promise<CrossToolchain>;
/**
 * The CMake toolchain file for a bionic build.
 *
 * `SUBPROCESS_SPAWN_VIA_FORK` is not optional: bionic below API 28 has no
 * `posix_spawn_file_actions_addchdir_np`, and the subprocess code will not compile without it.
 * @param root - toolchain prefix.
 * @param cc - C compiler wrapper.
 * @param cxx - C++ compiler wrapper.
 * @returns the file body.
 */
export declare function bionicToolchainFile(root: string, cc: string, cxx: string): string;
/**
 * Place the two libraries a finished OpenCL runtime cannot find on its own.
 *
 * The vendor driver is a system file the runtime links but must not copy, and it in turn needs the
 * system `libc++.so` — whose soname differs from the `libc++_shared.so` the toolchain ships, so a
 * missing link surfaces as a symbol lookup failure rather than a missing file.
 * @param directory - the runtime's `bin` directory.
 * @param exists - file existence check, injected for tests.
 * @returns the links that were made.
 */
export declare function linkAndroidLibraries(directory: string, toolchainRoot?: string, exists?: (path: string) => boolean): Promise<string[]>;
/**
 * Whether an executable names the Android loader as its interpreter.
 *
 * The ELF magic alone cannot tell a bionic binary from a glibc one, and the difference is not
 * cosmetic: a glibc build in the guest starts fine and then fails the moment it touches the GPU,
 * because its loader has no access to `/vendor`. Checking the interpreter rejects it at the point
 * the build claims success instead.
 * @param path - candidate executable.
 * @returns true when the file is a 64-bit ELF naming {@link ANDROID_LOADER}.
 */
export declare function hasAndroidInterpreter(path: string): Promise<boolean>;
/**
 * Build the Android profile out of the Linux one.
 *
 * Composition rather than a second implementation: process handling, file layout and the executable
 * suffix are identical, and only what the driver forces is overridden.
 * @param base - the Linux profile.
 * @param config - configuration naming the runtime and the toolchain, when either is set.
 * @returns the Android profile.
 */
export declare function androidProfile(base: PlatformProfile, config?: Pick<Config, 'gpuRuntimeDir' | 'gpuToolchainRoot'> | undefined): PlatformProfile;
