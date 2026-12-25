import type { Config } from '../config.ts';
import { type AssetManifest } from '../runtime/assets.ts';
import type { DownloadProgress } from '../runtime/download.ts';
import { type GpuBackend } from './backend.ts';
import { type PlatformProfile } from './platform.ts';
/** Pinned runtime source, published beside the models. */
export declare const LLAMA_SOURCE_ARCHIVE = "llama.cpp-1.2.0.zip";
/**
 * Version of the pinned runtime, taken from the archive name.
 *
 * It keys the source tree, the build directory and the shared-build lock, so publishing a newer
 * archive in a later plugin release rebuilds instead of silently reusing the binary built from the
 * previous one.
 * @returns the version found in {@link LLAMA_SOURCE_ARCHIVE}.
 */
export declare function llamaVersion(): string;
/**
 * Directory holding the extracted source for one version.
 * @param config - plugin configuration.
 * @returns the absolute path.
 */
export declare function sourceDirectory(config: Config): string;
/** CMake flags per backend. */
/** Every backend a runtime can be built for. */
export declare const GPU_BACKENDS: readonly GpuBackend[];
/**
 * CMake flags that select one backend.
 * @param backend - backend to build.
 * @returns the flags, or an empty list for a backend that needs none.
 */
export declare function backendFlags(backend: GpuBackend): readonly string[];
/** Inputs for resolving the runtime binary. */
export interface BuildInput {
    readonly config: Config;
    readonly manifest: AssetManifest;
    readonly backend: GpuBackend;
    /**
     * Name of the device the user selected.
     *
     * A HIP build compiles one kernel set per architecture it is told about, and asking for every
     * architecture the toolkit knows doubles the build for cards the machine does not have.
     */
    readonly deviceName?: string | undefined;
    readonly signal: AbortSignal;
    /** Reports a human-readable step, so the settings page can show what is happening. */
    readonly onStep?: ((step: string) => void) | undefined;
    /** Reports download bytes while fetching the runtime archive. */
    readonly onDownload?: ((progress: DownloadProgress) => void) | undefined;
    /** Reports something the user should know about but which did not stop the build. */
    readonly onNotice?: ((message: string) => void) | undefined;
}
/**
 * Where the resident runtime lives for one backend.
 *
 * This is the server, not the batch CLI: the providers keep the weights loaded, and pointing them
 * at the CLI is what silently disabled residency for a whole round of testing.
 * @param config - plugin configuration.
 * @param backend - backend it was compiled for.
 * @returns the absolute path to `llama-server`.
 */
/** Names of the two runtimes a build produces. */
export type RuntimeKind = 'server' | 'batch';
/**
 * Every path a runtime may have been written to.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @param kind - which runtime.
 * @returns candidate absolute paths, most likely first.
 */
export declare function runtimePaths(config: Config, backend: GpuBackend, kind: RuntimeKind): string[];
/**
 * First candidate that exists, without touching the file system twice.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @param kind - which runtime.
 * @returns the path, or undefined when none of the layouts has it.
 */
export declare function findRuntimeSync(config: Config, backend: GpuBackend, kind: RuntimeKind): string | undefined;
/**
 * Resolve and remember where a runtime ended up.
 *
 * Repeats the search after a successful build, because the directory a generator chose is only known
 * once it has run.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @param kind - which runtime.
 * @returns the path, or undefined when it is not built.
 */
/**
 * Resolve a runtime from this build only, ignoring anything supplied.
 *
 * The distinction matters on a host that cross-compiles: there, a supplied runtime is a fallback,
 * and asking the preference-ordered resolver whether the build is done would answer yes whenever the
 * fallback exists and skip the build entirely.
 * @param config - plugin configuration.
 * @param backend - backend it serves.
 * @param kind - which runtime.
 * @returns the built binary, or undefined when the build has not produced one.
 */
export declare function resolveBuiltRuntime(config: Config, backend: GpuBackend, kind: RuntimeKind): Promise<string | undefined>;
export declare function resolveRuntime(config: Config, backend: GpuBackend, kind: RuntimeKind): Promise<string | undefined>;
/**
 * Everything a runtime may be, in the order it should be tried.
 *
 * An explicitly configured binary wins: on a machine that cannot build one, that is the only path
 * that works, and the batch fallback used to ignore it and hand an empty string to a spawn.
 * @param config - plugin configuration.
 * @param backend - backend it serves.
 * @param kind - which runtime.
 * @returns candidate paths, most specific first.
 */
export declare function runtimeCandidates(config: Config, backend: GpuBackend, kind: RuntimeKind): string[];
/**
 * The path the build is expected to produce.
 * @param config - plugin configuration.
 * @param backend - backend it was built for.
 * @returns the preferred path, whether or not it exists.
 */
