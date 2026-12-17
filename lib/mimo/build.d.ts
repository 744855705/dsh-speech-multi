import type { Config } from '../config.ts';
import { type AssetManifest } from '../runtime/assets.ts';
import type { DownloadProgress } from '../runtime/download.ts';
import { type GpuBackend } from '../gpu/backend.ts';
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
