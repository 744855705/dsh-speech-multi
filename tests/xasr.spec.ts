import { afterEach, describe, expect, it } from 'vitest'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { Context } from '@deepseek-ai/cordis'
import { Config as ConfigSchema, type Config } from '../src/config.ts'
import { xasrServerArguments } from '../src/xasr/server.ts'
import { XasrProvider, xasrProviderInfo } from '../src/xasr/provider.ts'
import {
  XASR_LANGUAGES,
  XASR_MODELS,
  runnableXasrGpuModels,
  xasrBinaryPath,
  xasrLanguage,
  xasrModelRoot,
  xasrPaths,
  type XasrModelSpec,
} from '../src/xasr/spec.ts'

const cleanups: string[] = []
afterEach(async () => {
  await Promise.all(cleanups.splice(0).map(async (dir) => await rm(dir, { recursive: true, force: true })))
})

function config(overrides: Record<string, unknown> = {}): Config {
  return ConfigSchema({ dataRoot: '/tmp/xasr-data', ...overrides }) as unknown as Config
}

function context(): Context {
  return { logger: { warn: () => {}, info: () => {}, debug: () => {} } } as unknown as Context
}

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'xasr-provider-'))
  cleanups.push(dir)
  return dir
}

const cpuSpec = XASR_MODELS.find((spec) => spec.id === 'multi-xasr-q8-cpu') as XasrModelSpec
const q8GpuSpec = XASR_MODELS.find((spec) => spec.id === 'multi-xasr-q8-gpu') as XasrModelSpec
const f16GpuSpec = XASR_MODELS.find((spec) => spec.id === 'multi-xasr-f16-gpu') as XasrModelSpec

describe('X-ASR CrispASR providers', () => {
  it('offers Q8_0 on CPU and Q8_0/F16 on GPU with the expected files', () => {
    expect(XASR_MODELS.map((spec) => [spec.id, spec.quant, spec.device, spec.file])).toEqual([
      ['multi-xasr-q8-cpu', 'q8_0', 'cpu', 'x-asr-zh-en-q8_0.gguf'],
      ['multi-xasr-q8-gpu', 'q8_0', 'gpu', 'x-asr-zh-en-q8_0.gguf'],
      ['multi-xasr-f16-gpu', 'f16', 'gpu', 'x-asr-zh-en-f16.gguf'],
    ])
  })

  it('advertises the host-local X-ASR languages for every variant', () => {
    for (const spec of XASR_MODELS) {
      const info = xasrProviderInfo(spec)
      expect(info.id).toBe(spec.id)
      expect(info.name).toBe(spec.displayName)
      expect(info.location).toBe('host-local')
      expect(info.languages).toEqual([...XASR_LANGUAGES])
      expect(info.languages).toContain('auto')
    }
  })

  it('resolves the shared runtime and configured or default model roots', () => {
    const configured = config({ dataRoot: '/data', mimoBinary: '/runtime/crispasr' })
    expect(xasrBinaryPath(configured)).toBe('/runtime/crispasr')
    expect(xasrModelRoot(configured)).toBe(join('/data', 'xasr'))
    expect(xasrPaths(configured, cpuSpec)).toEqual({
      binary: '/runtime/crispasr',
      model: join('/data', 'xasr', cpuSpec.file),
    })
    const defaults = config({ dataRoot: '/data' })
    expect(xasrBinaryPath(defaults)).toBe(join('/data', 'crisp', process.platform === 'win32' ? 'crispasr.exe' : 'crispasr'))
    expect(xasrModelRoot(defaults)).toBe(join('/data', 'xasr'))
  })

  it('narrows language hints to the advertised set', () => {
    expect(xasrLanguage('auto')).toBe('auto')
    expect(xasrLanguage('zh')).toBe('zh')
    expect(xasrLanguage('en')).toBe('en')
    expect(xasrLanguage('fr')).toBe('auto')
  })

  it('builds CPU and GPU server arguments', () => {
    const paths = xasrPaths(config({ dataRoot: '/data', mimoBinary: '/runtime/crispasr' }), cpuSpec)
    expect(xasrServerArguments(paths, 12345, 6, 'cpu')).toEqual([
      '--server',
      '--backend', 'xasr',
      '-m', paths.model,
      '--host', '127.0.0.1',
      '--port', '12345',
      '-t', '6',
      '--no-gpu',
      '--no-warmup',
    ])
    expect(xasrServerArguments(paths, 12345, 6, 'gpu')).not.toContain('--no-gpu')
  })

  it('offers the GPU variants a card can hold and hides Q8_0 without integer dot product', () => {
    expect(runnableXasrGpuModels(1_000_000_000).map((spec) => spec.id)).toEqual([q8GpuSpec.id, f16GpuSpec.id])
    expect(runnableXasrGpuModels(1_000_000_000, { integerDotProduct: false }).map((spec) => spec.id)).toEqual([f16GpuSpec.id])
    expect(runnableXasrGpuModels(100_000_000)).toEqual([])
  })

  it('reports unprepared/failed states for missing files and becomes ready once they exist', async () => {
    const dir = await tempDir()
    const binary = join(dir, 'crispasr')
    const models = join(dir, 'xasr')
    const cfg = config({ dataRoot: dir, mimoBinary: binary })
    const provider = new XasrProvider(context(), cfg, cpuSpec, 300)
    expect(provider.snapshot().phase).toBe('unprepared')
    provider.inspect()
    expect(provider.snapshot().phase).toBe('unprepared')
    provider.prepare()
    expect(provider.snapshot().phase).toBe('failed')
    if (provider.snapshot().phase === 'failed') {
      expect(provider.snapshot().message).toContain('missing local files')
    }
    await expect(provider.transcribe({ audio: new Uint8Array(0), language: 'zh' }, new AbortController().signal))
      .rejects.toThrow(/prepare multi-xasr-q8-cpu before recording/u)
    await writeFile(binary, '')
    await mkdir(models, { recursive: true })
    await writeFile(join(models, cpuSpec.file), '')
    provider.refresh()
    expect(provider.snapshot().phase).toBe('ready')
    provider.prepare()
    expect(provider.snapshot().phase).toBe('ready')
    await provider.dispose()
  })

})
