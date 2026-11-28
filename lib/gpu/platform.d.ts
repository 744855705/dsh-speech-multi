import type { GpuBackend } from './backend.ts';
/** One running process whose command line names a runtime this plugin starts. */
export interface ProcessEntry {
    /** Operating-system process id. */
    readonly pid: number;
    /** Full command line, used to confirm the process is ours before stopping it. */
    readonly commandLine: string;
}
/** Everything the GPU path needs from the operating system. */
export interface PlatformProfile {
    /** Platform id, for logs and tests. */
    readonly id: 'linux' | 'darwin' | 'win32';
    /** Suffix an executable carries here. */
    readonly executableSuffix: string;
    /** Smallest file that can plausibly be a finished runtime. */
    readonly minimumBinaryBytes: number;
    /** Directory holding the ROCm tools, when this platform has them. */
    rocmBin(): string | undefined;
    /** Directory holding the CUDA tools, when this platform has them. */
    cudaBin(): string | undefined;
    /** Vulkan tools a source build needs. */
    vulkanTools(): {
        readonly glslc?: string | undefined;
        readonly vulkaninfo?: string | undefined;
    };
    /**
     * Environment entries that let a locally built runtime find its own libraries.
     * @param binary - the runtime executable.
     */
    libraryEnvironment(binary: string): Record<string, string>;
    /**
     * Extra configure arguments for a backend build.
     * @param backend - backend being compiled.
     * @param amdTargets - GPU architectures to compile for, when the platform needs them named.
     */
    configureArguments(backend: GpuBackend, amdTargets?: string | undefined): readonly string[];
    /** Extra build arguments, such as the configuration a multi-config generator needs. */
    buildArguments(): readonly string[];
    /**
     * Command line of one process.
     * @param pid - process id.
     * @returns the command line, or undefined when the process is gone.
     */
    commandLine(pid: number): string | undefined;
    /**
     * Processes whose executable matches a name.
     * @param executable - file name without a directory.
     */
    processes(executable: string): readonly ProcessEntry[];
    /**
     * Stop a process and its children.
     * @param pid - process id.
     * @returns true when it is gone.
     */
    terminateTree(pid: number, graceMs?: number): Promise<boolean>;
}
/**
 * Run a command and return its standard output.
 * @param command - executable.
 * @param argv - arguments.
 * @returns standard output, or undefined when the command is missing or fails.
 */
export declare function probe(command: string, argv: readonly string[]): string | undefined;
/**
 * Look a command up the way the shell would.
 *
 * A POSIX host resolves the bare name through PATH, but Windows needs the executable suffix tried
 * explicitly, and `PATHEXT` is what says which ones count.
 * @param command - command name without an extension.
 * @param environment - environment to search; defaults to the process's own.
 * @returns an absolute path, or undefined when nothing matches.
 */
export declare function which(command: string, environment?: NodeJS.ProcessEnv, platform?: NodeJS.Platform): string | undefined;
/** How to find one external tool. */
export interface ToolSearch {
    /** File name without an extension. */
    readonly command: string;
    /** Environment variables holding the install root, with the subdirectory the binary lives in. */
    readonly roots?: readonly {
        readonly variable: string;
        readonly subdirectory: string;
    }[];
    /** Roots whose children are versioned installs, newest first; for vendors that install side by side. */
    readonly versionedRoots?: readonly {
        readonly path: string;
        readonly subdirectory: string;
    }[];
    /** Conventional bin directories, tried last. */
    readonly conventional?: readonly string[];
}
/**
 * Names a command can have on a platform.
 * @param command - file name without an extension.
 * @param environment - environment supplying PATHEXT on Windows.
 * @param platform - host platform.
 * @returns candidate file names, most likely first.
 */
export declare function executableNames(command: string, environment?: NodeJS.ProcessEnv, platform?: NodeJS.Platform): string[];
/**
 * Locate an external tool wherever the platform hides it.
 *
 * No platform owns a fixed path for these: a distribution installs the GPU tools into its own tree,
 * a vendor tarball goes wherever it was unpacked, Windows puts them behind a versioned directory
 * that changes with every driver release, and a package manager on a phone puts them somewhere else
 * again. So the search is ordered by how much the environment is expected to know: the variables a
 * toolchain sets, then the search path every shell shares, then the handful of places a conventional
 * installer uses.
 * @param search - what to look for and where it might be.
 * @param environment - environment to consult.
 * @param platform - host platform.
 * @returns an absolute path, or undefined when the tool is not installed.
 */
export declare function locateTool(search: ToolSearch, environment?: NodeJS.ProcessEnv, platform?: NodeJS.Platform): string | undefined;
/** Conventional locations per platform, tried only after the environment and PATH say nothing. */
export interface ConventionalLocations {
    /** ROCm bin directories. */
    readonly rocm: readonly string[];
    /** CUDA bin directories. */
    readonly cuda: readonly string[];
    /** Vulkan tool directories. */
    readonly vulkan: readonly string[];
    /** Versioned ROCm roots, newest install first. */
    readonly rocmVersioned: readonly string[];
}
/**
 * Find the directory holding the ROCm tools.
 *
 * The Windows package has no SMI, only `hipInfo`, and the sink lives wherever the tarball was
 * unpacked, so the environment says where to look before PATH is consulted.
 * @param environment - environment to search.
 * @param platform - host platform.
 * @returns the bin directory, or undefined.
 */
export declare function rocmBin(environment?: NodeJS.ProcessEnv, platform?: NodeJS.Platform, conventional?: ConventionalLocations): string | undefined;
/**
 * Find the CUDA toolkit's binary directory.
 * @param environment - environment to search.
 * @param platform - host platform.
 * @returns the bin directory, or undefined.
 */
export declare function cudaBin(environment?: NodeJS.ProcessEnv, platform?: NodeJS.Platform, conventional?: ConventionalLocations): string | undefined;
/**
 * Locate the Vulkan tools a source build needs.
 * @param environment - environment to search.
 * @param platform - host platform.
 * @returns absolute paths, each undefined when missing.
 */
export declare function vulkanTools(environment?: NodeJS.ProcessEnv, platform?: NodeJS.Platform, conventional?: ConventionalLocations): {
    glslc?: string | undefined;
    vulkaninfo?: string | undefined;
};
/**
 * Conventional tool locations for one platform.
 *
 * Small on purpose: everything here is a last resort after the environment and PATH, because a
 * fixed path is exactly what breaks when a distribution or a vendor moves things.
 * @param platform - host platform.
 * @returns the tables to search.
 */
export declare function conventionalFor(platform?: NodeJS.Platform): ConventionalLocations;
/**
 * List processes by executable name, using the tool the platform provides.
 * @param name - executable file name.
 * @returns matching processes.
 */
export declare function listProcesses(name: string): readonly ProcessEntry[];
/**
 * Stop a process, politely first and forcefully if it will not go.
 * @param pid - process id.
 * @param graceMs - how long to wait before forcing.
 * @returns true when it is gone.
 */
export declare function terminateTree(pid: number, graceMs?: number): Promise<boolean>;
/**
 * The profile for a platform.
 * @param platform - host platform, injectable for tests.
 * @returns the matching profile.
 */
export declare function currentPlatform(platform?: NodeJS.Platform): PlatformProfile;
