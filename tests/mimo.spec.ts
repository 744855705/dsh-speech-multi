import { afterEach, describe, expect, it } from 'vitest'
import { spawnSync } from 'node:child_process'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { Context } from '@deepseek-ai/cordis'
import { Config as ConfigSchema, type Config } from '../src/config.ts'
import { MimoProvider, mimoProviderInfo } from '../src/mimo/provider.ts'
import { CRISPASR_VERSION, HIPCC_QUOTE_LAUNCHER_FILE, HIPCC_QUOTE_LAUNCHER_SOURCE, MIMO_SOURCE_ARCHIVES, ensureCrispBinary, mimoBuildDirectory, mimoRuntimeDirectory, mimoSourceDirectory, mimoWorkDirectory, supportsCrispSourceBuild, windowsHipBuiltinsInclude, windowsHipQuoteLauncher } from '../src/mimo/build.ts'
import { MIMO_LANGUAGES, MIMO_MODELS, mimoBinaryPath, mimoLanguage, mimoModelRoot, mimoPaths, runnableMimoModels } from '../src/mimo/spec.ts'
import { runtimeEnvironment, serverArguments, transcriptionText } from '../src/mimo/server.ts'
import { assetFor, loadManifest } from '../src/runtime/assets.ts'

const cleanups: string[] = []
afterEach(async () => {
  await Promise.all(cleanups.splice(0).map(async (dir) => await rm(dir, { recursive: true, force: true })))
})

function config(overrides: Record<string, unknown> = {}): Config {
  return ConfigSchema({ dataRoot: '/tmp/mimo-data', ...overrides }) as unknown as Config
}

function context(): Context {
  return { logger: { warn: () => {}, info: () => {}, debug: () => {} } } as unknown as Context
}

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'mimo-provider-'))
  cleanups.push(dir)
  return dir
}

