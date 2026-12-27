/**
 * Shared IME packaging utilities for Linux, Windows, and macOS staging builders.
 *
 * The Rust IME helper and engine embed the Web settings center, UI spec and runtime manifest, so
 * the shared payload only carries the files the installers still lay out on disk: the settings-web
 * copy, the canonical UI spec, the runtime manifest, the license documents and the macOS Bluetooth
 * logging profile. Native binaries and their sherpa-onnx/ONNX Runtime shared libraries are staged
 * from whatever cargo build the platform builder produced; nothing here embeds Node.
 */
import { cp, mkdir } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { join } from 'node:path'

/** Shared files that must exist under `<appDir>` in every packaged IME payload. */
export const REQUIRED_IME_SHARED_FILES = [
  'ime/settings-web/index.html',
  'ime/settings-web/app.js',
  'ime/settings-web/style.css',
  'ime/shared/ui-spec.json',
  'runtime/assets.json',
]

/** Platform-specific shared library names expected next to the native binaries. */
export const NATIVE_LIBRARIES = {
  linux: ['libsherpa-onnx-c-api.so', 'libonnxruntime.so'],
  darwin: ['libsherpa-onnx-c-api.dylib', 'libonnxruntime.dylib'],
  win32: ['sherpa-onnx-c-api.dll', 'onnxruntime.dll'],
}

/** Native executable names for a platform, matching the Rust bin target names. */
export function nativeBinaryNames(platform) {
  const suffix = platform === 'win32' ? '.exe' : ''
  return { helper: `dsh-speech-ime-helper${suffix}`, engine: `dsh-speech-engine${suffix}` }
}

/** Shared library names for a platform; throws for an unsupported platform. */
export function nativeLibraryNames(platform) {
  const names = NATIVE_LIBRARIES[platform]
  if (names === undefined) throw new Error(`unsupported native library platform ${platform}`)
  return names
}

/**
 * Resolve the directory holding the sherpa-onnx C API and ONNX Runtime libraries.
 * Candidates are tried in order; the error names the platform and the missing files.
 */
export function resolveNativeLibraryDir(platform, candidates) {
  const names = nativeLibraryNames(platform)
  for (const candidate of candidates) {
    if (candidate === undefined || candidate === null || candidate === '') continue
    if (names.every((name) => existsSync(join(candidate, name)))) return candidate
  }
  throw new Error(
    `could not find ${names.join(' and ')} for ${platform}; `
    + 'pass --lib-dir <dir> or set DSH_SHERPA_LIB_DIR',
  )
}

/** Copy the sherpa-onnx and ONNX Runtime shared libraries next to the native binaries. */
export async function copyNativeLibraries(targetDir, sourceDir, platform) {
  await mkdir(targetDir, { recursive: true })
  for (const name of nativeLibraryNames(platform)) {
    const source = join(sourceDir, name)
    if (!existsSync(source)) throw new Error(`missing native library ${source}`)
    await cp(source, join(targetDir, name), { dereference: true })
  }
}

/** Copy one cargo-built native binary into the payload and fail loudly when it is absent. */
export async function stageNativeBinary(source, targetDir, name) {
  if (!existsSync(source)) throw new Error(`missing native binary ${source}; run cargo build first`)
  await mkdir(targetDir, { recursive: true })
  await cp(source, join(targetDir, name), { dereference: true })
}

/**
 * Copy shared Web settings assets, UI spec, runtime manifest, license documents and (on macOS)
 * the Bluetooth profile into `<appDir>`, then validate every required file is present. The macOS
 * profile lands in `profiles/` because the helper resolves it next to its own executable.
 */
export async function stageCommonImePayload(appDir, repoRoot, options = {}) {
  const { includeDarwinProfiles = false, extraRequiredFiles = [] } = options
  await mkdir(appDir, { recursive: true })
  await cp(join(repoRoot, 'ime', 'settings-web'), join(appDir, 'ime', 'settings-web'), {
    recursive: true,
    dereference: true,
  })
  await mkdir(join(appDir, 'ime', 'shared'), { recursive: true })
  await cp(join(repoRoot, 'ime', 'shared', 'ui-spec.json'), join(appDir, 'ime', 'shared', 'ui-spec.json'))
  await mkdir(join(appDir, 'runtime'), { recursive: true })
  await cp(join(repoRoot, 'runtime', 'assets.json'), join(appDir, 'runtime', 'assets.json'))
  for (const doc of ['LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md']) {
    if (existsSync(join(repoRoot, doc))) await cp(join(repoRoot, doc), join(appDir, doc))
  }
  if (includeDarwinProfiles) {
    await mkdir(join(appDir, 'profiles'), { recursive: true })
    await cp(
      join(repoRoot, 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles', 'bluetooth-logging.mobileconfig'),
      join(appDir, 'profiles', 'bluetooth-logging.mobileconfig'),
    )
  }
  const required = [...REQUIRED_IME_SHARED_FILES, ...extraRequiredFiles]
  for (const rel of required) {
    if (!existsSync(join(appDir, rel))) throw new Error(`incomplete IME payload: missing ${rel}`)
  }
}
