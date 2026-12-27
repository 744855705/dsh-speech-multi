import { afterEach, describe, expect, it } from 'vitest'
import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Config, type Config as PluginConfig } from '../src/config.ts'
import { resolveEngineBinary } from '../src/engine/binary.ts'
import { EngineClient } from '../src/engine/client.ts'
import { engineEndpoint } from '../src/engine/protocol.ts'
import { readSharedConfig, sharedConfigPath, writeSharedConfig, writeSharedConfigSync } from '../src/engine/shared-config.ts'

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

async function waitFor(condition: () => boolean | Promise<boolean>, timeoutMs = 5_000): Promise<void> {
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

function engineJson(args: readonly string[]): unknown {
  const env = { ...process.env }
  const output = execFileSync(resolveEngineBinary({ env }), [...args], { encoding: 'utf8', env })
  return JSON.parse(output) as unknown
}

describe('unified provider catalog', () => {
  it('lists only visible providers from the native engine and leaves hidden ones out', async () => {
    const dir = await tempDir()
    writeSharedConfigSync(config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false }))
    const catalog = engineJson(['catalog', '--data-root', dir]) as {
      tier: string
      maxRecordingSeconds: number
      defaultImeProviderId?: string
      all: Array<{ descriptor: { id: string; hidden: boolean; kind: string } }>
    }
    const ids = catalog.all.map((entry) => entry.descriptor.id)
    expect(ids).toEqual(['multi-xasr'])
    expect(catalog.all.every((entry) => entry.descriptor.hidden === false)).toBe(true)
    expect(catalog.defaultImeProviderId).toBe('multi-xasr')
    expect(typeof catalog.tier).toBe('string')
    expect(catalog.maxRecordingSeconds).toBeGreaterThan(0)
    for (const hidden of ['multi-funasr', 'multi-xasr-q8-cpu', 'multi-xasr-q8-gpu', 'multi-xasr-f16-gpu']) {
      expect(ids).not.toContain(hidden)
    }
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
    writeSharedConfigSync(config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false }))
    expect(engineJson(['inspect', '--data-root', dir, '--provider', 'multi-xasr'])).toMatchObject({ phase: 'unprepared' })
    const modelRoot = join(dir, 'sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03')
    await mkdir(modelRoot, { recursive: true })
    await writeFile(join(modelRoot, 'tokens.txt'), 'tokens')
    const onnx = engineJson(['inspect', '--data-root', dir, '--provider', 'multi-xasr']) as { phase: string; steps?: unknown[] }
    expect(onnx.phase).toBe('standby')
    expect(onnx.steps).toHaveLength(4)

    const fixture = JSON.parse(await readFile(
      fileURLToPath(new URL('../rust/fixtures/catalog_and_assets.json', import.meta.url)), 'utf8',
    )) as {
      gpu: { models: Array<{ id: string; modelFile: string; mmprojFile: string }> }
      mimo: { models: Array<{ id: string; mainFile: string; tokenizerFile: string }> }
    }
    const gpuSpec = fixture.gpu.models.find((model) => model.id === 'multi-gpu-qwen3-1.7b-bf16') ?? fixture.gpu.models[0]
    if (gpuSpec === undefined) throw new Error('missing GPU fixture')
    const gpuLocal = await tempDir()
    await writeFile(join(gpuLocal, gpuSpec.modelFile), 'model')
    await writeFile(join(gpuLocal, gpuSpec.mmprojFile), 'mmproj')
    const gpuBinary = join(gpuLocal, 'llama-server')
    await writeFile(gpuBinary, 'binary')
    writeSharedConfigSync(config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false, gpuLocalRoot: gpuLocal, gpuBinary }))
    const gpu = engineJson(['inspect', '--data-root', dir, '--provider', gpuSpec.id]) as { phase: string }
    expect(gpu.phase).toBe('standby')

    const mimoSpec = fixture.mimo.models[0]
    if (mimoSpec === undefined) throw new Error('missing MiMo fixture')
    const mimoRoot = await tempDir()
    await writeFile(join(mimoRoot, 'crispasr'), 'binary')
    await writeFile(join(mimoRoot, mimoSpec.mainFile), 'main')
    await writeFile(join(mimoRoot, mimoSpec.tokenizerFile), 'tokenizer')
    writeSharedConfigSync(config({
      dataRoot: dir, gpuEnabled: false, mimoEnabled: false,
      mimoLocalRoot: mimoRoot, mimoBinary: join(mimoRoot, 'crispasr'),
    }))
    const mimo = engineJson(['inspect', '--data-root', dir, '--provider', mimoSpec.id]) as { phase: string }
    expect(mimo.phase).toBe('ready')
  })
})

