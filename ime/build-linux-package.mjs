#!/usr/bin/env node
/**
 * Build the Linux IME payload: fcitx5 addon + floating overlay + native Rust IME helper and engine.
 *
 * This is a staging builder, not an installer. It writes a normal DESTDIR-like tree under
 * `ime/dist/linux/root/usr/...`; `ime/linux/PKGBUILD` packages that tree. It never touches
 * /usr or the user's fcitx5 directories, and the payload carries no interpreter runtime or bundled
 * dependency closure.
 * The native helper and engine are built with cargo and installed together with the sherpa-onnx
 * and ONNX Runtime shared libraries under /usr/lib/dsh-speech-ime, with a symlink in /usr/bin.
 */
import { cp, mkdir, rm, symlink, writeFile } from 'node:fs/promises'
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

const scriptDirectory = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(scriptDirectory, '..')
const rustRoot = join(repoRoot, 'rust')
const args = process.argv.slice(2)
let output = join(scriptDirectory, 'dist', 'linux')
let skipBuild = false
let libDir
for (let i = 0; i < args.length; i += 1) {
  if (args[i] === '--output' && args[i + 1] !== undefined) {
    output = resolve(args[i + 1])
    i += 1
  } else if (args[i] === '--skip-build') {
    skipBuild = true
  } else if (args[i] === '--lib-dir' && args[i + 1] !== undefined) {
    libDir = args[i + 1]
    i += 1
  } else {
    console.error(`build-linux-package: unknown argument ${args[i]}`)
    process.exit(1)
  }
}
const root = join(output, 'root')
const app = join(root, 'usr', 'lib', 'dsh-speech-ime')
const addonBuild = join(output, 'build-addon')

function run(command, argv, cwd) {
  execFileSync(command, argv, { cwd, stdio: 'inherit' })
}

if (!skipBuild) {
  run('cargo', [
    'build', '--release', '--manifest-path', join(rustRoot, 'Cargo.toml'),
    '-p', 'dsh-speech-ime-helper', '-p', 'dsh-speech-engine',
  ], repoRoot)
}
await mkdir(addonBuild, { recursive: true })
run('cmake', ['-S', join(repoRoot, 'ime', 'linux'), '-B', addonBuild, '-DCMAKE_BUILD_TYPE=Release'], repoRoot)
run('cmake', ['--build', addonBuild, '-j', '2'], repoRoot)

await rm(root, { recursive: true, force: true })
await stageCommonImePayload(app, repoRoot, { includeDarwinProfiles: false })

const binaries = nativeBinaryNames('linux')
const releaseDir = join(rustRoot, 'target', 'release')
await stageNativeBinary(join(releaseDir, binaries.helper), app, binaries.helper)
await stageNativeBinary(join(releaseDir, binaries.engine), app, binaries.engine)
const libraryCandidates = []
if (libDir !== undefined) libraryCandidates.push(resolve(libDir))
const envLibDir = process.env.DSH_SHERPA_LIB_DIR?.trim()
if (envLibDir !== undefined && envLibDir.length > 0) libraryCandidates.push(resolve(envLibDir))
libraryCandidates.push(join(repoRoot, 'bin', 'linux-x64'))
const resolvedLibDir = resolveNativeLibraryDir('linux', libraryCandidates)
await copyNativeLibraries(app, resolvedLibDir, 'linux')

