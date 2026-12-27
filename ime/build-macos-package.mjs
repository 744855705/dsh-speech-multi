#!/usr/bin/env node
/**
 * Build the macOS InputMethodKit payload: IMK app + native Rust IME helper/engine + native bridges.
 *
 * This is a staging builder, not an installer. It writes a normal `.app` bundle
 * under `ime/dist/macos/DSH Speech IME.app`; the user copies it to
 * `~/Library/Input Methods` (or `/Library/Input Methods`) themselves.
 *
 * The default is the host architecture, so an Intel Mac produces x86_64 and an
 * Apple Silicon Mac produces arm64. `--universal` builds both Swift and Rust slices
 * and merges them with `lipo`; the sherpa-onnx/ONNX Runtime dylibs for each slice come
 * from `--lib-dir-x64`/`--lib-dir-arm64` (or DSH_SHERPA_LIB_DIR_X64/ARM64). The bundle
 * carries no interpreter runtime and no bundled dependency closure.
 */
import { cp, mkdir, mkdtemp, readdir, rm, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { execFileSync, spawnSync } from 'node:child_process'
import { tmpdir } from 'node:os'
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

const scriptDirectory = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(scriptDirectory, '..')
const rustRoot = join(repoRoot, 'rust')
const args = process.argv.slice(2)
let output = join(scriptDirectory, 'dist', 'macos')
let skipBuild = false
let requestedArch
let universal = false
let libDir
let libDirX64
let libDirArm64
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
  } else if (args[index] === '--lib-dir' && args[index + 1] !== undefined) {
    libDir = args[index + 1]
    index += 1
  } else if (args[index] === '--lib-dir-x64' && args[index + 1] !== undefined) {
    libDirX64 = args[index + 1]
    index += 1
  } else if (args[index] === '--lib-dir-arm64' && args[index + 1] !== undefined) {
    libDirArm64 = args[index + 1]
    index += 1
  } else {
    console.error(`build-macos-package: unknown argument ${args[index]}`)
    process.exit(1)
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
const rustTargets = { x64: 'x86_64-apple-darwin', arm64: 'aarch64-apple-darwin' }
const rustSlices = universal ? ['x64', 'arm64'] : [arch]

function run(command, argv, options = {}) {
  execFileSync(command, argv, { cwd: repoRoot, stdio: 'inherit', ...options })
}

const appBundle = join(output, 'DSH Speech IME.app')
const contents = join(appBundle, 'Contents')
const appDirectory = join(contents, 'Resources', 'app')
const mainBinary = join(contents, 'MacOS', 'DSH Speech IME')

if (!skipBuild) {
  for (const slice of rustSlices) {
    run('cargo', [
      'build', '--release', '--manifest-path', join(rustRoot, 'Cargo.toml'),
      '--target', rustTargets[slice], '-p', 'dsh-speech-ime-helper', '-p', 'dsh-speech-engine',
    ])
  }
}
await rm(appBundle, { recursive: true, force: true })
await mkdir(join(contents, 'MacOS'), { recursive: true })
await mkdir(appDirectory, { recursive: true })

const swiftSources = (await readdir(join(repoRoot, 'ime', 'macos', 'Sources')))
  .filter(name => name.endsWith('.swift'))
  .sort()
  .map(name => join(repoRoot, 'ime', 'macos', 'Sources', name))
const swiftFrameworks = [
  '-framework', 'InputMethodKit',
  '-framework', 'AppKit',
  '-framework', 'Foundation',
  '-framework', 'AVFoundation',
  '-framework', 'CoreAudio',
  '-framework', 'ApplicationServices',
  '-framework', 'CoreGraphics',
  '-framework', 'CoreBluetooth',
]
const swiftEnvironment = { ...process.env, MACOSX_DEPLOYMENT_TARGET: '11.0' }
const swiftSlices = {
  x64: 'x86_64-apple-macos11.0',
  arm64: 'arm64-apple-macos11.0',
}
function compileSwiftSlice(target, binary) {
  run('xcrun', [
    'swiftc',
    '-swift-version', '5',
    '-O',
    '-target', target,
    ...swiftSources,
    '-o', binary,
    ...swiftFrameworks,
  ], { env: swiftEnvironment })
}
if (arch === 'universal') {
  // swiftc cannot emit a fat binary from one invocation, so compile each slice
  // with an explicit -target and merge them with lipo.
  const scratch = await mkdtemp(join(tmpdir(), 'dsh-macos-ime-'))
  try {
    const x64 = join(scratch, 'DSH Speech IME-x86_64')
    const arm64 = join(scratch, 'DSH Speech IME-arm64')
    compileSwiftSlice(swiftSlices.x64, x64)
    compileSwiftSlice(swiftSlices.arm64, arm64)
    run('xcrun', ['lipo', '-create', '-output', mainBinary, x64, arm64])
  } finally {
    await rm(scratch, { recursive: true, force: true })
  }
} else {
  compileSwiftSlice(arch === 'x64' ? swiftSlices.x64 : swiftSlices.arm64, mainBinary)
}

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
await stageCommonImePayload(appDirectory, repoRoot, { includeDarwinProfiles: true })

const binaries = nativeBinaryNames('darwin')
if (universal) {
  const scratch = await mkdtemp(join(tmpdir(), 'dsh-macos-rust-'))
  try {
    for (const name of [binaries.helper, binaries.engine]) {
      const x64 = join(scratch, `${name}-x86_64`)
      const arm64 = join(scratch, `${name}-arm64`)
      await cp(join(rustRoot, 'target', rustTargets.x64, 'release', name), x64)
      await cp(join(rustRoot, 'target', rustTargets.arm64, 'release', name), arm64)
      run('xcrun', ['lipo', '-create', '-output', join(appDirectory, name), x64, arm64])
    }
  } finally {
    await rm(scratch, { recursive: true, force: true })
  }
} else {
  for (const name of [binaries.helper, binaries.engine]) {
    await stageNativeBinary(join(rustRoot, 'target', rustTargets[arch], 'release', name), appDirectory, name)
  }
}

const libraries = nativeLibraryNames('darwin')
if (universal) {
  const env = process.env
  const x64Dir = resolveNativeLibraryDir('darwin', [libDirX64, env.DSH_SHERPA_LIB_DIR_X64?.trim(), libDir, env.DSH_SHERPA_LIB_DIR?.trim()])
  const arm64Dir = resolveNativeLibraryDir('darwin', [libDirArm64, env.DSH_SHERPA_LIB_DIR_ARM64?.trim(), libDir, env.DSH_SHERPA_LIB_DIR?.trim()])
  for (const name of libraries) {
    run('xcrun', ['lipo', '-create', '-output', join(appDirectory, name), join(x64Dir, name), join(arm64Dir, name)])
  }
} else {
  const env = process.env
  const libraryDir = resolveNativeLibraryDir('darwin', [libDir, env.DSH_SHERPA_LIB_DIR?.trim(), join(repoRoot, 'bin', `darwin-${arch}`)])
  await copyNativeLibraries(appDirectory, libraryDir, 'darwin')
}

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
// Sign every nested executable and dylib before the bundle itself: the bundle seal
// records the child signatures, so signing children afterwards breaks it.
const nestedBinaries = [
  join(appDirectory, 'build', 'darwin', 'g9n9n-helper'),
  join(appDirectory, binaries.helper),
  join(appDirectory, binaries.engine),
  ...libraries.map(name => join(appDirectory, name)),
]
for (const binary of nestedBinaries) {
  if (!existsSync(binary)) continue
  run('codesign', ['--force', '--sign', signIdentity, binary])
}
const signArgs = ['--force', '--sign', signIdentity]
if (signIdentity === '-') {
  // An ad-hoc signature otherwise gets a cdhash-only designated requirement,
  // which changes on every rebuild and invalidates Accessibility (and other
  // TCC) grants even though System Settings still shows them enabled. Pin the
  // requirement to the bundle identifier so a grant survives local updates.
  signArgs.push('--requirements', `=designated => identifier "${bundleIdentifier}"`)
}
signArgs.push(appBundle)
run('codesign', signArgs)
run('codesign', ['--verify', '--strict', '--verbose=2', appBundle])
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
  rustSlices: rustSlices.map(slice => rustTargets[slice]),
  helper: binaries.helper,
  engine: binaries.engine,
  libraries: [...libraries],
  remoteHelper: 'build/darwin/g9n9n-helper',
  signed: true,
  signingIdentity: signIdentity === '-' ? 'adhoc' : 'configured',
  files: [
    'Contents/Info.plist',
    'Contents/MacOS/DSH Speech IME',
    'Contents/Resources/DSH.tiff',
    'Contents/Resources/zh-Hans.lproj/InfoPlist.strings',
    'Contents/Resources/zh_CN.lproj/InfoPlist.strings',
    'Contents/Resources/en.lproj/InfoPlist.strings',
    `Contents/Resources/app/${binaries.helper}`,
    `Contents/Resources/app/${binaries.engine}`,
    ...libraries.map(name => `Contents/Resources/app/${name}`),
    'Contents/Resources/app/profiles/bluetooth-logging.mobileconfig',
    'Contents/Resources/app/ime/settings-web/index.html',
    'Contents/Resources/app/ime/shared/ui-spec.json',
    'Contents/Resources/app/runtime/assets.json',
    'Contents/Resources/app/build/darwin/g9n9n-helper',
  ],
}, null, 2)}\n`, 'utf8')
process.stdout.write(`macOS IME payload written to ${appBundle}\n`)
process.stdout.write(`Architecture: ${arch}\n`)
process.stdout.write('Install with: cp -R "ime/dist/macos/DSH Speech IME.app" ~/Library/Input\\ Methods/ (then log out and back in)\n')
