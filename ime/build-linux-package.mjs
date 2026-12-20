#!/usr/bin/env node
/**
 * Build the Linux IME payload: fcitx5 addon + floating overlay + Node helper + bundled Node runtime.
 *
 * This is a staging builder, not an installer. It writes a normal DESTDIR-like tree under
 * `ime/dist/linux/root/usr/...`; `ime/linux/PKGBUILD` packages that tree. It never touches
 * /usr or the user's fcitx5 directories.
 */
import { cp, mkdir, readFile, realpath, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { dirname, join, resolve, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { normalizeTreeModes } from './scripts/package-modes.mjs'

const scriptDirectory = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(scriptDirectory, '..')
const args = process.argv.slice(2)
let output = join(scriptDirectory, 'dist', 'linux')
let skipBuild = false
for (let i = 0; i < args.length; i += 1) {
  if (args[i] === '--output' && args[i + 1] !== undefined) {
    output = resolve(args[i + 1])
    i += 1
  } else if (args[i] === '--skip-build') {
    skipBuild = true
  }
}
const root = join(output, 'root')
const app = join(root, 'usr', 'lib', 'dsh-speech-ime')
const addonBuild = join(output, 'build-addon')

function run(command, argv, cwd) {
  execFileSync(command, argv, { cwd, stdio: 'inherit' })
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

if (!skipBuild) {
  run('pnpm', ['build:ime'], repoRoot)
}
await mkdir(addonBuild, { recursive: true })
run('cmake', ['-S', join(repoRoot, 'ime', 'linux'), '-B', addonBuild, '-DCMAKE_BUILD_TYPE=Release'], repoRoot)
run('cmake', ['--build', addonBuild, '-j', '2'], repoRoot)

await mkdir(app, { recursive: true })
await cp(join(repoRoot, 'ime', 'dist', 'imelib'), join(app, 'lib'), { recursive: true, dereference: true })
await cp(
  join(repoRoot, 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
  join(app, 'lib', 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
  { recursive: true, dereference: true },
)
await cp(join(repoRoot, 'ime', 'settings-web'), join(app, 'ime', 'settings-web'), { recursive: true, dereference: true })
await cp(join(repoRoot, 'runtime'), join(app, 'runtime'), { recursive: true, dereference: true })
// Compiled lib/src/runtime/assets.js resolves ../../runtime/assets.json, which lands at
// app/lib/runtime/assets.json in the installed layout (not app/runtime/assets.json).
await mkdir(join(app, 'lib', 'runtime'), { recursive: true })
await cp(join(repoRoot, 'runtime', 'assets.json'), join(app, 'lib', 'runtime', 'assets.json'))
await cp(join(repoRoot, 'package.json'), join(app, 'package.json'))
for (const doc of ['LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md', 'README.md']) {
  if (existsSync(join(repoRoot, doc))) await cp(join(repoRoot, doc), join(app, doc))
}
const nodePath = await realpath(process.execPath)
await cp(nodePath, join(app, 'node'))
const closure = await copyPackageClosure(['@deepseek-ai/schemastery', 'zod', 'onnxruntime-web', 'sherpa-onnx-node', 'tokenizers'])

const addonLibrary = join(addonBuild, 'libdshspeechime.so')
if (!existsSync(addonLibrary)) throw new Error(`fcitx5 addon was not built at ${addonLibrary}`)
await mkdir(join(root, 'usr', 'lib', 'fcitx5'), { recursive: true })
await cp(addonLibrary, join(root, 'usr', 'lib', 'fcitx5', 'libdshspeechime.so'))
const overlayBinary = join(addonBuild, 'dsh-speech-ime-overlay')
if (!existsSync(overlayBinary)) throw new Error(`floating overlay was not built at ${overlayBinary}`)
await mkdir(join(root, 'usr', 'bin'), { recursive: true })
await cp(overlayBinary, join(root, 'usr', 'bin', 'dsh-speech-ime-overlay'))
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
const wrapper = `#!/bin/sh\nset -eu\nAPP="\${DSH_SPEECH_IME_APP:-/usr/lib/dsh-speech-ime}"\nexec "$APP/node" "$APP/lib/ime/helper/entry.js" "$@"\n`
await mkdir(join(root, 'usr', 'bin'), { recursive: true })
const wrapperPath = join(root, 'usr', 'bin', 'dsh-speech-ime-helper')
await writeFile(wrapperPath, wrapper, { mode: 0o755 })
await normalizeTreeModes(root)
await writeFile(join(output, 'manifest.json'), `${JSON.stringify({
  builtAt: new Date().toISOString(),
  node: nodePath,
  nodeVersion: process.version,
  addon: 'libdshspeechime.so',
  runtimePackages: closure.packages,
  missingOptionalPackages: closure.missing,
  files: [
    'usr/lib/fcitx5/libdshspeechime.so',
    'usr/share/fcitx5/addon/dshspeechime.conf',
    'usr/share/fcitx5/inputmethod/dshspeechime-im.conf',
    'usr/share/applications/dsh-speech-ime-settings.desktop',
    'usr/share/applications/dsh-speech-ime-overlay.desktop',
    'usr/bin/dsh-speech-ime-overlay',
    'usr/bin/dsh-speech-ime-helper',
    'usr/share/ibus/component/dsh-speech-ime.xml',
    'usr/share/dsh-speech-ime/ibus/dsh_speech_ime.py',
    'usr/lib/dsh-speech-ime/node',
    'usr/lib/dsh-speech-ime/lib/ime/helper/entry.js',
    'usr/lib/dsh-speech-ime/ime/settings-web/index.html',
    'usr/lib/dsh-speech-ime/ime/settings-web/app.js',
    'usr/lib/dsh-speech-ime/ime/settings-web/style.css',
    'usr/lib/dsh-speech-ime/runtime/assets.json',
    'usr/lib/dsh-speech-ime/lib/runtime/assets.json',
  ],
}, null, 2)}\n`, 'utf8')
process.stdout.write(`Linux IME payload written to ${root}\n`)
process.stdout.write(`Runtime packages: ${closure.packages.join(', ')}\n`)
if (closure.missing.length > 0) process.stdout.write(`Optional packages not present on this host: ${closure.missing.join(', ')}\n`)
