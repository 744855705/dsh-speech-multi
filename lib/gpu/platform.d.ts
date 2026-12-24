import { type GpuBackend } from './backend.ts';
/** One running process whose command line names a runtime this plugin starts. */
export interface ProcessEntry {
    /** Operating-system process id. */
    readonly pid: number;
    /** Full command line, used to confirm the process is ours before stopping it. */
    readonly commandLine: string;
}
/** What a configure step needs to know about the machine. */
export interface ConfigureContext {
    /** Backend being compiled. */
    readonly backend: GpuBackend;
    /** GPU architectures to compile for, when the platform wants them named. */
    readonly amdTargets?: string | undefined;
    /** The HIP compiler, when this machine has one. */
    readonly hipcc?: string | undefined;
    /** Compute capability of the selected NVIDIA card, when it could be read. */
    readonly cudaArchitecture?: string | undefined;
    /** Whether the vendor compiler environment was imported. */
    readonly msvc: boolean;
}
/** Arguments the resident server takes beyond the ones every platform gets. */
export interface ServerTuning {
    /** Micro-batch size, when the default loses the device. */
    readonly ubatch?: number | undefined;
    /** Whether the runtime should run its own warm-up pass. */
    readonly warmup?: boolean | undefined;
    /**
     * Whether the audio tower may be placed on the GPU.
     *
     * False keeps it on the processor, which is where it is budgeted to run; a driver that faults
     * while loading it onto the device is what makes the distinction matter.
     */
    readonly mmprojOffload?: boolean | undefined;
    /**
     * Parallel slots in the server's KV pool.
     *
     * Absent leaves llama.cpp's own default in place, which is four: that default is sized for a
     * shared endpoint with several concurrent clients, and it also switches the KV cache to its
     * unified mode. This plugin serves one dictation at a time, so each platform names the count it
     * actually wants instead of inheriting a server default.
     */
    readonly parallel?: number | undefined;
}
/** A compiler that targets a different runtime than the one running the build. */
export interface CrossToolchain {
    /** C compiler wrapper, which knows how to start the real one. */
    readonly cc: string;
    /** C++ compiler wrapper. */
    readonly cxx: string;
    /** CMake file naming the compilers and the search roots. */
    readonly toolchainFile: string;
    /** Prefix the toolchain was built for. */
    readonly root: string;
}
/** Everything the GPU path needs from the operating system. */
export interface PlatformProfile {
    /** Platform id, for logs and tests. */
    readonly id: 'linux' | 'darwin' | 'win32' | 'android';
    /**
     * Whether a runtime is compiled here or supplied ready-made.
     *
     * Where the driver is only reachable through a loader the build host cannot use, compiling
     * produces a binary that never sees the GPU, so the runtime has to come from outside.
     */
    readonly runtimeSource: 'build' | 'external';
    /**
     * Which runtime wins when both a supplied one and a build are available.
     *
     * Every desktop platform prefers what the user supplied, because that is a deliberate choice. A
     * host that must cross-compile is the reverse: the supplied runtime is the fallback, and the build
     * is what the platform exists for.
     */
    readonly runtimePreference: 'supplied-first' | 'build-first';
    /**
     * The cross-compiler a host cannot build with its own compiler needs.
     *
     * Undefined everywhere a native build works. Where it is defined the build also becomes a cross
     * build, with the toolchain file the returned record names.
     * @param scratchDirectory - directory the build owns for generated files.
     */
    toolchain(scratchDirectory: string): Promise<CrossToolchain | undefined>;
    /**
     * Finish the runtime once it is built.
     *
     * A cross build targets a system whose libraries live outside the tree, so a few of them have to
     * be pointed at before the binary can start. Everywhere else this does nothing.
     * @param directory - the directory holding the built executables.
     * @returns what was placed there.
     */
    afterBuild(directory: string): Promise<readonly string[]>;
    /**
     * Extra environment for probe commands.
     *
     * A probe on a platform whose loader differs from the host's needs to be told where the driver
     * libraries are; everywhere else this is empty.
     * @param runtimeDirectory - unpacked runtime, when one is configured.
     */
    probeEnvironment(runtimeDirectory?: string | undefined): Record<string, string>;
    /**
     * Extra arguments for the resident server.
     *
     * Only platforms with a known driver quirk set these; an empty object adds nothing.
     */
    serverTuning(): ServerTuning;
    /**
     * Terms to actually send to a model.
     *
     * A long list costs prompt tokens the device may not have; platforms where that matters trim it,
     * and everywhere else the list passes through unchanged.
     * @param terms - merged hotword list.
     */
    hotwordLimit(terms: readonly string[]): readonly string[];
    /** Suffix an executable carries here. */
    readonly executableSuffix: string;
    /**
     * Whether a file is a runnable image for this platform.
     *
     * Judged by the format, not the size: llama.cpp's launcher on Windows is a thin executable of a
     * few kilobytes and the engine lives in a DLL beside it, so a size floor rejects a perfectly good
     * build. A truncated or half-written file fails the format check instead.
     * @param path - candidate file.
     */
    isRunnableImage(path: string): Promise<boolean>;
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
     * Device memory of the Vulkan adapter, when the summary does not state it.
     *
     * Vulkan's own summary never reports memory, so each platform has its own cheapest source: the
     * kernel on Linux, the detailed report everywhere else.
     * @returns bytes, or zero when nothing could be read.
     */
    vulkanMemory(): number;
    /**
     * CMake arguments that select a generator capable of compiling GPU code.
     *
     * The Visual Studio generator hands every `.cu` file to `cl.exe` regardless of the language the
     * project declares, so a HIP build there fails with a hundred compiler errors instead of compiling
     * with `hipcc`. The generators that implement CMake's HIP language are the single-configuration
     * ones, so one of those is required.
     * @returns generator arguments, or undefined when the platform has no usable one.
     */
    generatorArguments(buildEnvironment?: Record<string, string> | undefined): readonly string[] | undefined;
    /**
     * Environment a build needs, when the host process is not enough.
     *
     * Single-configuration generators on Windows need the compiler on PATH and the SDK variables set,
     * which a process started from the desktop does not have.
     * @returns entries to merge into the build environment, or undefined when nothing extra is needed.
     */
    buildEnvironment(): Record<string, string> | undefined;
    /**
     * Extra configure arguments for a backend build.
     * @param context - what the build is for and what the machine offers.
     */
    configureArguments(context: ConfigureContext): readonly string[];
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
export declare function probe(command: string, argv: readonly string[], options?: {
    readonly windowsVerbatimArguments?: boolean;
    readonly env?: Record<string, string>;
}): string | undefined;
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
 * Read the command line of any live process by PID, regardless of executable name.
 * @param pid - process id.
 * @param platform - host platform.
 * @returns the command line, or undefined when the process is gone or unreadable.
 */
export declare function processCommandLine(pid: number, platform?: NodeJS.Platform): string | undefined;
/**
 * Stop a process, politely first and forcefully if it will not go.
 * @param pid - process id.
 * @param graceMs - how long to wait before forcing.
 * @returns true when it is gone.
 */
export declare function terminateTree(pid: number, graceMs?: number): Promise<boolean>;
/**
 * Import the MSVC environment, if this machine has Visual Studio.
 *
 * A process started from the desktop has neither `cl.exe` on its path nor the SDK variables set, and
 * the single-configuration generators need both. `vswhere` locates the installation and `VsDevCmd`
 * prints the environment it would have set.
 * @param environment - environment to search for `vswhere`.
 * @returns the variables to merge, or undefined when Visual Studio is absent.
 */
export declare function windowsBuildEnvironment(environment?: NodeJS.ProcessEnv): Record<string, string> | undefined;
/**
 * Largest device-local heap a full `vulkaninfo` run reports.
 *
 * The summary says nothing about memory, and Windows has no sysfs to fall back on, so the detailed
 * report is the only source left: each heap prints its size, and the device-local one is the card's
 * own memory rather than host-visible staging memory.
 * @param stdout - output of `vulkaninfo` without `--summary`.
 * @returns bytes, or undefined when no heap was found.
 */
export declare function parseVulkanHeaps(stdout: string): number | undefined;
/**
 * Device memory from the detailed Vulkan report.
 *
 * The summary only describes adapters, so the sizes are read from a full run; `vulkaninfo` prints one
 * block per memory heap and marks the device-local one.
 * @returns bytes, or zero when the report cannot be read.
 */
export declare function vulkanHeapBytes(tool?: string | undefined, environment?: Record<string, string>): number;
/**
 * Read the integer-dot-product feature of the Vulkan device.
 *
 * Without it a quantised model produces garbage rather than an error, so the models that need it are
 * marked unusable instead of failing mid-recognition. Absent from the report means unknown, which is
 * treated as supported: only a definite `false` restricts the catalogue.
 * @param tool - vulkaninfo executable.
 * @param environment - environment the probe needs.
 * @returns false when the device definitely lacks the feature, true or undefined otherwise.
 */
export declare function vulkanIntegerDotProduct(tool?: string | undefined, environment?: Record<string, string>): boolean | undefined;
/**
 * Whether a file is a Windows executable or DLL.
 *
 * The launcher this plugin runs is a few kilobytes because the engine sits in a DLL beside it, so
 * the check is the format: `MZ` at the start, and the PE signature where that header points.
 * @param path - candidate file.
 * @returns true when the file is a valid portable executable.
 */
export declare function hasPortableExecutable(path: string): Promise<boolean>;
/**
 * Compare two version-like directory names numerically.
 * @param left - first name.
 * @param right - second name.
 * @returns negative, zero or positive, as a sort comparator expects.
 */
export declare function compareVersions(left: string, right: string): number;
/**
 * The profile for a platform.
 * @param platform - host platform, injectable for tests.
 * @returns the matching profile.
 */
export declare function currentPlatform(platform?: NodeJS.Platform): PlatformProfile;
/** Linux: the sinks the plugin was first written against. */
export declare const LINUX: PlatformProfile;
