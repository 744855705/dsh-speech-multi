import { afterEach, describe, expect, it } from 'vitest'
import { existsSync } from 'node:fs'
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Config, type Config as PluginConfig } from '../src/config.ts'
import { ALL_PROVIDERS, findProviderDescriptor, HIDDEN_PROVIDER_IDS, resolveBackendProvider, resolveVisibleProviders } from '../src/engine/catalog.ts'
import { EngineClient } from '../src/engine/client.ts'
import { startBackend } from '../src/engine/backend.ts'
import { readLockFile } from '../src/engine/file-lock.ts'
import { inspectProviderLocal } from '../src/engine/local-inspect.ts'
import { engineEndpoint } from '../src/engine/protocol.ts'
import { readSharedConfig, sharedConfigPath, writeSharedConfig, writeSharedConfigSync } from '../src/engine/shared-config.ts'
import type { GpuDevice } from '../src/gpu/backend.ts'

const dirs: string[] = []
const clients: EngineClient[] = []

afterEach(async () => {
  for (const client of clients.splice(0)) client.close()
  await Promise.all(dirs.splice(0).map(async (dir) => {
    await rm(dir, { recursive: true, force: true })
  }))
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-integration-'))
  dirs.push(dir)
  return dir
}

async function waitFor(condition: () => boolean | Promise<boolean>, timeoutMs = 3_000): Promise<void> {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    if (await condition()) return
    await new Promise((resolve) => setTimeout(resolve, 25))
  }
  throw new Error('timed out waiting for condition')
}

function config(overrides: Record<string, unknown>): PluginConfig {
  return Config(overrides) as unknown as PluginConfig
}

describe('unified provider catalog', () => {
  const device: GpuDevice = {
    backend: 'hip',
    name: 'fake GPU',
    vramBytes: 24_000_000_000,
    capabilities: { integerDotProduct: true },
  }

  it('lists every known provider and marks the four hidden ones once', () => {
    expect(ALL_PROVIDERS.map((provider) => provider.id)).toEqual([
      'multi-xasr', 'multi-funasr',
      'multi-gpu-cohere2-bf16', 'multi-gpu-qwen3-1.7b-bf16',
      'multi-gpu-cohere2-q8', 'multi-gpu-cohere2-q4', 'multi-gpu-qwen3-1.7b-q8',
      'multi-gpu-qwen3-06b-bf16', 'multi-gpu-qwen3-06b-q8',
      'multi-mimo-q8', 'multi-mimo-q6',
      'multi-xasr-q8-cpu', 'multi-xasr-q8-gpu', 'multi-xasr-f16-gpu',
    ])
    expect(ALL_PROVIDERS.filter((provider) => provider.hidden).map((provider) => provider.id).sort())
      .toEqual([...HIDDEN_PROVIDER_IDS].sort())
  })

  it('offers only visible providers and excludes hidden ones from the IME default', () => {
    const cfg = config({ dataRoot: '/data', gpuEnabled: true, mimoEnabled: true })
    const visible = resolveVisibleProviders(cfg, {
      platform: 'linux',
      totalMemoryBytes: 32 * 1024 ** 3,
      detect: () => device,
    })
    const ids = visible.all.map((provider) => provider.descriptor.id)
    expect(ids).toContain('multi-xasr')
    expect(ids).toContain('multi-gpu-qwen3-1.7b-bf16')
    expect(ids).toContain('multi-mimo-q8')
    for (const hidden of HIDDEN_PROVIDER_IDS) expect(ids).not.toContain(hidden)
    expect(visible.defaultImeProviderId).toBe('multi-xasr')
  })

  it('keeps hidden providers unstartable in a backend and does not probe the GPU for an ONNX provider', () => {
    const cfg = config({ dataRoot: '/data', gpuEnabled: true, mimoEnabled: true })
    expect(resolveBackendProvider(cfg, 'multi-funasr', { detect: () => device })).toBeUndefined()
    let probed = false
    expect(resolveBackendProvider(cfg, 'multi-xasr', {
      platform: 'linux',
      detect: () => {
        probed = true
        return device
      },
    })?.provider.descriptor.id).toBe('multi-xasr')
    expect(probed).toBe(false)
  })
})

