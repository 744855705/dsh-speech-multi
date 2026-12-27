/**
 * IME packaging contract tests.
 *
 * The native Rust helper and engine embed the settings page and UI spec at compile time; the
 * shared staging module (ime/scripts/package-common.mjs) still lays out the shared assets, the
 * license documents and the macOS-only Bluetooth profile, while the three platform builders
 * stage the native binaries with their sherpa-onnx/ONNX Runtime libraries and no Node runtime.
 */
import { afterAll, describe, expect, it } from 'vitest'
import { existsSync } from 'node:fs'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  NATIVE_LIBRARIES,
  REQUIRED_IME_SHARED_FILES,
  nativeBinaryNames,
  stageCommonImePayload,
} from '../ime/scripts/package-common.mjs'

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const tempDirs: string[] = []
afterAll(async () => {
  await Promise.all(tempDirs.splice(0).map(directory => rm(directory, { recursive: true, force: true })))
})
async function tempDir(prefix: string): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), prefix))
  tempDirs.push(directory)
  return directory
}

const DARWIN_PROFILE = join('profiles', 'bluetooth-logging.mobileconfig')

describe('IME packaging contract', () => {
  it('keeps the published plugin package strictly IME-free', async () => {
    const manifest = JSON.parse(await readFile(join(repoRoot, 'package.json'), 'utf8')) as {
      readonly name?: string
      readonly files?: readonly string[]
    }
    expect(manifest.name).toBe('dsh-speech-multi')
    const files = manifest.files ?? []
    expect(files.length).toBeGreaterThan(0)
    for (const entry of files) {
      expect(entry, 'package.json files must not ship IME sources: ' + entry).not.toMatch(/^(ime|docs|\.tasks)(\/|$)/u)
    }
  })

  it('stages shared assets and gates the macOS profile with includeDarwinProfiles', async () => {
    const portableDir = await tempDir('ime-payload-portable-')
    await stageCommonImePayload(portableDir, repoRoot, { includeDarwinProfiles: false })
    for (const rel of REQUIRED_IME_SHARED_FILES) {
      expect(existsSync(join(portableDir, rel)), 'missing ' + rel).toBe(true)
    }
    expect(existsSync(join(portableDir, 'LICENSE'))).toBe(true)
    expect(existsSync(join(portableDir, 'NOTICE'))).toBe(true)
    expect(existsSync(join(portableDir, 'THIRD_PARTY_NOTICES.md'))).toBe(true)
    expect(existsSync(join(portableDir, DARWIN_PROFILE)), 'the macOS-only profile leaked into a portable payload').toBe(false)
    expect(existsSync(join(portableDir, 'node_modules'))).toBe(false)
    expect(existsSync(join(portableDir, 'ime', 'helper', 'entry.js'))).toBe(false)

    const darwinDir = await tempDir('ime-payload-darwin-')
    await stageCommonImePayload(darwinDir, repoRoot, { includeDarwinProfiles: true })
    for (const rel of REQUIRED_IME_SHARED_FILES) {
      expect(existsSync(join(darwinDir, rel)), 'missing ' + rel).toBe(true)
    }
    expect(existsSync(join(darwinDir, DARWIN_PROFILE)), 'darwin payload must ship the Bluetooth profile').toBe(true)
  }, 120_000)

  it('fails loudly when a required payload file is missing', async () => {
    const brokenDir = await tempDir('ime-payload-broken-')
    await expect(
      stageCommonImePayload(brokenDir, repoRoot, {
        includeDarwinProfiles: false,
        extraRequiredFiles: ['src/does-not-exist.js'],
      }),
    ).rejects.toThrow(/incomplete IME payload/u)
  }, 120_000)

  it('stages native Rust binaries and libraries with no embedded Node in any builder', async () => {
    for (const platform of ['linux', 'darwin', 'win32'] as const) {
      const names = nativeBinaryNames(platform)
      expect(names.helper).toContain('dsh-speech-ime-helper')
      expect(names.engine).toContain('dsh-speech-engine')
      expect(NATIVE_LIBRARIES[platform].some(name => name.includes('sherpa-onnx-c-api'))).toBe(true)
      expect(NATIVE_LIBRARIES[platform].some(name => name.includes('onnxruntime'))).toBe(true)
    }
    const linux = await readFile(join(repoRoot, 'ime', 'build-linux-package.mjs'), 'utf8')
    const windows = await readFile(join(repoRoot, 'ime', 'build-windows-package.mjs'), 'utf8')
    const macos = await readFile(join(repoRoot, 'ime', 'build-macos-package.mjs'), 'utf8')
    for (const [name, builder] of [['linux', linux], ['windows', windows], ['macos', macos]] as const) {
      expect(builder, name + ' must build the Rust helper').toContain('dsh-speech-ime-helper')
      expect(builder, name + ' must stage the Rust engine').toContain('dsh-speech-engine')
      expect(builder, name + ' must not use the legacy compiled output').not.toContain('ime/dist/imelib')
      expect(builder, name + ' must not run the retired IME TypeScript build').not.toContain("'build:ime'")
    }
    expect(linux).toContain('symlink')
    expect(windows).not.toContain('node.exe')
    expect(windows).not.toContain('copyPackageClosure')
    expect(windows).not.toContain('wasapi-recorder')
    expect(windows).not.toContain('install-cleanup')
    expect(macos).toContain('lipo')
    expect(macos).not.toContain('copyPackageClosure')
    expect(macos).not.toContain('node-x64')
    expect(macos).not.toContain('node-arm64')
  })
})
