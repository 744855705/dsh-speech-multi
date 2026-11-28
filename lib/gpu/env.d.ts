/**
 * Library search path for one runtime executable.
 *
 * The binary is built locally and therefore unsigned, so macOS does not strip `DYLD_*` from its
 * environment the way it does for system-installed executables.
 * @param binary - the runtime executable.
 * @returns the environment entries to merge into the child process.
 */
export declare function libraryEnvironment(binary: string): Record<string, string>;