const addonLibrary = join(addonBuild, 'libdshspeechime.so')
if (!existsSync(addonLibrary)) throw new Error(`fcitx5 addon was not built at ${addonLibrary}`)
await mkdir(join(root, 'usr', 'lib', 'fcitx5'), { recursive: true })
await cp(addonLibrary, join(root, 'usr', 'lib', 'fcitx5', 'libdshspeechime.so'))
const overlayBinary = join(addonBuild, 'dsh-speech-ime-overlay')
if (!existsSync(overlayBinary)) throw new Error(`floating overlay was not built at ${overlayBinary}`)
await mkdir(join(root, 'usr', 'bin'), { recursive: true })
await cp(overlayBinary, join(root, 'usr', 'bin', 'dsh-speech-ime-overlay'))
await symlink('../lib/dsh-speech-ime/dsh-speech-ime-helper', join(root, 'usr', 'bin', 'dsh-speech-ime-helper'))
await mkdir(join(root, 'usr', 'share', 'fcitx5', 'addon'), { recursive: true })
await cp(join(repoRoot, 'ime', 'linux', 'data', 'dshspeechime.conf'), join(root, 'usr', 'share', 'fcitx5', 'addon', 'dshspeechime.conf'))
await mkdir(join(root, 'usr', 'share', 'fcitx5', 'inputmethod'), { recursive: true })
await cp(join(repoRoot, 'ime', 'linux', 'data', 'dshspeechime-im.conf'), join(root, 'usr', 'share', 'fcitx5', 'inputmethod', 'dshspeechime-im.conf'))
await mkdir(join(root, 'usr', 'share', 'applications'), { recursive: true })
await cp(join(repoRoot, 'ime', 'linux', 'data', 'dsh-speech-ime-settings.desktop'), join(root, 'usr', 'share', 'applications', 'dsh-speech-ime-settings.desktop'))
await cp(join(repoRoot, 'ime', 'linux', 'data', 'dsh-speech-ime-overlay.desktop'), join(root, 'usr', 'share', 'applications', 'dsh-speech-ime-overlay.desktop'))
await mkdir(join(root, 'usr', 'share', 'dsh-speech-ime', 'ibus'), { recursive: true })
await cp(join(repoRoot, 'ime', 'linux', 'ibus', 'dsh_speech_ime.py'), join(root, 'usr', 'share', 'dsh-speech-ime', 'ibus', 'dsh_speech_ime.py'))
await cp(join(repoRoot, 'ime', 'linux', 'ibus', 'README.md'), join(root, 'usr', 'share', 'dsh-speech-ime', 'ibus', 'README.md'))
await mkdir(join(root, 'usr', 'share', 'ibus', 'component'), { recursive: true })
await cp(join(repoRoot, 'ime', 'linux', 'ibus', 'dsh-speech-ime.xml'), join(root, 'usr', 'share', 'ibus', 'component', 'dsh-speech-ime.xml'))
await normalizeTreeModes(root)
await writeFile(join(output, 'manifest.json'), `${JSON.stringify({
  builtAt: new Date().toISOString(),
  helper: 'usr/lib/dsh-speech-ime/dsh-speech-ime-helper',
  helperSymlink: 'usr/bin/dsh-speech-ime-helper',
  engine: 'usr/lib/dsh-speech-ime/dsh-speech-engine',
  libraries: [...nativeLibraryNames('linux')],
  addon: 'libdshspeechime.so',
  files: [
    'usr/lib/fcitx5/libdshspeechime.so',
    'usr/share/fcitx5/addon/dshspeechime.conf',
    'usr/share/fcitx5/inputmethod/dshspeechime-im.conf',
    'usr/share/applications/dsh-speech-ime-settings.desktop',
    'usr/share/applications/dsh-speech-ime-overlay.desktop',
    'usr/bin/dsh-speech-ime-overlay',
    'usr/bin/dsh-speech-ime-helper',
    'usr/lib/dsh-speech-ime/dsh-speech-ime-helper',
    'usr/lib/dsh-speech-ime/dsh-speech-engine',
    ...nativeLibraryNames('linux').map((name) => `usr/lib/dsh-speech-ime/${name}`),
    'usr/lib/dsh-speech-ime/ime/settings-web/index.html',
    'usr/lib/dsh-speech-ime/ime/settings-web/app.js',
    'usr/lib/dsh-speech-ime/ime/settings-web/style.css',
    'usr/lib/dsh-speech-ime/ime/shared/ui-spec.json',
    'usr/lib/dsh-speech-ime/runtime/assets.json',
    'usr/share/ibus/component/dsh-speech-ime.xml',
    'usr/share/dsh-speech-ime/ibus/dsh_speech_ime.py',
  ],
}, null, 2)}\n`, 'utf8')
process.stdout.write(`Linux IME payload written to ${root}\n`)
process.stdout.write(`Native helper: ${binaries.helper}, engine: ${binaries.engine}, libraries from ${resolvedLibDir}\n`)
