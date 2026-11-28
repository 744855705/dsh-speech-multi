/**
 * Environment a freshly built runtime needs in order to start.
 *
 * A source build leaves its shared libraries beside the binary rather than in a system path, so the
 * loader has to be told where they are. The two platforms name that variable differently, and a
 * runtime started with the wrong one fails at load time with a message that says nothing about the
 * cause.
 */
import { dirname } from 'node:path';
/**
 * Library search path for one runtime executable.
 *
 * The binary is built locally and therefore unsigned, so macOS does not strip `DYLD_*` from its
 * environment the way it does for system-installed executables.
 * @param binary - the runtime executable.
 * @returns the environment entries to merge into the child process.
 */
export function libraryEnvironment(binary) {
    const directory = dirname(binary);
    const key = process.platform === 'darwin' ? 'DYLD_LIBRARY_PATH' : 'LD_LIBRARY_PATH';
    return { [key]: [directory, process.env[key]].filter(Boolean).join(':') };
}
//# sourceMappingURL=env.js.map