#!/usr/bin/env node
/**
 * Assemble the Windows IME payload on a Windows build host.
 *
 * The Linux build host has no Windows compiler/Node platform packages, so this script is meant
 * to run after `cmake --build` on Windows. It never runs an installer.
 */
import { cp, mkdir, readFile, realpath, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { normalizeTreeModes } from './scripts/package-modes.mjs'

if (process.platform !== 'win32') {
  throw new Error('build-windows-package.mjs must run on Windows (native executables and platform packages are resolved from the host)')
}
const scriptDirectory = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(scriptDirectory, '..')
const args = process.argv.slice(2)
let output = join(scriptDirectory, 'dist', 'windows')
let skipBuild = false
for (let i = 0; i < args.length; i += 1) {
  if (args[i] === '--output' && args[i + 1] !== undefined) { output = resolve(args[i + 1]); i += 1 }
  else if (args[i] === '--skip-build') skipBuild = true
}
const root = join(output, 'root')
const app = join(root, 'app')
const nativeBuild = join(output, 'build-native')
const run = (command, argv, cwd) => execFileSync(command, argv, { cwd, stdio: 'inherit' })
if (!skipBuild) {
  run('pnpm', ['build:ime'], repoRoot)
  await mkdir(nativeBuild, { recursive: true })
  run('cmake', ['-S', join(repoRoot, 'ime', 'windows'), '-B', nativeBuild, '-A', 'x64'], repoRoot)
  run('cmake', ['--build', nativeBuild, '--config', 'Release'], repoRoot)
}

async function resolvePackageDirectory(name, fromDirectory) {
  let directory = fromDirectory
  for (;;) {
    const candidate = join(directory, 'node_modules', name)
    if (existsSync(candidate)) return await realpath(candidate)
    const parent = dirname(directory)
    if (parent === directory) throw new Error(`cannot resolve runtime package ${name} from ${fromDirectory}`)
    directory = parent
  }
}
async function copyPackageClosure(names) {
  const target = join(app, 'node_modules')
  const seen = new Set()
  const visit = async (name, fromDirectory, optional) => {
    if (seen.has(name)) return
    let source
    try { source = await resolvePackageDirectory(name, fromDirectory) }
    catch (error) { if (optional) return; throw error }
    seen.add(name)
    const destination = join(target, ...name.split('/'))
    await mkdir(dirname(destination), { recursive: true })
    await cp(source, destination, { recursive: true, dereference: true, filter: (path) => !relative(source, path).split(/[\\/]/).includes('node_modules') })
    const manifest = JSON.parse(await readFile(join(source, 'package.json'), 'utf8'))
    for (const dependency of Object.keys(manifest.dependencies ?? {})) await visit(dependency, source, false)
    for (const dependency of Object.keys(manifest.optionalDependencies ?? {})) await visit(dependency, source, true)
  }
  for (const name of names) await visit(name, repoRoot, false)
  return [...seen].sort()
}

await mkdir(app, { recursive: true })
await cp(join(repoRoot, 'ime', 'dist', 'imelib'), join(app, 'lib'), { recursive: true, dereference: true })
await cp(
  join(repoRoot, 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
  join(app, 'lib', 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
  { recursive: true, dereference: true },
)
await cp(join(repoRoot, 'ime', 'settings-web'), join(app, 'ime', 'settings-web'), { recursive: true, dereference: true })
await cp(join(repoRoot, 'runtime'), join(app, 'runtime'), { recursive: true, dereference: true })
await cp(join(repoRoot, 'package.json'), join(app, 'package.json'))
await cp(join(repoRoot, 'ime', 'windows', 'settings.ps1'), join(app, 'settings.ps1'))
await cp(await realpath(process.execPath), join(root, 'node.exe'))
const packages = await copyPackageClosure(['@deepseek-ai/schemastery', 'zod', 'onnxruntime-web', 'sherpa-onnx-node', 'tokenizers'])
const nativeFiles = []
for (const [source, name] of [
  [join(nativeBuild, 'Release', 'wasapi-recorder.exe'), 'wasapi-recorder.exe'],
  [join(nativeBuild, 'Release', 'dsh-speech-ime-windows.exe'), 'dsh-speech-ime-windows.exe'],
  [join(nativeBuild, 'tsf', 'Release', 'dsh-speech-ime-tsf.dll'), 'dsh-speech-ime-tsf.dll'],
]) {
  if (!existsSync(source)) throw new Error(`missing native build output: ${source}`)
  await cp(source, join(root, name))
  nativeFiles.push(name)
}
const remoteHelperSource = join(nativeBuild, 'Release', 'dsh-speech-ime-remote-helper.exe')
if (existsSync(remoteHelperSource)) {
  await mkdir(join(app, 'native'), { recursive: true })
  await cp(remoteHelperSource, join(app, 'native', 'dsh-speech-ime-remote-helper.exe'))
  nativeFiles.push('app/native/dsh-speech-ime-remote-helper.exe')
} else {
  console.warn(`remote helper was not built; Windows remote voice/keys will report unavailable: ${remoteHelperSource}`)
}
await normalizeTreeModes(root)
await writeFile(join(output, 'manifest.json'), `${JSON.stringify({ builtAt: new Date().toISOString(), nodeVersion: process.version, nativeFiles, runtimePackages: packages, route: ['SendInput', 'TSF later'] }, null, 2)}\n`)
process.stdout.write(`Windows IME payload written to ${root}\n`)
