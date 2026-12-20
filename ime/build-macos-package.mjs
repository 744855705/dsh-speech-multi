#!/usr/bin/env node
/**
 * Build the macOS InputMethodKit payload: IMK app + Node helper + native bridges.
 *
 * This is a staging builder, not an installer. It writes a normal `.app` bundle
 * under `ime/dist/macos/DSH Speech IME.app`; the user copies it to
 * `~/Library/Input Methods` (or `/Library/Input Methods`) themselves.
 *
 * The default is the host architecture, so an Intel Mac produces x86_64 and an
 * Apple Silicon Mac produces arm64. `--universal` builds the Swift slices for
 * both and requires explicit x64/arm64 Node runtimes (the Node runtime is the
 * piece that cannot be synthesised from one architecture). Node modules for the
 * other architecture must also be present if it is to run there.
 */
import { cp, mkdir, readFile, readdir, realpath, rm, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { execFileSync, spawnSync } from 'node:child_process'
import { dirname, join, resolve, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { normalizeTreeModes } from './scripts/package-modes.mjs'

const scriptDirectory = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(scriptDirectory, '..')
const args = process.argv.slice(2)
let output = join(scriptDirectory, 'dist', 'macos')
let skipBuild = false
let requestedArch
let universal = false
for (let index = 0; index < args.length; index += 1) {
  if (args[index] === '--output' && args[index + 1] !== undefined) {
    output = resolve(args[index + 1])
    index += 1
  } else if (args[index] === '--skip-build') {
    skipBuild = true
  } else if (args[index] === '--universal') {
    universal = true
  } else if (args[index] === '--arch' && args[index + 1] !== undefined) {
    requestedArch = args[index + 1]
    index += 1
  }
}

if (process.platform !== 'darwin') {
  console.error('build-macos-package: this builder must run on macOS (it needs swiftc and an .app bundle)')
  process.exit(1)
}
const hostArch = process.arch === 'arm64' ? 'arm64' : process.arch === 'x64' ? 'x64' : undefined
if (hostArch === undefined) {
  console.error(`build-macos-package: unsupported Node architecture ${process.arch}`)
  process.exit(1)
}
if (requestedArch !== undefined && requestedArch !== 'x64' && requestedArch !== 'arm64') {
  console.error('build-macos-package: --arch must be x64 or arm64')
  process.exit(1)
}
const arch = universal ? 'universal' : (requestedArch ?? hostArch)
const helperBuildArgs = universal ? ['--universal'] : ['--arch', arch]

function run(command, argv, options = {}) {
  execFileSync(command, argv, { cwd: repoRoot, stdio: 'inherit', ...options })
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

async function copyPackageClosure(targetDirectory, names) {
  const target = join(targetDirectory, 'node_modules')
  const seen = new Set()
  const missing = []
  const visit = async (name, fromDirectory, optional) => {
    if (seen.has(name)) return
    let source
    try {
      source = await resolvePackageDirectory(name, fromDirectory)
    } catch (error) {
      if (optional) {
        missing.push(name)
        return
      }
      throw error
    }
    seen.add(name)
    const destination = join(target, ...name.split('/'))
    await mkdir(dirname(destination), { recursive: true })
    await cp(source, destination, {
      recursive: true,
      dereference: true,
      filter: (path) => !relative(source, path).split('/').includes('node_modules'),
    })
    const manifest = JSON.parse(await readFile(join(source, 'package.json'), 'utf8'))
    for (const dependency of Object.keys(manifest.dependencies ?? {})) {
      await visit(dependency, source, false)
    }
    for (const dependency of Object.keys(manifest.optionalDependencies ?? {})) {
      await visit(dependency, source, true)
    }
  }
  for (const name of names) await visit(name, repoRoot, false)
  return { packages: [...seen].sort(), missing }
}

const appBundle = join(output, 'DSH Speech IME.app')
const contents = join(appBundle, 'Contents')
const appDirectory = join(contents, 'Resources', 'app')
const mainBinary = join(contents, 'MacOS', 'DSH Speech IME')

if (!skipBuild) run('pnpm', ['build:ime'])
await rm(appBundle, { recursive: true, force: true })
await mkdir(join(contents, 'MacOS'), { recursive: true })
await mkdir(appDirectory, { recursive: true })

const swiftSources = (await readdir(join(repoRoot, 'ime', 'macos', 'Sources')))
  .filter(name => name.endsWith('.swift'))
  .sort()
  .map(name => join(repoRoot, 'ime', 'macos', 'Sources', name))
const swiftArchFlags = arch === 'universal'
  ? ['-arch', 'x86_64', '-arch', 'arm64']
  : ['-target', `${arch === 'x64' ? 'x86_64' : 'arm64'}-apple-macos11.0`]
run('xcrun', [
  'swiftc',
  '-swift-version', '5',
  '-O',
  ...swiftArchFlags,
  ...swiftSources,
  '-o', mainBinary,
  '-framework', 'InputMethodKit',
  '-framework', 'AppKit',
  '-framework', 'Foundation',
  '-framework', 'AVFoundation',
  '-framework', 'ApplicationServices',
  '-framework', 'CoreGraphics',
  '-framework', 'CoreBluetooth',
], { env: { ...process.env, MACOSX_DEPLOYMENT_TARGET: '11.0' } })

run(process.execPath, [join(repoRoot, 'ime', 'scripts', 'build-darwin-helper.mjs'), ...helperBuildArgs])

await cp(join(repoRoot, 'ime', 'macos', 'Info.plist'), join(contents, 'Info.plist'))
await cp(join(repoRoot, 'ime', 'macos', 'Resources'), join(contents, 'Resources'), {
  recursive: true,
  dereference: true,
})
for (const required of [
  'Info.plist',
  'Resources/DSH.tiff',
  'Resources/zh-Hans.lproj/InfoPlist.strings',
  'Resources/zh_CN.lproj/InfoPlist.strings',
  'Resources/en.lproj/InfoPlist.strings',
]) {
  if (!existsSync(join(contents, required))) {
    throw new Error(`incomplete macOS input method declaration: missing Contents/${required}`)
  }
}
const iconInfo = execFileSync('tiffutil', ['-info', join(contents, 'Resources', 'DSH.tiff')], {
  encoding: 'utf8',
})
for (const expected of [
  'Image Width: 22 Image Length: 16',
  'Resolution: 72, 72',
  'Image Width: 44 Image Length: 32',
  'Resolution: 144, 144',
  'Bits/Sample: 8',
  'Lempel-Ziv & Welch encoding',
  'Alpha: Present',
]) {
  if (!iconInfo.includes(expected)) {
    throw new Error(`macOS input source icon is not the expected 22x16 pt 8-bit alpha TIFF: missing ${expected}`)
  }
}
await cp(join(repoRoot, 'ime', 'dist', 'imelib'), join(appDirectory, 'lib'), { recursive: true, dereference: true })
await cp(
  join(repoRoot, 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
  join(appDirectory, 'lib', 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
  { recursive: true, dereference: true },
)
await cp(join(repoRoot, 'ime', 'settings-web'), join(appDirectory, 'ime', 'settings-web'), { recursive: true, dereference: true })
await cp(join(repoRoot, 'runtime'), join(appDirectory, 'runtime'), { recursive: true, dereference: true })
// Compiled src/runtime/assets.js resolves ../../runtime/assets.json, which lands at
// app/lib/runtime/assets.json in the installed layout (not app/runtime/assets.json).
await mkdir(join(appDirectory, 'lib', 'runtime'), { recursive: true })
await cp(join(repoRoot, 'runtime', 'assets.json'), join(appDirectory, 'lib', 'runtime', 'assets.json'))
await cp(join(repoRoot, 'package.json'), join(appDirectory, 'package.json'))
for (const doc of ['LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md', 'README.md']) {
  if (existsSync(join(repoRoot, doc))) await cp(join(repoRoot, doc), join(appDirectory, doc))
}
for (const required of [
  'lib/src/engine/backend-entry.js',
  'lib/src/engine/backend.js',
  'lib/src/engine/provider-factory.js',
  'lib/src/engine/standalone-subprocess.js',
  'lib/src/gpu/provider.js',
  'lib/src/gpu/server.js',
  'lib/src/gpu/registry.js',
  'lib/src/gpu/run.js',
  'lib/src/mimo/provider.js',
  'lib/src/mimo/server.js',
  'lib/src/worker/entry.js',
  'lib/ime/helper/entry.js',
  'lib/ime/remote/host/platform/darwin/profiles/bluetooth-logging.mobileconfig',
  'lib/runtime/assets.json',
  'runtime/assets.json',
]) {
  if (!existsSync(join(appDirectory, required))) {
    throw new Error(`incomplete macOS IME payload: missing app/${required}`)
  }
}

let nodeRuntime
if (arch === 'universal') {
  const x64 = process.env.DSH_SPEECH_IME_NODE_X64?.trim()
  const arm64 = process.env.DSH_SPEECH_IME_NODE_ARM64?.trim()
  if (x64 === undefined || x64.length === 0 || arm64 === undefined || arm64.length === 0) {
    throw new Error('--universal needs both DSH_SPEECH_IME_NODE_X64 and DSH_SPEECH_IME_NODE_ARM64 (paths to Node runtimes)')
  }
  if (!existsSync(x64) || !existsSync(arm64)) {
    throw new Error('DSH_SPEECH_IME_NODE_X64/ARM64 must point at existing Node binaries')
  }
  await cp(await realpath(x64), join(appDirectory, 'node-x64'), { dereference: true })
  await cp(await realpath(arm64), join(appDirectory, 'node-arm64'), { dereference: true })
  nodeRuntime = { x64: await realpath(x64), arm64: await realpath(arm64) }
} else {
  const nodeSource = process.env.DSH_SPEECH_IME_NODE_BIN?.trim() || process.execPath
  if (!existsSync(nodeSource)) throw new Error(`Node runtime not found at ${nodeSource}`)
  if (requestedArch !== undefined && requestedArch !== hostArch) {
    throw new Error(`--arch ${requestedArch} on a ${hostArch} host needs DSH_SPEECH_IME_NODE_BIN pointing at a matching Node runtime`)
  }
  const resolvedNode = await realpath(nodeSource)
  await cp(resolvedNode, join(appDirectory, 'node'), { dereference: true })
  nodeRuntime = resolvedNode
}

const closure = await copyPackageClosure(appDirectory, ['@deepseek-ai/schemastery', 'zod', 'onnxruntime-web', 'sherpa-onnx-node', 'tokenizers'])
const remoteHelper = join(repoRoot, 'build', 'darwin', 'g9n9n-helper')
if (!existsSync(remoteHelper)) {
  throw new Error(`the macOS remote helper was not built at ${remoteHelper}`)
}
await mkdir(join(appDirectory, 'build', 'darwin'), { recursive: true })
await cp(remoteHelper, join(appDirectory, 'build', 'darwin', 'g9n9n-helper'))
await normalizeTreeModes(appBundle)

// Ad-hoc signing by default: macOS expects a signed bundle for stable TCC
// identity and arm64 refuses unsigned executables. A Developer ID identity can
// be supplied when the app is meant to be distributed outside this machine.
const configuredIdentity = process.env.DSH_SPEECH_MACOS_SIGN_IDENTITY?.trim()
const signIdentity = configuredIdentity !== undefined && configuredIdentity.length > 0 ? configuredIdentity : '-'
const bundleIdentifier = execFileSync('plutil', [
  '-extract', 'CFBundleIdentifier', 'raw', '-o', '-', join(contents, 'Info.plist'),
], { encoding: 'utf8' }).trim()
const signArgs = ['--force', '--deep', '--sign', signIdentity]
if (signIdentity === '-') {
  // An ad-hoc signature otherwise gets a cdhash-only designated requirement,
  // which changes on every rebuild and invalidates Accessibility (and other
  // TCC) grants even though System Settings still shows them enabled. Pin the
  // requirement to the bundle identifier so a grant survives local updates.
  signArgs.push('--requirements', `=designated => identifier "${bundleIdentifier}"`)
}
signArgs.push(appBundle)
run('codesign', signArgs)
run('codesign', ['--verify', '--deep', '--strict', appBundle])
if (signIdentity === '-') {
  const expected = `designated => identifier "${bundleIdentifier}"`
  const inspection = spawnSync('codesign', ['-d', '-r-', appBundle], { encoding: 'utf8' })
  const output = `${inspection.stdout ?? ''}${inspection.stderr ?? ''}`
  if (inspection.status !== 0 || !output.includes(expected)) {
    throw new Error(`ad-hoc signature did not keep the stable TCC requirement: expected ${expected}`)
  }
}

await writeFile(join(output, 'manifest.json'), `${JSON.stringify({
  builtAt: new Date().toISOString(),
  bundle: 'DSH Speech IME.app',
  architecture: arch,
  hostArchitecture: hostArch,
  swiftSlices: arch === 'universal' ? ['x86_64', 'arm64'] : [arch === 'x64' ? 'x86_64' : 'arm64'],
  nodeRuntime,
  remoteHelper: 'build/darwin/g9n9n-helper',
  runtimePackages: closure.packages,
  missingOptionalPackages: closure.missing,
  signed: true,
  signingIdentity: signIdentity === '-' ? 'adhoc' : 'configured',
  files: [
    'Contents/Info.plist',
    'Contents/MacOS/DSH Speech IME',
    'Contents/Resources/DSH.tiff',
    'Contents/Resources/zh-Hans.lproj/InfoPlist.strings',
    'Contents/Resources/zh_CN.lproj/InfoPlist.strings',
    'Contents/Resources/en.lproj/InfoPlist.strings',
    'Contents/Resources/app/node',
    'Contents/Resources/app/lib/ime/helper/entry.js',
    'Contents/Resources/app/ime/settings-web/index.html',
    'Contents/Resources/app/runtime/assets.json',
    'Contents/Resources/app/build/darwin/g9n9n-helper',
  ],
}, null, 2)}\n`, 'utf8')
process.stdout.write(`macOS IME payload written to ${appBundle}\n`)
process.stdout.write(`Architecture: ${arch}\n`)
process.stdout.write(`Runtime packages: ${closure.packages.join(', ')}\n`)
if (closure.missing.length > 0) process.stdout.write(`Optional packages not present on this host: ${closure.missing.join(', ')}\n`)
process.stdout.write('Install with: cp -R "ime/dist/macos/DSH Speech IME.app" ~/Library/Input\\ Methods/ (then log out and back in)\n')
