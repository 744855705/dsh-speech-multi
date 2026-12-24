/**
 * The Android host profile.
 *
 * The plugin's process runs inside a PRoot Ubuntu on the phone, so `process.platform` says linux and
 * every tool the guest provides links against its own glibc loader. That loader cannot reach the GPU
 * driver: Adreno is only visible through Android's linker and `/vendor/lib64/hw`. Two consequences
 * follow, and both are handled here rather than in the build code.
 *
 * A binary compiled by the guest's own compiler binds the guest's loader and can never open the
 * driver, so the runtime is cross-compiled with a bionic toolchain whose output names
 * `/system/bin/linker64`. And the GPU is only usable through OpenCL: the Vulkan quantised kernels
 * return correct text for BF16 alone, while OpenCL handles every precision the models ship in.
 *
 * Nothing here runs on another platform. This module is only reached when the host says it is
 * Android, and the profile it builds overrides only what the driver forces.
 */
import { closeSync, existsSync, openSync, readSync } from 'node:fs';
import { chmod, copyFile, mkdir, readdir, symlink, writeFile } from 'node:fs/promises';
import { delimiter, dirname, join } from 'node:path';
/** Marker the Android system image always carries, absent on an ordinary Linux desktop. */
const ANDROID_LIBC = '/system/lib64/libc.so';
/** Directory where the Vulkan driver's vendor implementation lives. */
const ANDROID_VENDOR_HW = '/vendor/lib64/hw';
/** Loader every bionic executable names as its interpreter. */
export const ANDROID_LOADER = '/system/bin/linker64';
/** Vendor OpenCL driver, which the runtime links rather than ships. */
const ANDROID_OPENCL_DRIVER = '/vendor/lib64/libOpenCL.so';
/** System C++ runtime the vendor driver itself depends on. */
const ANDROID_LIBCXX = '/system/lib64/libc++.so';
/**
 * Prefix a Termux toolchain bakes into its compiler.
 *
 * The path is compiled into clang — it searches `${prefix}/include/c++` for the standard headers —
 * so it cannot be relocated the way an ordinary toolchain can.
 */
const TERMUX_PREFIX = '/data/data/com.termux/files/usr';
/** Directories the Android loader searches for the driver and its dependencies. */
export const ANDROID_LIBRARY_DIRECTORIES = [
    '/system/lib64',
    '/vendor/lib64',
    ANDROID_VENDOR_HW,
];
/**
 * Whether this host is Android.
 *
 * A PRoot Ubuntu reports linux, so the decision cannot come from `process.platform`; it comes from
 * the system image the App binds into the guest. Both markers are required, because either alone
 * appears on some misconfigured desktop.
 * @param exists - file existence check, injected for tests.
 * @returns true when the host is an Android system image.
 */
export function isAndroidHost(exists = existsSync) {
    return exists(ANDROID_LIBC) && exists(ANDROID_VENDOR_HW);
}
/**
 * Library path that reaches the Android driver.
 * @param runtimeDirectory - unpacked runtime, when one is configured.
 * @param existing - library path already in force.
 * @param binaryDirectory - directory holding the executable being started.
 * @returns the entries to merge into a child environment.
 */
