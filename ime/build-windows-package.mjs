#!/usr/bin/env node
/**
 * Assemble the Windows IME payload on a Windows build host.
 *
 * The Linux build host has no Windows compiler, so this script is meant to run after the cargo
 * release build and `cmake --build` on Windows. It stages the native Rust helper and engine, the
 * sherpa-onnx/ONNX Runtime DLLs, the C++ tray and TSF binaries and the remote helper. It never
 * runs an installer and never embeds an interpreter runtime.
 */
import { createHash } from 'node:crypto'
import { cp, mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { normalizeTreeModes } from './scripts/package-modes.mjs'
import {
  copyNativeLibraries,
  nativeBinaryNames,
  nativeLibraryNames,
  resolveNativeLibraryDir,
  stageCommonImePayload,
  stageNativeBinary,
} from './scripts/package-common.mjs'

if (process.platform !== 'win32') {
  throw new Error('build-windows-package.mjs must run on Windows (it needs the MSVC/CMake build and the Windows DLLs)')
}
const scriptDirectory = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(scriptDirectory, '..')
const args = process.argv.slice(2)
let output = join(scriptDirectory, 'dist', 'windows')
let skipBuild = false
let libDir
for (let i = 0; i < args.length; i += 1) {
  if (args[i] === '--output' && args[i + 1] !== undefined) { output = resolve(args[i + 1]); i += 1 }
  else if (args[i] === '--skip-build') skipBuild = true
  else if (args[i] === '--lib-dir' && args[i + 1] !== undefined) { libDir = args[i + 1]; i += 1 }
  else {
    console.error(`build-windows-package: unknown argument ${args[i]}`)
    process.exit(1)
  }
}
const root = join(output, 'root')
const app = join(root, 'app')
const nativeBuild = join(output, 'build-native')
const run = (command, argv, cwd) => { execFileSync(command, argv, { cwd, stdio: 'inherit' }) }

if (!skipBuild) {
  run('cargo', [
    'build', '--release', '--manifest-path', join(repoRoot, 'rust', 'Cargo.toml'),
    '-p', 'dsh-speech-ime-helper', '-p', 'dsh-speech-engine',
  ], repoRoot)
  await mkdir(nativeBuild, { recursive: true })
  run('cmake', ['-S', join(repoRoot, 'ime', 'windows'), '-B', nativeBuild, '-A', 'x64'], repoRoot)
  run('cmake', ['--build', nativeBuild, '--config', 'Release'], repoRoot)
}

const tsfSource = join(nativeBuild, 'tsf', 'Release', 'dsh-speech-ime-tsf.dll')
if (!existsSync(tsfSource)) throw new Error(`missing native build output: ${tsfSource}`)
const tsfHash = createHash('sha256').update(await readFile(tsfSource)).digest('hex')
// Content-addressed in-proc TSF DLL name: a new build never overwrites a DLL that a
// running application may still have mapped. Reinstalling the same build skips the
// existing identical-name file in installer.iss (onlyifdoesntexist).
const tsfDllName = `dsh-speech-ime-tsf-${tsfHash.slice(0, 16)}.dll`

await rm(root, { recursive: true, force: true })
await rm(join(output, 'bin'), { recursive: true, force: true })
await mkdir(join(output, 'bin'), { recursive: true })
await stageCommonImePayload(app, repoRoot, { includeDarwinProfiles: false })
await cp(join(repoRoot, 'ime', 'windows', 'resources', 'dsh-speech-ime.ico'), join(root, 'dsh-speech-ime.ico'))
const binaries = nativeBinaryNames('win32')
const releaseDir = join(repoRoot, 'rust', 'target', 'release')
await stageNativeBinary(join(releaseDir, binaries.helper), root, binaries.helper)
await stageNativeBinary(join(releaseDir, binaries.engine), root, binaries.engine)
const libraryCandidates = []
if (libDir !== undefined) libraryCandidates.push(resolve(libDir))
const envLibDir = process.env.DSH_SHERPA_LIB_DIR?.trim()
if (envLibDir !== undefined && envLibDir.length > 0) libraryCandidates.push(resolve(envLibDir))
libraryCandidates.push(join(repoRoot, 'bin', 'win32-x64'))
const resolvedLibDir = resolveNativeLibraryDir('win32', libraryCandidates)
await copyNativeLibraries(root, resolvedLibDir, 'win32')
const nativeFiles = [binaries.helper, binaries.engine, ...nativeLibraryNames('win32')]
for (const [source, name] of [
  [join(nativeBuild, 'Release', 'dsh-speech-ime-windows.exe'), 'dsh-speech-ime-windows.exe'],
]) {
  if (!existsSync(source)) throw new Error(`missing native build output: ${source}`)
  await cp(source, join(root, name))
  nativeFiles.push(name)
}
// The TSF DLL lives in bin/, not in the root wildcard copy area, so installer.iss
// can copy it separately with onlyifdoesntexist and never tries to overwrite it.
await cp(tsfSource, join(output, 'bin', tsfDllName))
const remoteHelperSource = join(nativeBuild, 'Release', 'g9n9n-helper.exe')
if (existsSync(remoteHelperSource)) {
  await mkdir(join(app, 'native'), { recursive: true })
  await cp(remoteHelperSource, join(app, 'native', 'g9n9n-helper.exe'))
  nativeFiles.push('app/native/g9n9n-helper.exe')
} else {
  throw new Error(`missing native remote helper: ${remoteHelperSource}`)
}
await normalizeTreeModes(root)
await writeFile(join(output, 'tsf-artifact.iss'), `; Generated by ime/build-windows-package.mjs. Do not edit by hand.\n#define TsfDllName "${tsfDllName}"\n`)
await writeFile(join(output, 'manifest.json'), `${JSON.stringify({
  builtAt: new Date().toISOString(),
  nativeFiles,
  tsfDll: tsfDllName,
  tsfSha256: tsfHash,
  libraries: [...nativeLibraryNames('win32')],
  route: ['TSF composition', 'tray SendInput fallback'],
}, null, 2)}\n`)
process.stdout.write(`Windows IME payload written to ${root}\n`)
process.stdout.write(`Native helper: ${binaries.helper}, engine: ${binaries.engine}, DLLs from ${resolvedLibDir}\n`)