describe('shared configuration', () => {
  it('writes only machine fields, migrates the plugin settings, and refuses damaged files', async () => {
    const dir = await tempDir()
    const cfg = config({
      dataRoot: dir,
      gpuEnabled: false,
      mimoEnabled: false,
      hotwords: ['custom-term'],
      enabledModels: ['multi-xasr'],
    })
    writeSharedConfigSync(cfg)
    const file = JSON.parse(await readFile(sharedConfigPath(dir), 'utf8')) as Record<string, unknown>
    expect(file.schemaVersion).toBe(1)
    expect(file.dataRoot).toBe(dir)
    expect(file.gpuEnabled).toBe(false)
    expect(file.hotwords).toBeUndefined()
    expect(file.enabledModels).toBeUndefined()
    expect(file.lockFile).toBeUndefined()
    const read = await readSharedConfig(dir)
    expect(read.dataRoot).toBe(dir)
    expect(read.gpuEnabled).toBe(false)
    await expect(readSharedConfig(join(dir, 'missing-root'))).resolves.toMatchObject({ dataRoot: join(dir, 'missing-root') })
    await writeFile(sharedConfigPath(dir), '{bad json')
    await expect(readSharedConfig(dir)).rejects.toThrow(/not valid JSON/u)
    await writeFile(sharedConfigPath(dir), JSON.stringify({ schemaVersion: 99, dataRoot: dir }))
    await expect(readSharedConfig(dir)).rejects.toThrow(/schemaVersion/u)
    await writeSharedConfig(cfg)
    await expect(readSharedConfig(dir)).resolves.toMatchObject({ gpuEnabled: false })
  })
})

describe('disk-only inspection', () => {
  it('reports ready for installed ONNX, GPU, and MiMo files without starting anything', async () => {
    const dir = await tempDir()
    const onnxModel = findProviderDescriptor('multi-xasr')
    if (onnxModel?.model === undefined) throw new Error('missing onnx descriptor')
    await mkdir(join(dir, onnxModel.model.root), { recursive: true })
    await writeFile(join(dir, onnxModel.model.root, 'tokens.txt'), 'tokens')
    const onnx = await inspectProviderLocal(onnxModel, config({ dataRoot: dir }), { descriptor: onnxModel })
    expect(onnx.phase).toBe('standby')

    const gpuModel = findProviderDescriptor('multi-gpu-qwen3-1.7b-bf16')
    if (gpuModel?.gpuSpec === undefined) throw new Error('missing GPU descriptor')
    const gpuLocal = await tempDir()
    await writeFile(join(gpuLocal, gpuModel.gpuSpec.modelFile), 'model')
    await writeFile(join(gpuLocal, gpuModel.gpuSpec.mmprojFile), 'mmproj')
    const gpuBinary = join(gpuLocal, 'llama-server')
    await writeFile(gpuBinary, 'binary')
    const gpu = await inspectProviderLocal(gpuModel, config({ dataRoot: dir, gpuLocalRoot: gpuLocal, gpuBinary }), {
      descriptor: gpuModel,
      device: { backend: 'hip', name: 'fake', vramBytes: 24_000_000_000 },
    })
    expect(gpu.phase).toBe('standby')

    const mimoModel = findProviderDescriptor('multi-mimo-q8')
    if (mimoModel?.mimoSpec === undefined) throw new Error('missing MiMo descriptor')
    const mimoRoot = await tempDir()
    const mimoBinary = join(mimoRoot, 'crispasr')
    await writeFile(mimoBinary, 'binary')
    await writeFile(join(mimoRoot, mimoModel.mimoSpec.mainFile), 'main')
    await writeFile(join(mimoRoot, mimoModel.mimoSpec.tokenizerFile), 'tokenizer')
    const mimo = await inspectProviderLocal(mimoModel, config({ dataRoot: dir, mimoLocalRoot: mimoRoot, mimoBinary }), { descriptor: mimoModel })
    expect(mimo.phase).toBe('ready')
  })
})

describe('provider backend and client', () => {
  it('shares one backend between two clients and survives one client disconnecting', async () => {
    const dir = await tempDir()
    const cfg = config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false, idleTimeoutMs: 4_000 })
    await writeSharedConfig(cfg)
    const first = new EngineClient({ dataRoot: dir, providerId: 'multi-xasr', role: 'test', startTimeoutMs: 15_000 })
    clients.push(first)
    const status = await first.status()
    expect(status.providerId).toBe('multi-xasr')
    expect(status.preparation).toMatchObject({ phase: 'unprepared' })
    const endpoint = engineEndpoint(dir, 'multi-xasr')
    const owner = (await readLockFile(endpoint.lockPath)).owner
    expect(owner?.pid).toBeGreaterThan(0)

    const second = new EngineClient({ dataRoot: dir, providerId: 'multi-xasr', role: 'test', startTimeoutMs: 15_000 })
    clients.push(second)
    await second.status()
    expect((await readLockFile(endpoint.lockPath)).owner?.pid).toBe(owner?.pid)
    first.close()
    expect((await second.status()).providerId).toBe('multi-xasr')
    await second.shutdown()
    clients.splice(clients.indexOf(second), 1)
    await waitFor(() => !existsSync(endpoint.lockPath))
  })

  it('refuses to start a hidden provider backend', async () => {
    const dir = await tempDir()
    await writeSharedConfig(config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false }))
    await expect(startBackend({ dataRoot: dir, providerId: 'multi-funasr' })).rejects.toThrow(/not visible/u)
  })
})
