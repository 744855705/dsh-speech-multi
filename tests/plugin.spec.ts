import { afterEach, describe, expect, it } from 'vitest'
import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { Context } from '@deepseek-ai/cordis'
import { Config } from '../src/config.ts'
import { resolveEngineBinary } from '../src/engine/binary.ts'
import { sharedConfigPath, writeSharedConfigSync } from '../src/engine/shared-config.ts'
import { apply } from '../src/index.ts'
import type { EngineSpeechProvider, ResolvedProvider, VisibleProviders } from '../src/plugin/engine-provider.ts'
import { SelectionSync } from '../src/plugin/selection-sync.ts'

const dirs: string[] = []
afterEach(async () => {
  await Promise.all(dirs.splice(0).map(async (dir) => {
    await rm(dir, { recursive: true, force: true })
  }))
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-plugin-'))
  dirs.push(dir)
  return dir
}

async function waitFor(condition: () => boolean | Promise<boolean>, timeoutMs = 5_000): Promise<void> {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    if (await condition()) return
    await new Promise((resolve) => setTimeout(resolve, 25))
  }
  throw new Error('timed out waiting for condition')
}

function engineJson(args: readonly string[]): unknown {
  const env = { ...process.env }
  const output = execFileSync(resolveEngineBinary({ env }), [...args], { encoding: 'utf8', env })
  return JSON.parse(output) as unknown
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

interface Snapshot {
  readonly selection: { readonly providerId: string }
}

class FakeSpeech {
  readonly registrations: unknown[] = []
  private current: Snapshot = { selection: { providerId: 'multi-xasr' } }
  private waiters: Array<() => void> = []
  private readonly queue: Snapshot[] = []

  snapshot(): Snapshot {
    return { selection: { ...this.current.selection } }
  }

  set(providerId: string): void {
    this.current = { selection: { providerId } }
    this.queue.push(this.snapshot())
    for (const wake of this.waiters.splice(0)) wake()
  }

  async *follow(signal: AbortSignal): AsyncIterable<Snapshot> {
    yield this.snapshot()
    while (!signal.aborted) {
      if (this.queue.length > 0) {
        yield this.queue.shift() as Snapshot
        continue
      }
      await new Promise<void>((resolve) => {
        this.waiters.push(resolve)
        signal.addEventListener('abort', resolve, { once: true })
      })
    }
  }

  register(provider: unknown): () => Promise<void> {
    this.registrations.push(provider)
    return async () => undefined
  }
}

function fakeContext(speech: FakeSpeech): { ctx: Context; cleanup: () => Promise<void> } {
  let cleanup: () => Promise<void> = async () => undefined
  const ctx = {
    logger: { info: () => {}, warn: () => {}, debug: () => {} },
    speechToText: speech,
    subprocess: { spawn: () => { throw new Error('unexpected spawn') } },
    effect: (callback: () => unknown) => {
      const result = callback()
      if (typeof result === 'function') cleanup = result as () => Promise<void>
    },
  } as unknown as Context
  return { ctx, cleanup: async () => await cleanup() }
}

describe('plugin apply with the native catalog', () => {
  it('registers only visible providers, writes shared config, and inspects the model on disk', async () => {
    const dir = await tempDir()
    const modelRoot = join(dir, 'sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03')
    await mkdir(modelRoot, { recursive: true })
    await writeFile(join(modelRoot, 'tokens.txt'), 'tokens')
    const speech = new FakeSpeech()
    const { ctx, cleanup } = fakeContext(speech)
    const cfg = Config({
      dataRoot: dir,
      lockFile: join(dir, 'lock.json'),
      gpuEnabled: false,
      mimoEnabled: false,
    }) as unknown as never
    apply(ctx, cfg)
    await waitFor(() => speech.registrations.length === 1)
    const ids = speech.registrations.map((registration) => (registration as { info: { id: string } }).info.id)
    expect(ids).toEqual(['multi-xasr'])
    const file = JSON.parse(await readFile(sharedConfigPath(dir), 'utf8')) as Record<string, unknown>
    expect(file.schemaVersion).toBe(1)
    expect(file.gpuEnabled).toBe(false)
    const registration = speech.registrations[0] as { preparation: { snapshot(): { phase: string } } }
    await waitFor(() => registration.preparation.snapshot().phase === 'standby')
    await cleanup()
  })
})

class FakeProvider {
  readonly unavailable: Array<string | undefined> = []
  readonly disconnected: number[] = []
  setUnavailable(message: string | undefined): void {
    this.unavailable.push(message)
  }

  setRecheckHandler(_handler: (() => Promise<void>) | undefined): void {}

  disconnect(): void {
    this.disconnected.push(1)
  }

  async unloadExisting(): Promise<void> {}
}

describe('selection sync', () => {
  it('holds the selected provider, marks a failed selection unavailable, and releases on dispose', async () => {
    const dir = await tempDir()
    writeSharedConfigSync(Config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false }) as unknown as Parameters<typeof writeSharedConfigSync>[0])
    const catalog = engineJson(['catalog', '--data-root', dir]) as {
      tier: string
      maxRecordingSeconds: number
      all: ResolvedProvider[]
    }
    const cpu = catalog.all.find((entry) => entry.descriptor.id === 'multi-xasr')
    if (cpu === undefined) throw new Error('missing cpu provider')
    const ghost: ResolvedProvider = {
      descriptor: { ...cpu.descriptor, id: 'multi-ghost', displayName: 'Ghost' },
      info: cpu.info,
    }
    const visible: VisibleProviders = {
      all: [cpu, ghost],
      byId: new Map([[cpu.descriptor.id, cpu], ['multi-ghost', ghost]]),
      defaultImeProviderId: cpu.descriptor.id,
      tier: catalog.tier,
      maxRecordingSeconds: catalog.maxRecordingSeconds,
    }
    const providers = new Map<string, EngineSpeechProvider>()
    const cpuFake = new FakeProvider()
    const ghostFake = new FakeProvider()
    providers.set(cpu.descriptor.id, cpuFake as unknown as EngineSpeechProvider)
    providers.set('multi-ghost', ghostFake as unknown as EngineSpeechProvider)
    const config = Config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false }) as unknown as never
    const speech = new FakeSpeech()
    const { ctx } = fakeContext(speech)
    const sync = new SelectionSync(ctx, config, visible, providers, 'plugin-test')
    sync.start()
    await waitFor(() => readSelections(dir).some((entry) => entry.clientId === 'plugin-test' && entry.providerId === 'multi-xasr'))
    speech.set('multi-ghost')
    await waitFor(() => ghostFake.unavailable.some((value) => value !== undefined && value.includes('not available')))
    expect(ghostFake.unavailable.at(-1)).toContain('not available')
    cpuFake.unavailable.length = 0
    speech.set('multi-xasr')
    await waitFor(() => cpuFake.unavailable.includes(undefined))
    await waitFor(() => readSelections(dir).some((entry) => entry.clientId === 'plugin-test' && entry.providerId === 'multi-xasr'))
    speech.set('unknown-provider')
    await waitFor(() => readSelections(dir).filter((entry) => entry.clientId === 'plugin-test').length === 0)
    await sync.dispose()
    expect(readSelections(dir).filter((entry) => entry.clientId === 'plugin-test')).toEqual([])
  })
})