export function androidLibraryPath(runtimeDirectory, existing, binaryDirectory) {
    return {
        // The binary's own directory comes first. A supplied runtime and a local build both carry
        // libraries with the same soname, so whichever is searched first wins; putting the supplied one
        // ahead of the build loaded the old implementation against the new ggml, a combination neither
        // side had ever tested, and the process aborted on exit with a heap error that nothing surfaced.
        LD_LIBRARY_PATH: [
            ...binaryDirectory === undefined ? [] : [binaryDirectory],
            ...runtimeDirectory === undefined ? [] : [join(runtimeDirectory, 'lib')],
            ...ANDROID_LIBRARY_DIRECTORIES,
            existing,
        ].filter(Boolean).join(delimiter),
    };
}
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
export function elfInterpreter(header, read) {
    if (header.length < 64)
        return undefined;
    if (header[0] !== 0x7f || header[1] !== 0x45 || header[2] !== 0x4c || header[3] !== 0x46)
        return undefined;
    if (header[4] !== 2)
        return undefined;
    const phoff = Number(header.readBigUInt64LE(0x20));
    const phentsize = header.readUInt16LE(0x36);
    const phnum = header.readUInt16LE(0x38);
    if (phoff <= 0 || phentsize < 56 || phnum === 0)
        return undefined;
    const table = read(phoff, phentsize * phnum);
    if (table === undefined || table.length < phentsize * phnum)
        return undefined;
    for (let index = 0; index < phnum; index += 1) {
        const base = index * phentsize;
        if (table.readUInt32LE(base) !== 3)
            continue;
        const offset = Number(table.readBigUInt64LE(base + 8));
        const length = Number(table.readBigUInt64LE(base + 32));
        if (offset <= 0 || length <= 0 || length > 4096)
            return undefined;
        const value = read(offset, length);
        if (value === undefined)
            return undefined;
        const end = value.indexOf(0);
        return value.toString('utf8', 0, end < 0 ? value.length : end);
    }
    return undefined;
}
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
export function toolchainRootFor(config, environment = process.env) {
    const configured = config?.gpuToolchainRoot;
    if (configured !== undefined && configured.length > 0)
        return configured;
    const supplied = environment.DSH_TOOLCHAIN_ROOT;
    if (supplied !== undefined && supplied.length > 0)
        return supplied;
    return TERMUX_PREFIX;
}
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
export async function prepareBionicToolchain(scratchDirectory, root) {
    const binaries = join(scratchDirectory, 'tcbin');
    await mkdir(binaries, { recursive: true });
    const wrapper = (compiler) => ['#!/bin/sh', `export LD_LIBRARY_PATH=${join(root, 'lib')}`, `exec ${join(root, 'bin', compiler)} "$@"`, ''].join('\n');
    const cc = join(binaries, 'clang');
    const cxx = join(binaries, 'clang++');
    await writeFile(cc, wrapper('clang'), 'utf8');
    await writeFile(cxx, wrapper('clang++'), 'utf8');
    await chmod(cc, 0o755);
    await chmod(cxx, 0o755);
    const toolchainFile = join(scratchDirectory, 'bionic.cmake');
    await writeFile(toolchainFile, bionicToolchainFile(root, cc, cxx), 'utf8');
    return { cc, cxx, toolchainFile, root };
}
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
export function bionicToolchainFile(root, cc, cxx) {
    return [
        'set(CMAKE_SYSTEM_NAME Linux)',
        'set(CMAKE_SYSTEM_PROCESSOR aarch64)',
        `set(TERMUX_PREFIX ${root})`,
        `set(CMAKE_C_COMPILER ${cc})`,
        `set(CMAKE_CXX_COMPILER ${cxx})`,
        'set(CMAKE_FIND_ROOT_PATH ${TERMUX_PREFIX})',
        'set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)',
        'set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)',
        'set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)',
        'set(CMAKE_C_FLAGS_INIT "-fPIC -D_GNU_SOURCE -DSUBPROCESS_SPAWN_VIA_FORK=1")',
        'set(CMAKE_CXX_FLAGS_INIT "-fPIC -D_GNU_SOURCE -DSUBPROCESS_SPAWN_VIA_FORK=1")',
        'set(CMAKE_EXE_LINKER_FLAGS_INIT "-landroid-spawn")',
        'set(CMAKE_SHARED_LINKER_FLAGS_INIT "-landroid-spawn")',
        '',
    ].join('\n');
}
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
export async function linkAndroidLibraries(directory, toolchainRoot = TERMUX_PREFIX, exists = existsSync) {
    const links = [
        { name: 'libOpenCL.so', target: ANDROID_OPENCL_DRIVER },
        { name: 'libc++.so', target: ANDROID_LIBCXX },
    ];
    const placed = [];
    for (const link of links) {
        if (!exists(link.target))
            continue;
        const path = join(directory, link.name);
        if (exists(path))
            continue;
        await symlink(link.target, path).catch(() => undefined);
        placed.push(path);
    }
    // The build links against three libraries that live in the toolchain rather than in the product:
    // the C++ runtime, the spawn shim the bionic build needs, and zlib. Copying them makes the output
    // self-contained, so the toolchain and any supplied runtime can be removed afterwards.
    for (const name of TOOLCHAIN_LIBRARIES) {
        const source = join(toolchainRoot, 'lib', name);
        const target = join(directory, name);
        if (!exists(source) || exists(target))
            continue;
        await copyFile(source, target).catch(() => undefined);
        placed.push(target);
    }
    // zlib carries its version in the name, so it is matched rather than listed.
    const toolchainLib = join(toolchainRoot, 'lib');
    const zlib = exists(toolchainLib)
        ? (await readdir(toolchainLib).catch(() => []))
            .filter((entry) => /^libz\.so\./u.test(entry))
            .sort()
            .at(-1)
        : undefined;
    if (zlib !== undefined && !exists(join(directory, zlib))) {
        await copyFile(join(toolchainLib, zlib), join(directory, zlib)).catch(() => undefined);
        placed.push(join(directory, zlib));
    }
    return placed;
}
/** Libraries the toolchain provides and the product does not. */
const TOOLCHAIN_LIBRARIES = ['libc++_shared.so', 'libandroid-spawn.so'];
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
export async function hasAndroidInterpreter(path) {
    let fd;
    try {
        fd = openSync(path, 'r');
        const header = Buffer.alloc(64);
        if (readSync(fd, header, 0, 64, 0) < 64)
            return false;
        const read = (offset, length) => {
            const buffer = Buffer.alloc(length);
            return readSync(fd, buffer, 0, length, offset) === length ? buffer : undefined;
        };
        return elfInterpreter(header, read) === ANDROID_LOADER;
    }
    catch {
        return false;
    }
    finally {
        if (fd !== undefined)
            closeSync(fd);
    }
}
/**
 * Build the Android profile out of the Linux one.
 *
 * Composition rather than a second implementation: process handling, file layout and the executable
 * suffix are identical, and only what the driver forces is overridden.
 * @param base - the Linux profile.
 * @param config - configuration naming the runtime and the toolchain, when either is set.
 * @returns the Android profile.
 */
