import { afterEach, describe, expect, it, vi } from 'vitest'
import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer, type Socket } from 'node:net'
import { hostname, tmpdir } from 'node:os'
import { join } from 'node:path'
import type { Context } from '@deepseek-ai/cordis'
import { Config } from '../src/config.ts'
import { resolveEngineBinary } from '../src/engine/binary.ts'
import { buildBackendSpawnOptions, EngineClient } from '../src/engine/client.ts'
import { decodeMessages, ENGINE_PROTOCOL_VERSION, encodeMessage, engineEndpoint, type EngineRequest } from '../src/engine/protocol.ts'
import { writeSharedConfigSync } from '../src/engine/shared-config.ts'
import { EngineSpeechProvider, type ResolvedProvider } from '../src/plugin/engine-provider.ts'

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

describe('engine protocol abort request', () => {
  it('keeps protocol version 1 and encodes an abort request with its target', () => {
    expect(ENGINE_PROTOCOL_VERSION).toBe(1)
    const request: EngineRequest = { type: 'abort', id: 7, target: 3 }
    expect(JSON.parse(encodeMessage(request).trim())).toEqual({ type: 'abort', id: 7, target: 3 })
  })
})

interface FakeConnection {
  readonly token?: string
  readonly clientId?: string
}

async function startFakeBackend(address: string, token: string): Promise<{
  readonly connections: FakeConnection[]
  close(): Promise<void>
}> {
  const connections: FakeConnection[] = []
  const sockets = new Set<Socket>()
  const server = createServer((socket) => {
    sockets.add(socket)
    socket.once('close', () => sockets.delete(socket))
    socket.setEncoding('utf8')
    let buffer = ''
    socket.on('data', (chunk: string) => {
      buffer += chunk
      const decoded = decodeMessages<Record<string, unknown>>(buffer)
      buffer = decoded.rest
      for (const message of decoded.messages) {
        const id = message.id
        if (typeof id !== 'number') continue
        if (message.type === 'hello') {
          connections.push({
            ...(typeof message.token === 'string' ? { token: message.token } : {}),
            ...(typeof message.clientId === 'string' ? { clientId: message.clientId } : {}),
          })
          if (message.token === token && message.protocol === ENGINE_PROTOCOL_VERSION) {
            socket.write(encodeMessage({ type: 'response', id, ok: true, result: { protocol: ENGINE_PROTOCOL_VERSION, providerId: 'multi-xasr', engineVersion: 'test', capabilities: [] } }))
          } else {
            socket.write(encodeMessage({ type: 'response', id, ok: false, error: { message: 'unauthorized', code: 'unauthorized' } }))
          }
        } else if (message.type === 'subscribe') {
          socket.write(encodeMessage({ type: 'response', id, ok: true, result: {} }))
        } else if (message.type === 'status') {
          socket.write(encodeMessage({ type: 'response', id, ok: true, result: { providerId: 'multi-xasr', preparation: { phase: 'standby' }, busy: false, preparing: false } }))
        }
      }
    })
  })
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(address, () => resolve())
  })
  return {
    connections,
    close: async () => {
      for (const socket of sockets) socket.destroy()
      await new Promise<void>((resolve) => server.close(() => resolve()))
    },
  }
}

describe('detached backend spawn options', () => {
  it('builds detached options that ignore stdio, hide the Windows console, and merge env', () => {
    const options = buildBackendSpawnOptions({ DSH_SPEECH_TEST: '1' })
    expect(options.detached).toBe(true)
    expect(options.windowsHide).toBe(true)
    expect(options.stdio).toBe('ignore')
    expect(options.env?.DSH_SPEECH_TEST).toBe('1')
    expect(options.env?.PATH).toBe(process.env.PATH)
  })
})

