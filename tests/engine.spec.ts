import { afterEach, describe, expect, it } from 'vitest'
import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Config } from '../src/config.ts'
import { resolveEngineBinary } from '../src/engine/binary.ts'
import { writeSharedConfigSync } from '../src/engine/shared-config.ts'

const created: string[] = []
afterEach(async () => {
  await Promise.all(created.splice(0).map(async (dir) => {
    await rm(dir, { recursive: true, force: true })
  }))
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-engine-'))
  created.push(dir)
  return dir
}

function engine(args: readonly string[]): unknown {
  const env = { ...process.env }
  const output = execFileSync(resolveEngineBinary({ env }), [...args], { encoding: 'utf8', env })
  return JSON.parse(output) as unknown
}

function writeConfig(dir: string, overrides: Record<string, unknown> = {}): void {
  const config = Config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false, ...overrides }) as unknown as Parameters<typeof writeSharedConfigSync>[0]
  writeSharedConfigSync(config)
}

interface SelectionEntry {
  readonly clientId: string
  readonly role: string
  readonly providerId: string
}

function readSelections(dir: string): SelectionEntry[] {
  const path = join(dir, 'gpu', 'selections.json')
  if (!existsSync(path)) return []
  const parsed = JSON.parse(readFileSync(path, 'utf8')) as { entries?: SelectionEntry[] }
  return parsed.entries ?? []
}

describe('resolveEngineBinary', () => {
  it('prefers an existing DSH_SPEECH_ENGINE_BIN', async () => {
    const dir = await tempDir()
    const binary = join(dir, 'custom-engine')
    await writeFile(binary, '#!/bin/sh\n')
    expect(resolveEngineBinary({ env: { DSH_SPEECH_ENGINE_BIN: binary }, platform: 'linux', arch: 'x64', packageRoot: join(dir, 'missing') })).toBe(binary)
  })

  it('falls back to the bundled binary and appends .exe on Windows', async () => {
    const dir = await tempDir()
    const linux = join(dir, 'bin', 'linux-x64', 'dsh-speech-engine')
    const windows = join(dir, 'bin', 'win32-x64', 'dsh-speech-engine.exe')
    await mkdir(join(dir, 'bin', 'linux-x64'), { recursive: true })
    await mkdir(join(dir, 'bin', 'win32-x64'), { recursive: true })
    await writeFile(linux, 'binary')
    await writeFile(windows, 'binary')
    expect(resolveEngineBinary({ env: {}, platform: 'linux', arch: 'x64', packageRoot: dir })).toBe(linux)
    expect(resolveEngineBinary({ env: {}, platform: 'win32', arch: 'x64', packageRoot: dir })).toBe(windows)
    expect(resolveEngineBinary({ env: { DSH_SPEECH_ENGINE_BIN: join(dir, 'absent') }, platform: 'linux', arch: 'x64', packageRoot: dir })).toBe(linux)
  })

  it('reports a diagnostic instead of downloading a missing engine', async () => {
    const dir = await tempDir()
    expect(() => resolveEngineBinary({ env: {}, platform: 'linux', arch: 'x64', packageRoot: dir }))
      .toThrow(/never downloads the engine at runtime/u)
    expect(() => resolveEngineBinary({ env: { DSH_SPEECH_ENGINE_BIN: join(dir, 'absent') }, platform: 'linux', arch: 'x64', packageRoot: dir }))
      .toThrow(/bin\/linux-x64\/dsh-speech-engine/u)
  })
})

describe('preparation locks', () => {
  it('lists stale preparation locks and clears only on explicit request', async () => {
    const dir = await tempDir()
    writeConfig(dir)
    await mkdir(join(dir, 'locks'), { recursive: true })
    await writeFile(join(dir, 'locks', 'runtime-llama.lock'), JSON.stringify({
      pid: 2_147_483_600, host: 'other-host', startedAt: 1, token: 'dead', purpose: 'compile',
    }))
    const views = engine(['locks', 'list', '--data-root', dir]) as Array<{ name: string; stale: boolean; purpose?: string }>
    expect(views).toHaveLength(1)
    expect(views[0]?.name).toBe('runtime-llama')
    expect(views[0]?.stale).toBe(true)
    expect(views[0]?.purpose).toBe('compile')
    expect(engine(['locks', 'clear', '--data-root', dir, '--key', 'runtime-llama'])).toEqual({ ok: true, removed: true })
    expect(engine(['locks', 'list', '--data-root', dir])).toEqual([])
    expect(engine(['locks', 'clear', '--data-root', dir, '--key', 'runtime-llama'])).toEqual({ ok: true, removed: false })
  })

  it('rejects lock names that could escape the lock directory', async () => {
    const dir = await tempDir()
    writeConfig(dir)
    const result = spawnSync(resolveEngineBinary(), ['locks', 'clear', '--data-root', dir, '--key', '../escape'], { encoding: 'utf8' })
    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/invalid preparation lock name/u)
  })
})