export declare function builtBinary(config: Config, backend: GpuBackend): string;
/**
 * Where the batch runtime lives, used when the resident server cannot start.
 * @param config - plugin configuration.
 * @param backend - backend it was compiled for.
 * @returns the absolute path to `llama-mtmd-cli`.
 */
export declare function batchBinary(config: Config, backend: GpuBackend): string;
/**
 * Where one version and backend are compiled.
 * @param config - plugin configuration.
 * @param backend - backend the build targets.
 * @returns the absolute path to the CMake binary directory.
 */
export declare function buildDirectory(config: Config, backend: GpuBackend): string;
/**
 * Whether a path is executable.
 * @param path - absolute path.
 * @returns true when the file exists and carries the execute bit.
 */
export declare function isUsableBinary(path: string, platform: PlatformProfile): Promise<boolean>;
/**
 * Read the generator a build directory was configured with.
 * @param build - CMake binary directory.
 * @returns the generator name, or undefined when there is no cache.
 */
export declare function cachedGenerator(build: string): string | undefined;
/**
 * Drop a build directory that was configured with a different generator.
 *
 * CMake refuses to reuse one, and the object files are worth nothing anyway: the directory is keyed
 * by version and backend, so a machine that once configured with one generator could otherwise never
 * build that backend again without the user finding and deleting the directory by hand.
 * @param build - CMake binary directory.
 * @param generator - arguments that select the generator now in use.
 * @returns true when an incompatible directory was removed.
 */
export declare function forgetIncompatibleCache(build: string, generator: readonly string[] | undefined): Promise<boolean>;
/**
 * Whether this machine can compile Metal shaders.
 *
 * The compiler comes with Xcode rather than with the command line tools, so a machine can look
 * ready — `xcrun` exists — and still be unable to build the backend.
 * @returns true when `xcrun` can find the Metal front end.
 */
export declare function hasMetalCompiler(): boolean;
/**
 * Subscribe to runtime availability.
 *
 * The runtime is shared, so the provider that happened to prepare first builds it for every model.
 * Without this, the other providers keep the "unprepared" state they published at activation until
 * the user prepares each of them in turn.
 * @param listener - called after a successful build or when an existing binary is found.
 * @returns its disposer.
 */
export declare function onRuntimeAvailable(listener: () => void): () => void;
/**
 * Announce that a runtime is usable.
 *
 * Called from the build path: the first provider to prepare pays for the compile, and every other
 * provider needs to re-check the disk once that finishes.
 */
export declare function notifyRuntimeAvailable(): void;
/**
 * Join an in-flight build instead of starting a second one.
 *
 * Several GPU providers share one binary, and preparing two models at once must not extract the
 * source twice or run two compilers over the same build directory. Cancellation is counted rather
 * than forwarded: a provider that gives up stops waiting, and the build itself is only stopped once
 * nobody is waiting for it, so cancelling one preparation cannot destroy another's work.
 * @param key - data root and backend identifying the binary.
 * @param factory - starts the build; receives the signal that governs its lifetime.
 * @param signal - the caller's cancellation.
 * @returns the binary path.
 */
export declare function sharedBuild(key: string, factory: (signal: AbortSignal) => Promise<string>, signal?: AbortSignal | undefined): Promise<string>;
/**
 * Resolve the runtime binary, compiling it when needed.
 * @param input - configuration, manifest, backend and cancellation.
 * @returns the absolute path to `llama-mtmd-cli`.
 * @throws when the source is missing, the toolchain rejects the build, or cancellation fired.
 */
export declare function ensureLlamaBinary(input: BuildInput): Promise<string>;
/**
 * Remove builds and sources left over from a previous version.
 *
 * Each version owns its own directories, so a bump would otherwise leave the previous compiler
 * output on disk forever. Deletion happens only after the new binary is proven usable, so a failed
 * upgrade still has the old tree to fall back on.
 * @param config - plugin configuration.
 * @returns the entries removed.
 */
export declare function discardOtherVersions(config: Config): Promise<string[]>;
/**
 * Move the unpacked source tree to the directory the build expects.
 *
 * The archive wraps its contents in one directory whose name carries the version, and a plain rename
 * is not safe here: if the destination already exists the rename degrades into copying the source
 * *inside* it, which leaves no CMakeLists.txt at the top and turns a recoverable install into a
 * confusing build error. So the directory that actually holds CMakeLists.txt is found first, its
 * contents are copied to the destination, and the unpacked tree is removed.
 * @param root - directory the archive was expanded into.
 * @param source - destination the build will use.
 * @throws when no directory in the archive contains CMakeLists.txt.
 */
export declare function adoptSource(root: string, source: string): Promise<void>;