describe('shared client connection policy', () => {
  it('joins a live endpoint despite a .local case mismatch in the lock host without spawning', async () => {
    const dir = await tempDir()
    const endpoint = engineEndpoint(dir, 'multi-xasr', 'linux')
    await mkdir(join(dir, 'run'), { recursive: true })
    const token = 'peer-token'
    const backend = await startFakeBackend(endpoint.address, token)
    const marker = join(dir, 'spawned.txt')
    const script = join(dir, 'fake-engine.sh')
    await writeFile(script, '#!/bin/sh\necho spawn >> "$SPAWN_MARKER"\nexit 1\n', { mode: 0o755 })
    await writeFile(endpoint.lockPath, JSON.stringify({
      pid: process.pid,
      host: `LOCAL-${hostname().toUpperCase()}.local`,
      token,
      address: endpoint.address,
    }))
    const client = new EngineClient({
      dataRoot: dir, providerId: 'multi-xasr', role: 'test', clientId: 'host-drift-test',
      binaryPath: script, env: { SPAWN_MARKER: marker }, platform: 'linux', startTimeoutMs: 2_000,
    })
    try {
      await client.connect()
      expect(backend.connections).toEqual([{ token, clientId: 'host-drift-test' }])
      expect((await client.status()).providerId).toBe('multi-xasr')
      expect(existsSync(marker)).toBe(false)
    } finally {
      client.close()
      await backend.close()
    }
  })

  it('backs off after a clean backend exit and reports the diagnostic log tail on timeout', async () => {
    const dir = await tempDir()
    const endpoint = engineEndpoint(dir, 'multi-xasr', 'linux')
    await mkdir(join(dir, 'logs'), { recursive: true })
    const counter = join(dir, 'spawns.txt')
    const script = join(dir, 'fake-engine.sh')
    await writeFile(script, [
      '#!/bin/sh',
      'echo spawn >> "$SPAWN_COUNTER"',
      'echo "lock held provider_id=multi-xasr pid=$$ held_pid=4242 held_host=peer.local message=another live engine owns the lock" >> "$SPAWN_LOG"',
      'exit 0',
      '',
    ].join('\n'), { mode: 0o755 })
    const client = new EngineClient({
      dataRoot: dir, providerId: 'multi-xasr', role: 'test', binaryPath: script,
      env: { SPAWN_COUNTER: counter, SPAWN_LOG: endpoint.logPath }, platform: 'linux', startTimeoutMs: 1_500,
    })
    try {
      let failure: unknown
      try {
        await client.status()
      } catch (error) {
        failure = error
      }
      expect(failure).toBeInstanceOf(Error)
      const message = failure instanceof Error ? failure.message : ''
      expect(message).toContain('could not start backend for multi-xasr')
      expect(message).toContain('lock held')
      expect(message).toContain('4242')
      const spawns = (await readFile(counter, 'utf8')).trim().split('\n').filter((line) => line.length > 0)
      expect(spawns.length).toBeGreaterThanOrEqual(1)
      expect(spawns.length).toBeLessThanOrEqual(3)
    } finally {
      client.close()
    }
  }, 10_000)
})

describe('shared engine dispose isolation', () => {
  it('disposes a provider by closing only its client and keeps the shared backend serving peers', async () => {
    const dir = await tempDir()
    writeConfig(dir)
    const catalog = engine(['catalog', '--data-root', dir]) as {
      all: ResolvedProvider[]
      tier: string
      maxRecordingSeconds: number
    }
    const resolved = catalog.all.find((entry) => entry.descriptor.id === 'multi-xasr')
    if (resolved === undefined) throw new Error('missing cpu provider')
    const ctx = { logger: { info: () => {}, warn: () => {}, debug: () => {} } } as unknown as Context
    const config = Config({ dataRoot: dir, lockFile: join(dir, 'lock.json'), gpuEnabled: false, mimoEnabled: false }) as unknown as never
    const closeSpy = vi.spyOn(EngineClient.prototype, 'close')
    const shutdownSpy = vi.spyOn(EngineClient.prototype, 'shutdown')
    const provider = new EngineSpeechProvider(ctx, config, resolved, { role: 'plugin', clientId: 'plugin-dispose-test' })
    const peer = new EngineClient({ dataRoot: dir, providerId: 'multi-xasr', role: 'test', startTimeoutMs: 15_000 })
    try {
      expect((await peer.status()).providerId).toBe('multi-xasr')
      await provider.transcribe({ audio: new Uint8Array(1), language: 'zh' }, new AbortController().signal).catch(() => undefined)
      await provider.dispose()
      expect(closeSpy).toHaveBeenCalled()
      expect(shutdownSpy).not.toHaveBeenCalled()
      const other = new EngineClient({ dataRoot: dir, providerId: 'multi-xasr', role: 'test', startTimeoutMs: 5_000 })
      try {
        expect((await other.status()).providerId).toBe('multi-xasr')
      } finally {
        other.close()
      }
      await peer.shutdown()
    } finally {
      peer.close()
      closeSpy.mockRestore()
      shutdownSpy.mockRestore()
    }
  }, 20_000)
})