describe('provider backend and client', () => {
  it('shares one native backend between two clients and survives one client disconnecting', async () => {
    const dir = await tempDir()
    const cfg = config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false, idleTimeoutMs: 4_000 })
    writeSharedConfigSync(cfg)
    const first = new EngineClient({ dataRoot: dir, providerId: 'multi-xasr', role: 'test', startTimeoutMs: 15_000 })
    clients.push(first)
    const status = await first.status()
    expect(status.providerId).toBe('multi-xasr')
    expect(status.preparation).toMatchObject({ phase: 'unprepared' })
    const endpoint = engineEndpoint(dir, 'multi-xasr')
    const owner = (JSON.parse(await readFile(endpoint.lockPath, 'utf8')) as { pid?: number }).pid
    expect(owner).toBeGreaterThan(0)

    const second = new EngineClient({ dataRoot: dir, providerId: 'multi-xasr', role: 'test', startTimeoutMs: 15_000 })
    clients.push(second)
    await second.status()
    expect((JSON.parse(await readFile(endpoint.lockPath, 'utf8')) as { pid?: number }).pid).toBe(owner)
    first.close()
    expect((await second.status()).providerId).toBe('multi-xasr')
    await second.shutdown()
    clients.splice(clients.indexOf(second), 1)
    await waitFor(() => !existsSync(endpoint.lockPath))
  })

  it('serves a second client from the shared engine after the first client closes', async () => {
    const dir = await tempDir()
    const cfg = config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false, idleTimeoutMs: 4_000 })
    writeSharedConfigSync(cfg)
    const endpoint = engineEndpoint(dir, 'multi-xasr')
    const plugin = new EngineClient({
      dataRoot: dir, providerId: 'multi-xasr', role: 'plugin', clientId: 'test:plugin',
      startTimeoutMs: 15_000,
    })
    clients.push(plugin)
    expect((await plugin.status()).providerId).toBe('multi-xasr')
    const owner = (JSON.parse(await readFile(endpoint.lockPath, 'utf8')) as { pid?: number }).pid
    expect(owner).toBeGreaterThan(0)

    const ime = new EngineClient({
      dataRoot: dir, providerId: 'multi-xasr', role: 'ime', clientId: 'test:ime',
      startTimeoutMs: 15_000,
    })
    clients.push(ime)
    expect((await ime.status()).providerId).toBe('multi-xasr')
    expect((JSON.parse(await readFile(endpoint.lockPath, 'utf8')) as { pid?: number }).pid).toBe(owner)

    plugin.close()
    clients.splice(clients.indexOf(plugin), 1)
    expect((await ime.status()).providerId).toBe('multi-xasr')
    expect((JSON.parse(await readFile(endpoint.lockPath, 'utf8')) as { pid?: number }).pid).toBe(owner)

    await ime.shutdown()
    clients.splice(clients.indexOf(ime), 1)
    await waitFor(() => !existsSync(endpoint.lockPath))
  })

  it('refuses to start a hidden provider backend', async () => {
    const dir = await tempDir()
    writeSharedConfigSync(config({ dataRoot: dir, gpuEnabled: false, mimoEnabled: false }))
    const result = spawnSync(resolveEngineBinary(), ['serve', '--data-root', dir, '--provider', 'multi-funasr'], {
      encoding: 'utf8', timeout: 8_000,
    })
    expect(result.status).not.toBe(0)
    expect(result.stderr).toMatch(/not visible/u)
  })
})
