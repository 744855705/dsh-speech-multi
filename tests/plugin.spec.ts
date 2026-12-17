import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { Context } from '@deepseek-ai/cordis'
import { Config } from '../src/config.ts'
import { apply } from '../src/index.ts'
import { findProviderDescriptor, type ResolvedProvider, type VisibleProviders } from '../src/engine/catalog.ts'
import { sharedConfigPath } from '../src/engine/shared-config.ts'
import { reserveVram } from '../src/engine/gpu-ledger.ts'
import { readSelections, selectionHolders, setSelection } from '../src/engine/selection.ts'
import { SelectionSync } from '../src/plugin/selection-sync.ts'
import type { EngineSpeechProvider } from '../src/plugin/engine-provider.ts'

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

describe('plugin apply with the shared catalog', () => {
  it('registers only visible providers, writes shared config, and leaves hidden providers out', async () => {
    const dir = await tempDir()
    const speech = new FakeSpeech()
    const { ctx, cleanup } = fakeContext(speech)
    const cfg = Config({
      dataRoot: dir,
      lockFile: join(dir, 'lock.json'),
      gpuEnabled: false,
      mimoEnabled: false,
    }) as unknown as never
    apply(ctx, cfg)
    await new Promise((resolve) => setTimeout(resolve, 30))
    const ids = speech.registrations.map((registration) => (registration as { info: { id: string } }).info.id)
    expect(ids).toEqual(['multi-xasr'])
    const file = JSON.parse(await readFile(sharedConfigPath(dir), 'utf8')) as Record<string, unknown>
    expect(file.schemaVersion).toBe(1)
    expect(file.gpuEnabled).toBe(false)
    await cleanup()
  })
})

class FakeProvider {
  readonly unavailable: Array<string | undefined> = []
  setUnavailable(message: string | undefined): void {
    this.unavailable.push(message)
  }

  async unloadExisting(): Promise<void> {}
}

describe('selection sync', () => {
  it('holds the selected provider, marks a GPU provider unavailable when its pre-check fails, and clears on the next switch', async () => {
    const dir = await tempDir()
    const speech = new FakeSpeech()
    const { ctx } = fakeContext(speech)
    const cpu = findProviderDescriptor('multi-xasr')
    const gpu = findProviderDescriptor('multi-gpu-qwen3-1.7b-bf16')
    if (cpu === undefined || gpu === undefined) throw new Error('missing descriptors')
    const device = { backend: 'hip', name: 'fake', vramBytes: 24_000_000_000, capabilities: { integerDotProduct: true } } as const
    const cpuResolved: ResolvedProvider = { descriptor: cpu }
    const gpuResolved: ResolvedProvider = { descriptor: gpu, device, capabilities: device.capabilities }
    const visible: VisibleProviders = {
      all: [gpuResolved, cpuResolved],
      byId: new Map([[cpu.id, cpuResolved], [gpu.id, gpuResolved]]),
      defaultImeProviderId: cpu.id,
      tier: 'large',
      maxRecordingSeconds: 300,
    }
    const providers = new Map<string, EngineSpeechProvider>()
    const cpuFake = new FakeProvider()
    const gpuFake = new FakeProvider()
    providers.set(cpu.id, cpuFake as unknown as EngineSpeechProvider)
    providers.set(gpu.id, gpuFake as unknown as EngineSpeechProvider)
    const config = Config({ dataRoot: dir, gpuEnabled: true, mimoEnabled: false }) as unknown as never
    // Another client holds 20 GB; the Qwen model needs 4.63 GB of the 24 GB device and cannot fit.
    const reservation = await reserveVram(dir, { providerId: 'held-model', bytes: 20_000_000_000, capacityBytes: 24_000_000_000 })
    await setSelection(dir, 'ime-other', 'ime', 'held-model')
    const sync = new SelectionSync(ctx, config, visible, providers, 'plugin-test')
    sync.start()
    await new Promise((resolve) => setTimeout(resolve, 30))
    speech.set(gpu.id)
    await new Promise((resolve) => setTimeout(resolve, 60))
    expect(gpuFake.unavailable.filter((value) => value !== undefined).length).toBeGreaterThan(0)
    expect(gpuFake.unavailable.at(-1)).toContain('insufficient GPU memory')
    expect((await selectionHolders(dir, gpu.id)).map((entry) => entry.clientId)).toEqual(['plugin-test'])
    speech.set(cpu.id)
    await new Promise((resolve) => setTimeout(resolve, 60))
    expect(cpuFake.unavailable).toContain(undefined)
    expect((await selectionHolders(dir, cpu.id)).map((entry) => entry.clientId)).toEqual(['plugin-test'])
    expect((await readSelections(dir)).filter((entry) => entry.clientId === 'plugin-test').map((entry) => entry.providerId))
      .toEqual([cpu.id])
    await sync.dispose()
    expect((await readSelections(dir)).filter((entry) => entry.clientId === 'plugin-test')).toEqual([])
    await reservation.release()
  })
})