export function androidProfile(base, config) {
    const runtimeDirectory = config?.gpuRuntimeDir;
    const toolchainRoot = toolchainRootFor(config);
    return {
        ...base,
        id: 'android',
        // A build here is a cross-build against the bionic toolchain, so it is worth attempting; a
        // supplied runtime is the fallback when that fails.
        runtimeSource: 'build',
        // Compiling is the point on this host, so a supplied runtime only stands in when the build
        // cannot be had — the reverse of every other platform, where nothing is compiled if one is given.
        runtimePreference: 'build-first',
        probeEnvironment: () => androidLibraryPath(runtimeDirectory, process.env.LD_LIBRARY_PATH),
        toolchain: async (scratchDirectory) => await prepareBionicToolchain(scratchDirectory, toolchainRoot),
        afterBuild: async (directory) => await linkAndroidLibraries(directory, toolchainRoot),
        // FindOpenCL wants a header directory and a library, and the toolchain directory the App ships
        // need not carry either. Naming them removes that dependency: the header comes from the
        // toolchain, and the library is the vendor driver itself rather than a loader that would have to
        // be configured — a loader enumerated from inside the guest sees no platform at all.
        configureArguments: ({ backend }) => {
            if (backend !== 'opencl')
                return [];
            // The vendor driver is a property of the platform rather than of this toolchain, so it is
            // named even when the toolchain carries no copy of its own.
            const library = existsSync(join(toolchainRoot, 'lib', 'libOpenCL.so'))
                ? join(toolchainRoot, 'lib', 'libOpenCL.so')
                : ANDROID_OPENCL_DRIVER;
            const include = join(toolchainRoot, 'include');
            return [
                `-DOpenCL_LIBRARY=${library}`,
                ...existsSync(include) ? [`-DOpenCL_INCLUDE_DIR=${include}`] : [],
            ];
        },
        // A runtime compiled by the guest's compiler binds the guest's loader and can never open the
        // driver, so the interpreter is the one property that separates a usable build from a broken one.
        isRunnableImage: async (path) => await hasAndroidInterpreter(path),
        // A bionic binary resolves nothing without the Android system directories, and the runtime's own
        // libraries come first; the binary's directory covers a wrapper placed outside the runtime.
        libraryEnvironment: (binary) => androidLibraryPath(runtimeDirectory, process.env.LD_LIBRARY_PATH, dirname(binary)),
        // Adreno loses the device with the default ubatch. Warmup is suppressed here and performed once
        // at preparation instead: the OpenCL kernels compile on first use, which takes the better part
        // of a minute and would otherwise be charged to the first dictation.
        // The Adreno driver faults while loading the audio tower onto the device, before the model is
        // even usable, so it stays on the processor here.
        serverTuning: () => ({ ubatch: 128, warmup: false, mmprojOffload: false, parallel: 2 }),
        // A phone has little headroom for prompt tokens; the tail is dropped rather than provoking a
        // device loss in the middle of a dictation.
        hotwordLimit: (terms) => terms.slice(0, 32),
    };
}
//# sourceMappingURL=android.js.map