describe('client selections', () => {
  it('records multi-client holds and releases only the named client', async () => {
    const dir = await tempDir()
    writeConfig(dir)
    const pid = String(process.pid)
    expect(engine(['select', '--data-root', dir, '--client-id', 'plugin-1', '--role', 'plugin', '--provider', 'multi-xasr', '--pid', pid])).toEqual({ ok: true })
    expect(engine(['select', '--data-root', dir, '--client-id', 'ime-1', '--role', 'ime', '--provider', 'multi-xasr', '--pid', pid])).toEqual({ ok: true })
    expect(readSelections(dir).map((entry) => entry.clientId).sort()).toEqual(['ime-1', 'plugin-1'])
    expect(readSelections(dir).every((entry) => entry.providerId === 'multi-xasr')).toBe(true)
    expect(engine(['release-selection', '--data-root', dir, '--client-id', 'plugin-1'])).toEqual({ ok: true })
    expect(readSelections(dir).map((entry) => entry.clientId)).toEqual(['ime-1'])
    expect(engine(['release-selection', '--data-root', dir, '--client-id', 'ime-1'])).toEqual({ ok: true })
    expect(readSelections(dir)).toEqual([])
  })

  it('reports a hidden or unknown provider without recording a hold', async () => {
    const dir = await tempDir()
    writeConfig(dir)
    const hidden = engine(['select', '--data-root', dir, '--client-id', 'plugin-1', '--role', 'plugin', '--provider', 'multi-funasr']) as { ok: boolean; error?: string }
    expect(hidden.ok).toBe(false)
    expect(hidden.error).toMatch(/not available/u)
    const unknown = engine(['select', '--data-root', dir, '--client-id', 'plugin-1', '--role', 'plugin', '--provider', 'multi-ghost']) as { ok: boolean; error?: string }
    expect(unknown.ok).toBe(false)
    expect(unknown.error).toMatch(/not available/u)
    expect(readSelections(dir)).toEqual([])
  })
})

describe('shared GPU memory ledger', () => {
  it('keeps a failed selection hold and explains the insufficient VRAM', async () => {
    const dir = await tempDir()
    writeConfig(dir, { gpuEnabled: true })
    const catalog = engine(['catalog', '--data-root', dir]) as {
      all: Array<{ descriptor: { id: string; requiredBytes?: number }; device?: { vramBytes?: number } }>
    }
    const gpuEntry = catalog.all.find((entry) => (entry.descriptor.requiredBytes ?? 0) > 0)
    if (gpuEntry === undefined) {
      // Hosts without a runnable GPU advertise only CPU providers; the Rust suite covers the ledger math.
      expect(catalog.all.some((entry) => entry.descriptor.id === 'multi-xasr')).toBe(true)
      return
    }
    const capacity = gpuEntry.device?.vramBytes ?? 0
    if (capacity > 0) {
      await mkdir(join(dir, 'gpu'), { recursive: true })
      await writeFile(join(dir, 'gpu', 'vram-ledger.json'), JSON.stringify({
        version: 1,
        entries: [{ id: 'held-reservation', providerId: 'held-model', bytes: capacity, pid: process.pid, startedAt: 1 }],
      }))
    }
    const outcome = engine(['select', '--data-root', dir, '--client-id', 'gpu-client', '--role', 'plugin', '--provider', gpuEntry.descriptor.id, '--pid', String(process.pid)]) as { ok: boolean; error?: string }
    expect(outcome.ok).toBe(false)
    expect(outcome.error).toMatch(/insufficient GPU memory/u)
    expect(outcome.error).toContain(gpuEntry.descriptor.id)
    if (capacity > 0) expect(outcome.error).toContain('held-model')
    expect(readSelections(dir).map((entry) => entry.clientId)).toContain('gpu-client')
    expect(engine(['release-selection', '--data-root', dir, '--client-id', 'gpu-client'])).toEqual({ ok: true })
    expect(readSelections(dir).filter((entry) => entry.clientId === 'gpu-client')).toEqual([])
  })
})