describe('MiMo providers', () => {
  it('offers Q8_0 and Q6_K with matched GGUF pairs', () => {
    expect(MIMO_MODELS.map((model) => model.id)).toEqual(['multi-mimo-q8', 'multi-mimo-q6'])
    expect(MIMO_MODELS.map((model) => model.quant)).toEqual(['q8_0', 'q6_k'])
    for (const model of MIMO_MODELS) {
      expect(model.mainFile).toBe(`mimo-asr-${model.quant}.gguf`)
      expect(model.tokenizerFile).toBe(`mimo-tokenizer-${model.quant}.gguf`)
    }
  })

  it('advertises the host-local MiMo languages', () => {
    for (const model of MIMO_MODELS) {
      const info = mimoProviderInfo(model)
      expect(info.id).toBe(model.id)
      expect(info.name).toBe(model.displayName)
      expect(info.location).toBe('host-local')
      expect(info.languages).toEqual([...MIMO_LANGUAGES])
      expect(info.languages).toContain('auto')
    }
  })

  it('resolves configured and default runtime paths', () => {
    const configured = config({ dataRoot: '/data', mimoBinary: '/runtime/crispasr', mimoLocalRoot: '/models' })
    const model = MIMO_MODELS[0]!
    expect(mimoBinaryPath(configured)).toBe('/runtime/crispasr')
    expect(mimoModelRoot(configured)).toBe('/models')
    expect(mimoPaths(configured, model)).toEqual({
      binary: '/runtime/crispasr',
      main: join('/models', model.mainFile),
      tokenizer: join('/models', model.tokenizerFile),
    })
    const defaults = config({ dataRoot: '/data' })
    expect(mimoBinaryPath(defaults)).toBe(join('/data', 'crisp', process.platform === 'win32' ? 'crispasr.exe' : 'crispasr'))
    expect(mimoModelRoot(defaults)).toBe(join('/data', 'mimo'))
  })

  it('narrows language hints to the advertised set', () => {
    expect(mimoLanguage('auto')).toBe('auto')
    expect(mimoLanguage('zh')).toBe('zh')
    expect(mimoLanguage('en')).toBe('en')
    expect(mimoLanguage('fr')).toBe('auto')
  })

  it('builds the resident server arguments without per-request CLI flags', () => {
    const model = MIMO_MODELS[0]!
    const paths = mimoPaths(config({ mimoBinary: '/runtime/crispasr', mimoLocalRoot: '/models' }), model)
    expect(serverArguments(paths, 12345, 6)).toEqual([
      '--server',
      '--backend', 'mimo-asr',
      '-m', paths.main,
      '--codec-model', paths.tokenizer,
      '--host', '127.0.0.1',
      '--port', '12345',
      '-t', '6',
      '--max-new-tokens', '4096',
      '--no-warmup',
    ])
  })

  it('parses the server JSON response and rejects malformed payloads', () => {
    expect(transcriptionText({ text: '第一行 transcript', segments: [] })).toBe('第一行 transcript')
    expect(transcriptionText({})).toBe('')
    expect(() => transcriptionText(null)).toThrow(/non-object/u)
    expect(() => transcriptionText({ text: 42 })).toThrow(/non-string/u)
  })

  it('puts the binary directory on the platform loader path', () => {
    const environment = runtimeEnvironment('/runtime/crisp/crispasr')
    const key = process.platform === 'win32' ? 'PATH' : process.platform === 'darwin' ? 'DYLD_LIBRARY_PATH' : 'LD_LIBRARY_PATH'
    expect(environment[key]?.startsWith('/runtime/crisp')).toBe(true)
  })

  it('reports unprepared and failed states for missing local files', async () => {
    const dir = await tempDir()
    const cfg = config({
      dataRoot: dir,
      mimoBinary: join(dir, 'crispasr'),
      mimoLocalRoot: join(dir, 'models'),
    })
    const provider = new MimoProvider(context(), cfg, MIMO_MODELS[0]!, 300)
    expect(provider.snapshot().phase).toBe('unprepared')
    provider.inspect()
    expect(provider.snapshot().phase).toBe('unprepared')
    provider.prepare()
    expect(provider.snapshot().phase).toBe('failed')
    if (provider.snapshot().phase === 'failed') {
      expect(provider.snapshot().message).toContain('missing local files')
    }
    await provider.dispose()
    await expect(provider.transcribe({ audio: new Uint8Array(0), language: 'zh' }, new AbortController().signal))
      .rejects.toThrow(/prepare multi-mimo-q8 before recording/u)
  })

  it('becomes ready when the runtime and both model files exist', async () => {
    const dir = await tempDir()
    const binary = join(dir, 'crispasr')
    const models = join(dir, 'models')
    await writeFile(binary, '')
    await mkdir(models, { recursive: true })
    const model = MIMO_MODELS[0]!
    await writeFile(join(models, model.mainFile), '')
    await writeFile(join(models, model.tokenizerFile), '')
    const cfg = config({ dataRoot: dir, mimoBinary: binary, mimoLocalRoot: models })
    const provider = new MimoProvider(context(), cfg, model, 300)
    provider.inspect()
    expect(provider.snapshot().phase).toBe('ready')
    provider.prepare()
    expect(provider.snapshot().phase).toBe('ready')
    await provider.dispose()
  })

  it('keeps the CrispASR source build pinned and reproducible', () => {
    expect(CRISPASR_VERSION).toBe('0.8.60')
    expect(MIMO_SOURCE_ARCHIVES).toHaveLength(3)
    const main = MIMO_SOURCE_ARCHIVES[0]!
    expect(main.path).toBe('')
    expect(main.name).toBe('crispasr-v0.8.60.zip')
    expect(MIMO_SOURCE_ARCHIVES[1]!.path).toBe('ggml')
    expect(MIMO_SOURCE_ARCHIVES[1]!.name).toBe('ggml-b2c04a7.zip')
    expect(MIMO_SOURCE_ARCHIVES[2]!.path).toBe('third_party/c2pa-audio')
    expect(supportsCrispSourceBuild('hip')).toBe(true)
    expect(supportsCrispSourceBuild('cuda')).toBe(true)
    expect(supportsCrispSourceBuild('vulkan')).toBe(true)
    expect(supportsCrispSourceBuild('metal')).toBe(false)
    expect(supportsCrispSourceBuild('opencl')).toBe(false)
  })

  it('uses the hipcc quote launcher only for a Windows HIP build', async () => {
    const work = await tempDir()
    expect(windowsHipQuoteLauncher('win32', 'hip', process.execPath, work))
      .toBe(`${process.execPath};${join(work, 'hipcc-quotes.cjs')}`)
    expect(windowsHipQuoteLauncher('linux', 'hip', process.execPath, work)).toBeUndefined()
    expect(windowsHipQuoteLauncher('win32', 'cuda', process.execPath, work)).toBeUndefined()
    expect(windowsHipQuoteLauncher('win32', 'vulkan', process.execPath, work)).toBeUndefined()
    expect(windowsHipQuoteLauncher('darwin', 'hip', process.execPath, work)).toBeUndefined()
  })

  it('keeps string-valued -D definitions intact when the launcher calls hipcc', async () => {
    const dir = await tempDir()
    const launcher = join(dir, HIPCC_QUOTE_LAUNCHER_FILE)
    const compiler = join(dir, 'fake-hipcc.cjs')
    await writeFile(launcher, HIPCC_QUOTE_LAUNCHER_SOURCE)
    await writeFile(compiler, 'process.stdout.write(JSON.stringify(process.argv.slice(2)))')
    const args = [
      '-DCRISPASR_VERSION="0.8.60"',
      '-DGGML_CUDA_FA_QUANTS="q4_0-q4_0,q8_0-q8_0"',
      '-DTEST_HELLO=hello',
      '-Iinclude',
      '-O2',
    ]
    const result = spawnSync(process.execPath, [launcher, process.execPath, compiler, ...args], { encoding: 'utf8' })
    expect(result.status).toBe(0)
    expect(JSON.parse(result.stdout)).toEqual([
      '-DCRISPASR_VERSION=\\"0.8.60\\"',
      '-DGGML_CUDA_FA_QUANTS=\\"q4_0-q4_0,q8_0-q8_0\\"',
      '-DTEST_HELLO=hello',
      '-Iinclude',
      '-O2',
    ])
    await writeFile(compiler, 'process.exit(7)')
    expect(spawnSync(process.execPath, [launcher, process.execPath, compiler, ...args]).status).toBe(7)
  })

  it('appends clang builtins to the Windows HIP C++ libraries without replacing them', () => {
    const include = windowsHipBuiltinsInclude('C:\\TheRock\\build\\lib\\llvm\\lib\\clang\\24\\lib\\windows\\clang_rt.builtins-x86_64.lib')
    expect(include).toContain('string(APPEND CMAKE_CXX_STANDARD_LIBRARIES " C:/TheRock/build/lib/llvm/lib/clang/24/lib/windows/clang_rt.builtins-x86_64.lib")')
    expect(include).not.toContain('set(CMAKE_CXX_STANDARD_LIBRARIES ')
    expect(include).toContain('if(NOT SPEECH_MULTI_HIPCC_BUILTINS_ADDED)')
  })

  it('publishes the MiMo models and framework source under the release', () => {
    const manifest = loadManifest()
    for (const archive of MIMO_SOURCE_ARCHIVES) {
      const record = assetFor(manifest, archive.name)
      expect(record.release).toBe('mimo-v1')
      expect(record.parts).toBeUndefined()
    }
    for (const model of MIMO_MODELS) {
      expect(model.archive).toBe(`mimo-v2.5-asr-${model.quant}.tar.zst`)
      const record = assetFor(manifest, model.archive)
      expect(record.release).toBe('mimo-v1')
      expect(record.parts?.length).toBeGreaterThan(0)
    }
  })

  it('places source, build and runtime trees under the data root', () => {
    const cfg = config({ dataRoot: '/data' })
    expect(mimoWorkDirectory(cfg)).toBe('/data/crisp-work')
    expect(mimoSourceDirectory(cfg)).toBe('/data/crisp-work/source-0.8.60')
    expect(mimoBuildDirectory(cfg, 'hip')).toBe('/data/crisp-work/build-0.8.60-hip')
    expect(mimoRuntimeDirectory(cfg)).toBe('/data/crisp')
  })

  it('does not start a source build before its model files are present', async () => {
    const dir = await tempDir()
    const provider = new MimoProvider(context(), config({ dataRoot: dir }), MIMO_MODELS[0]!, 300)
    provider.inspect()
    expect(provider.snapshot().phase).toBe('unprepared')
    provider.prepare()
    expect(provider.snapshot().phase).toBe('failed')
    if (provider.snapshot().phase === 'failed') {
      expect(provider.snapshot().message).toMatch(/missing local files: .*mimo-asr-q8_0\.gguf/u)
    }
    await provider.dispose()
  })

  it('uses an explicit mimoBinary without rebuilding it', async () => {
    const dir = await tempDir()
    const binary = join(dir, 'crispasr-custom')
    await writeFile(binary, '')
    const cfg = config({ dataRoot: dir, mimoBinary: binary })
    const selected = await ensureCrispBinary({ config: cfg, backend: 'hip', signal: new AbortController().signal })
    expect(selected).toBe(binary)
  })

  it('refuses a source build on an unsupported backend', async () => {
    const dir = await tempDir()
    const cfg = config({ dataRoot: dir })
    await expect(ensureCrispBinary({ config: cfg, backend: 'metal', signal: new AbortController().signal }))
      .rejects.toThrow(/cannot build CrispASR for the metal backend/u)
  })

  it('hides a MiMo variant the GPU does not have room for', () => {
    const q8 = MIMO_MODELS.find((model) => model.id === 'multi-mimo-q8')!
    const q6 = MIMO_MODELS.find((model) => model.id === 'multi-mimo-q6')!
    expect(q8.requiredBytes).toBeGreaterThan(q6.requiredBytes)
    expect(runnableMimoModels(q8.requiredBytes).map((model) => model.id)).toEqual([q8.id, q6.id])
    expect(runnableMimoModels(q8.requiredBytes - 1).map((model) => model.id)).toEqual([q6.id])
    expect(runnableMimoModels(q6.requiredBytes - 1)).toEqual([])
    expect(runnableMimoModels(q8.requiredBytes, { integerDotProduct: false })).toEqual([])
  })

  it('fails preparation before compiling when the GPU cannot hold the model', async () => {
    const dir = await tempDir()
    const model = MIMO_MODELS[0]!
    const models = join(dir, 'mimo')
    await mkdir(models, { recursive: true })
    await writeFile(join(models, model.mainFile), '')
    await writeFile(join(models, model.tokenizerFile), '')
    const provider = new MimoProvider(context(), config({ dataRoot: dir, gpuVramOverrideBytes: 1 }), model, 300)
    provider.prepare()
    for (let i = 0; i < 100 && provider.snapshot().phase !== 'failed'; i++) {
      await new Promise((resolve) => setTimeout(resolve, 10))
    }
    const state = provider.snapshot()
    expect(state.phase).toBe('failed')
    if (state.phase === 'failed') {
      expect(state.message).toMatch(/usable GPU|GB of GPU memory/u)
    }
    await provider.dispose()
  })
})
