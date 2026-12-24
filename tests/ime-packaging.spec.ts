/**
 * IME packaging contract tests for G001-T04 (Phase 4).
 *
 * The acceptance referee under .tasks/G001-three-platform-ime-alignment/G001-T04-* re-runs this
 * suite. It proves the plugin package stays IME-free and that the shared staging module
 * (ime/scripts/package-common.mjs) really produces the payload every platform installer expects,
 * that the macOS Bluetooth profile is gated by includeDarwinProfiles, and that a missing engine
 * entry fails loudly instead of producing a silently broken payload.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { execFileSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { REQUIRED_IME_ENGINE_FILES, stageCommonImePayload } from '../ime/scripts/package-common.mjs'

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const compiledPayload = join(repoRoot, 'ime', 'dist', 'imelib')
/**
 * REQUIRED_IME_ENGINE_FILES is relative to `<app>/lib`; the staging module copies
 * `runtime/assets.json` there straight from the repository root, so only the tsc output
 * has to come from `ime/dist/imelib`.
 */
const COMPILED_SENTINELS = ['src/engine/backend.js', 'src/engine/backend-entry.js', 'ime/helper/entry.js']
const hasCompiledPayload = (): boolean => COMPILED_SENTINELS.every(rel => existsSync(join(compiledPayload, rel)))

const tempDirs: string[] = []
afterAll(async () => {
  await Promise.all(tempDirs.splice(0).map(directory => rm(directory, { recursive: true, force: true })))
})

async function tempDir(prefix: string): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), prefix))
  tempDirs.push(directory)
  return directory
}

const DARWIN_PROFILE = join(
  'lib', 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles', 'bluetooth-logging.mobileconfig',
)

beforeAll(() => {
  if (!hasCompiledPayload()) {
    // The staging module copies the compiled helper/engine tree; make the suite self-sufficient
    // on a checkout where pnpm build:ime has not run yet.
    execFileSync('pnpm', ['build:ime'], { cwd: repoRoot, stdio: 'pipe' })
  }
  expect(hasCompiledPayload(), 'ime/dist/imelib is incomplete after pnpm build:ime').toBe(true)
}, 600_000)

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

  it('stages every required payload file and gates macOS profiles with includeDarwinProfiles', async () => {
    const portableDir = await tempDir('ime-payload-portable-')
    await stageCommonImePayload(portableDir, repoRoot, { includeDarwinProfiles: false })
    for (const rel of REQUIRED_IME_ENGINE_FILES) {
      expect(existsSync(join(portableDir, 'lib', rel)), 'missing app/lib/' + rel).toBe(true)
    }
    expect(existsSync(join(portableDir, 'ime', 'shared', 'ui-spec.json'))).toBe(true)
    expect(existsSync(join(portableDir, 'lib', 'ime', 'shared', 'ui-spec.json'))).toBe(true)
    expect(existsSync(join(portableDir, 'ime', 'settings-web', 'index.html'))).toBe(true)
    expect(existsSync(join(portableDir, 'package.json'))).toBe(true)
    expect(existsSync(join(portableDir, DARWIN_PROFILE)), 'the macOS-only profile leaked into a portable payload').toBe(false)

    const darwinDir = await tempDir('ime-payload-darwin-')
    await stageCommonImePayload(darwinDir, repoRoot, { includeDarwinProfiles: true })
    for (const rel of REQUIRED_IME_ENGINE_FILES) {
      expect(existsSync(join(darwinDir, 'lib', rel)), 'missing app/lib/' + rel).toBe(true)
    }
    expect(existsSync(join(darwinDir, DARWIN_PROFILE)), 'darwin payload must ship the Bluetooth profile').toBe(true)
  }, 120_000)

  it('fails loudly when a required engine file is missing from the payload', async () => {
    const brokenDir = await tempDir('ime-payload-broken-')
    await expect(
      stageCommonImePayload(brokenDir, repoRoot, {
        includeDarwinProfiles: false,
        extraRequiredLibFiles: ['src/does-not-exist.js'],
      }),
    ).rejects.toThrow(/incomplete IME payload/u)
  }, 120_000)
})

