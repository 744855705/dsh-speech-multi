import type { Config } from '../config.ts';
import { type AssetManifest } from '../runtime/assets.ts';
import type { DownloadProgress } from '../runtime/download.ts';
import { type GpuBackend } from '../gpu/backend.ts';
import { type PlatformProfile } from '../gpu/platform.ts';
/** CrispASR release this plugin's runtime build is pinned to. */
export declare const CRISPASR_VERSION = "0.8.60";
/** One pinned source archive and where its single root directory is unpacked. */
export interface MimoSourceArchive {
    /** Stable cache name below `<dataRoot>/.cache`. */
    readonly name: string;
    /** Directory below the CrispASR source root; empty for the main source tree. */
    readonly path: string;
}
/**
 * Release archives for CrispASR v0.8.60 and the two exact submodules that release pins.
 *
 * The manifest pins the bytes the build expects; the source directory itself stays unmodified.
 */
export declare const MIMO_SOURCE_ARCHIVES: readonly MimoSourceArchive[];
/** Backends CrispASR can be compiled for by this plugin. */
export declare function supportsCrispSourceBuild(backend: GpuBackend): boolean;
/** Name of the Node launcher written below the CrispASR work directory on Windows HIP builds. */
export declare const HIPCC_QUOTE_LAUNCHER_FILE = "hipcc-quotes.cjs";
/**
 * Source of the Windows HIP compiler launcher.
 *
 * CMake writes a quoted compile definition as `-DNAME=\"value\"`. Windows argument parsing gives
 * hipcc one argument carrying the quotes, but hipcc drops them again when it composes the clang
 * command line: the macro then expands to bare tokens (a version looks like a floating constant, a
 * quant list looks like identifiers). hipcc passes an argument whose quotes are already escaped
 * through to clang, so escape them once more before handing the command over.
 */
export declare const HIPCC_QUOTE_LAUNCHER_SOURCE: string;
/**
 * The CMake compiler-launcher list that re-escapes quoted -D definitions for Windows hipcc.
 * @param platform - host platform id.
 * @param backend - GPU backend being built.
 * @param node - executable that runs the launcher (the current Node runtime).
 * @param work - CrispASR work directory holding the launcher file.
 * @returns the launcher list, or undefined when the toolchain does not need it.
 */
export declare function windowsHipQuoteLauncher(platform: NodeJS.Platform, backend: GpuBackend, node: string, work: string): string | undefined;
/** CMake include written on Windows HIP builds that supplies clang's compiler-rt builtins. */
export declare const HIPCC_BUILTINS_CMAKE_FILE = "hipcc-builtins.cmake";
/**
 * The compiler-rt builtins archive behind the Windows hipcc toolchain.
 *
 * hipcc links Windows binaries with -nostdlib, so clang's builtins are not pulled in implicitly.
 * CrispASR's host code calls __builtin_cpu_supports, which needs __cpu_model from that archive;
 * without it the DLLs fail to link with an undefined symbol.
 * @param platform - host platform whose ROCm toolchain is queried.
 * @returns the archive path, or undefined when the toolchain does not expose one.
 */
export declare function windowsHipCompilerBuiltins(platform: PlatformProfile): string | undefined;
/**
 * CMake include that appends the clang builtins archive to the C++ standard libraries.
 *
 * It is included through CMAKE_PROJECT_INCLUDE and has to append rather than assign:
 * CMAKE_CXX_STANDARD_LIBRARIES already holds the Windows system libraries CMake selected,
 * and replacing it would leave every DLL unable to resolve kernel32 or advapi32.
 * @param archive - absolute path to clang_rt.builtins-x86_64.lib.
 * @returns CMake source to write and pass to CMAKE_PROJECT_INCLUDE.
 */
export declare function windowsHipBuiltinsInclude(archive: string): string;
/** Working root for source and compiler output, outside the installed runtime directory. */
export declare function mimoWorkDirectory(config: Config): string;
/** Directory holding the unpacked pinned source for this CrispASR release. */
export declare function mimoSourceDirectory(config: Config): string;
/** CMake build directory for one backend. */
export declare function mimoBuildDirectory(config: Config, backend: GpuBackend): string;
/** Default runtime directory managed by the plugin when no explicit mimoBinary is configured. */
export declare function mimoRuntimeDirectory(config: Config): string;
/** Options for one local CrispASR build. */
export interface CrispBuildInput {
    readonly config: Config;
    readonly backend: GpuBackend;
    readonly deviceName?: string | undefined;
    readonly signal: AbortSignal;
    /** Release manifest holding the pinned source archives. */
    readonly manifest?: AssetManifest | undefined;
    /** Coarse phase changes, for preparation state. */
    readonly onStep?: ((step: 'download' | 'extract' | 'compile' | 'done') => void) | undefined;
    /** Per-archive byte progress while the source archives are fetched. */
    readonly onDownload?: ((archive: MimoSourceArchive, progress: DownloadProgress) => void) | undefined;
    /** Notice while another process is preparing the shared CrispASR source/runtime. */
    readonly onNotice?: ((message: string) => void) | undefined;
}
/**
 * Return the configured binary or make sure the default runtime has been built from source.
 * @param input - configuration, selected GPU backend and cancellation.
 * @returns absolute path to the CrispASR executable.
 */
export declare function ensureCrispBinary(input: CrispBuildInput): Promise<string>;
