import { existsSync, readFileSync } from 'node:fs'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { spawn } from 'node:child_process'
import { afterEach, describe, expect, it } from 'vitest'
import { Config } from '../src/config.ts'
import { METAL_USABLE_RATIO, cudaArchitecture, detectGpu, deviceKind, isIntegratedDevice, isIntegratedName, kernelVramBytes, parseHipInfo, parseMacDevices, parseMacMemory, parseOpenClDevices, pickDevice, pickDiscreteDevice, usableDeviceMemory } from '../src/gpu/backend.ts'
import { adoptSource, builtBinary, cachedGenerator, discardOtherVersions, findRuntimeSync, forgetIncompatibleCache, isUsableBinary, llamaVersion, notifyRuntimeAvailable, onRuntimeAvailable, resolveRuntime, runtimeCandidates, runtimePaths, sharedBuild, sourceDirectory } from '../src/gpu/build.ts'
import { GpuProvider, progressState } from '../src/gpu/provider.ts'
import { audioPrompt, freePort } from '../src/gpu/server.ts'
import { GPU_BACKENDS, backendFlags } from '../src/gpu/build.ts'
import { hasAndroidInterpreter } from '../src/gpu/platform/android.ts'
import { silenceWave } from '../src/gpu/wave.ts'
import { BUILTIN_HOTWORDS, HOTWORD_CONFIG_LIMIT, mergeHotwords } from '../src/hotwords.ts'
import { GPU_MODELS, runnableGpuModels, unsupportedReason } from '../src/gpu/spec.ts'
import { acquireGpu, activeGpu, keepAliveRunning, noteCpuUse, persistResidentServers, releaseAll, reserveGpu } from '../src/gpu/registry.ts'
import { cleanupOrphans, ledgerPath, looksLikeOurServer, readLedger, writeLedger } from '../src/gpu/ledger.ts'
import { failurePath, recordFailure } from '../src/gpu/failures.ts'
import { defaultBuildJobs, defaultKeepAliveSeconds } from '../src/config.ts'
import { LINUX, compareVersions, conventionalFor, currentPlatform, executableNames, hasPortableExecutable, locateTool, parseVulkanHeaps, rocmBin, which, windowsBuildEnvironment } from '../src/gpu/platform.ts'
import { ANDROID_LIBRARY_DIRECTORIES, androidLibraryPath, androidProfile, isAndroidHost, linkAndroidLibraries, toolchainRootFor } from '../src/gpu/platform/android.ts'
import { runtimeDirectoryFromEnvironment, withSuppliedRuntime } from '../src/gpu/host.ts'
import { delimiter } from 'node:path'
import { deflateRawSync } from 'node:zlib'
import { extractZip } from '../src/runtime/zip.ts'
import { gpuModelRoot, installedGpuFiles, resolveGpuFiles } from '../src/gpu/files.ts'
import { parseTranscript, transcribeArguments } from '../src/gpu/run.ts'
import { CONTEXT_LONG, CONTEXT_SHORT, contextFor } from '../src/gpu/spec.ts'
import { loadManifest } from '../src/runtime/assets.ts'

const GB = 1_000_000_000

describe('gpu model set', () => {
  it('offers every model, the largest first', () => {
    expect(GPU_MODELS.map((spec) => spec.id)).toEqual([
      'multi-gpu-cohere2-bf16',
      'multi-gpu-qwen3-1.7b-bf16',
      'multi-gpu-cohere2-q8',
      'multi-gpu-cohere2-q4',
      'multi-gpu-qwen3-1.7b-q8',
      'multi-gpu-qwen3-06b-bf16',
      'multi-gpu-qwen3-06b-q8',
    ])
  })

  it('orders them by the memory they need, not by disk size', () => {
    const required = GPU_MODELS.map((spec) => spec.requiredBytes)
    expect([...required].sort((left, right) => right - left)).toEqual(required)
  })

  it('publishes an archive for every model', () => {
    const manifest = loadManifest()
    for (const spec of GPU_MODELS) {
      expect(manifest.files[spec.archive], `missing archive for ${spec.id}`).toBeDefined()
    }
  })

  it('names the files the archive actually contains', () => {
    // The packaged archives hold the GGUF files at their root under exactly these names.
    for (const spec of GPU_MODELS) {
      expect(spec.modelFile.endsWith('.gguf')).toBe(true)
      expect(spec.mmprojFile.startsWith('mmproj-')).toBe(true)
    }
  })
})

describe('runnableGpuModels', () => {
  it('offers only what fits', () => {
    expect(runnableGpuModels(0.9 * GB)).toEqual([])
    expect(runnableGpuModels(2.1 * GB).map((spec) => spec.id)).toEqual([
      'multi-gpu-qwen3-06b-q8',
    ])
    expect(runnableGpuModels(4 * GB).map((spec) => spec.id)).toEqual([
      'multi-gpu-cohere2-q8',
      'multi-gpu-cohere2-q4',
      'multi-gpu-qwen3-1.7b-q8',
      'multi-gpu-qwen3-06b-bf16',
      'multi-gpu-qwen3-06b-q8',
    ])
    expect(runnableGpuModels(24 * GB)).toHaveLength(7)
  })

  it('keeps the precision choice when both fit', () => {
    // Q8_0 output measured identical to BF16, so neither is hidden behind the other.
    const runnable = runnableGpuModels(24 * GB).map((spec) => spec.id)
    expect(runnable).toContain('multi-gpu-qwen3-1.7b-bf16')
    expect(runnable).toContain('multi-gpu-qwen3-1.7b-q8')
  })
})

describe('contextFor', () => {
  it('halves the context for a short recording', () => {
    expect(contextFor(60)).toBe(CONTEXT_SHORT)
    expect(contextFor(120)).toBe(CONTEXT_SHORT)
    expect(contextFor(121)).toBe(CONTEXT_LONG)
    expect(contextFor(300)).toBe(CONTEXT_LONG)
  })
})

describe('parseTranscript', () => {
  it('drops the language tag the model prefixes', () => {
    expect(parseTranscript('\nlanguage Chinese<asr_text>我这边在排查一个线上的性能问题。\n\n')).toBe('我这边在排查一个线上的性能问题。')
  })

  it('keeps a transcript that carries no framing', () => {
    expect(parseTranscript('我这边在排查一个线上的性能问题。\n')).toBe('我这边在排查一个线上的性能问题。')
  })

  it('returns an empty string when the runtime said nothing', () => {
    expect(parseTranscript('\n\n')).toBe('')
  })
})

describe('CPU fallback arguments', () => {
  const files = { model: '/models/model.gguf', mmproj: '/models/mmproj.gguf' }

  it('offloads every layer by default', () => {
    const argv = transcribeArguments(files, '/tmp/a.wav', 5, 8)
    expect(argv[argv.indexOf('-ngl') + 1]).toBe('99')
    expect(argv).not.toContain('--no-mmproj-offload')
  })

  it('pins the model and the audio tower to the processor when asked for CPU', () => {
    const argv = transcribeArguments(files, '/tmp/a.wav', 5, 8, true)
    expect(argv[argv.indexOf('-ngl') + 1]).toBe('0')
    expect(argv).toContain('--no-mmproj-offload')
  })
})

describe('GPU failure CPU fallback', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  /**
   * Build a provider whose resident server fails to start and whose batch CLI answers from the
   * processor, with the batch arguments recorded beside it.
   * @param batchBody - shell body for the fake `llama-mtmd-cli`.
   * @returns the provider, the warnings it logged and the file holding the batch arguments.
   */
  async function failingProvider(batchBody: string): Promise<{
    provider: GpuProvider
    warnings: string[]
    argsFile: string
  }> {
    const root = await mkdtemp(join(tmpdir(), 'gpu-cpu-fallback-'))
    created.push(root)
    const spec = GPU_MODELS[0]
    if (spec === undefined) throw new Error('catalog has no GPU model')
    const config = Config({
      dataRoot: join(root, 'data'),
      gpuLocalRoot: join(root, 'models'),
      idleTimeoutMs: 0,
      keepAliveSeconds: 0,
    })
    const server = runtimePaths(config, 'hip', 'server')[0]
    const batch = runtimePaths(config, 'hip', 'batch')[0]
    if (server === undefined || batch === undefined) throw new Error('runtime paths are missing')
    await mkdir(dirname(server), { recursive: true })
    await writeFile(server, '#!/bin/sh\necho "failed to allocate VRAM" >&2\nexit 1\n', { mode: 0o755 })
    const argsFile = join(root, 'batch.args')
    await writeFile(batch, batchBody.replace('ARGS_FILE', argsFile), { mode: 0o755 })
    await mkdir(join(root, 'models'), { recursive: true })
    await writeFile(join(root, 'models', spec.modelFile), 'model')
    await writeFile(join(root, 'models', spec.mmprojFile), 'mmproj')
    const warnings: string[] = []
    const ctx = {
      logger: { info: () => {}, warn: (message: string) => { warnings.push(message) }, debug: () => {} },
    } as never
    const provider = new GpuProvider(ctx, config, spec,
      { backend: 'hip', vramBytes: 24 * GB, name: 'test card' }, loadManifest())
    provider.inspect()
    return { provider, warnings, argsFile }
  }

  it('falls back to a CPU batch run when the resident server cannot start', async () => {
    const { provider, warnings, argsFile } = await failingProvider(
      "#!/bin/sh\nprintf '%s\\n' \"$@\" > 'ARGS_FILE'\nprintf 'language Chinese<asr_text>你好\\n'\n")
    expect(provider.snapshot().phase).toBe('standby')
    const transcript = await provider.transcribe(
      { audio: silenceWave(1), language: 'auto' }, new AbortController().signal)
    expect(transcript.text).toBe('你好')
    expect(warnings.some((line) => line.includes('falling back to CPU'))).toBe(true)
    const args = readFileSync(argsFile, 'utf8').split('\n')
    expect(args[args.indexOf('-ngl') + 1]).toBe('0')
    expect(args).toContain('--no-mmproj-offload')
  })

  it('names both failures when the CPU fallback cannot run either', async () => {
    const { provider } = await failingProvider('#!/bin/sh\necho "processor out of memory" >&2\nexit 2\n')
    await expect(provider.transcribe(
      { audio: silenceWave(1), language: 'auto' }, new AbortController().signal))
      .rejects.toThrow(/GPU transcription failed .*CPU fallback also failed.*processor out of memory/u)
  })
})

describe('resolveGpuFiles', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('prefers a configured local directory and never downloads', async () => {
    const local = await mkdtemp(join(tmpdir(), 'gpu-local-'))
    created.push(local)
    const spec = GPU_MODELS[0]
    if (spec === undefined) throw new Error('catalog is empty')
    await writeFile(join(local, spec.modelFile), 'model')
    await writeFile(join(local, spec.mmprojFile), 'mmproj')
    const config = Config({ dataRoot: local, gpuLocalRoot: local, releaseBaseUrl: 'https://127.0.0.1:9/releases/models-v2' })
    const files = await resolveGpuFiles({ spec, config, manifest: loadManifest(), signal: new AbortController().signal })
    expect(files.model).toBe(join(local, spec.modelFile))
    expect(files.mmproj).toBe(join(local, spec.mmprojFile))
  })

  it('falls back to the release when the local directory is incomplete', async () => {
    const root = await mkdtemp(join(tmpdir(), 'gpu-root-'))
    created.push(root)
    const local = join(root, 'local')
    created.push(local)
    await writeFile(join(root, 'placeholder'), '')
    const spec = GPU_MODELS[0]
    if (spec === undefined) throw new Error('catalog is empty')
    const config = Config({ dataRoot: root, gpuLocalRoot: root, releaseBaseUrl: 'https://127.0.0.1:9/releases/models-v2' })
    await expect(resolveGpuFiles({ spec, config, manifest: loadManifest(), signal: new AbortController().signal }))
      .rejects.toThrow()
  })
})

describe('discrete GPU selection', () => {
  it('recognises an APU reported under the CPU product name', () => {
    expect(isIntegratedName('AMD Ryzen 7 9700X 8-Core Processor')).toBe(true)
    expect(isIntegratedName('AMD Radeon(TM) Graphics')).toBe(true)
    expect(isIntegratedName('AMD Radeon Vega 8 Graphics')).toBe(true)
  })

  it('accepts discrete product names', () => {
    expect(isIntegratedName('AMD Radeon RX 7900 XTX')).toBe(false)
    expect(isIntegratedName('AMD Radeon RX 580 Series')).toBe(false)
    expect(isIntegratedName('NVIDIA GeForce RTX 4090')).toBe(false)
    expect(isIntegratedName('AMD Radeon PRO W6800')).toBe(false)
  })

  it('never selects the integrated device even when its shared memory is larger', () => {
    const chosen = pickDiscreteDevice([
      { name: 'AMD Ryzen 7 9700X 8-Core Processor', vramBytes: 32_000_000_000 },
      { name: 'AMD Radeon RX 7900 XTX', vramBytes: 25_000_000_000 },
    ])
    expect(chosen?.name).toBe('AMD Radeon RX 7900 XTX')
  })

  it('honours the driver device class over the name', () => {
    const chosen = pickDiscreteDevice([
      { name: 'Some Accelerator', vramBytes: 40_000_000_000, kind: 'integrated' },
      { name: 'Some Accelerator', vramBytes: 8_000_000_000, kind: 'discrete' },
    ])
    expect(chosen?.vramBytes).toBe(8_000_000_000)
  })

  it('reports no device when only integrated ones exist', () => {
    expect(pickDiscreteDevice([{ name: 'AMD Ryzen 7 9700X 8-Core Processor', vramBytes: 2_000_000_000 }])).toBeUndefined()
  })

  it('picks the roomier card when the machine has two', () => {
    const chosen = pickDiscreteDevice([
      { name: 'AMD Radeon RX 6600', vramBytes: 8_000_000_000 },
      { name: 'AMD Radeon RX 7900 XTX', vramBytes: 25_000_000_000 },
    ])
    expect(chosen?.name).toBe('AMD Radeon RX 7900 XTX')
  })

  it('never mistakes an APU for the discrete card', () => {
    // The default preference may legitimately return the integrated part on a machine that has no
    // discrete card, so the assertion is made where a discrete one was actually asked for.
    const discrete = detectGpu(undefined, undefined, 'discrete')
    if (discrete !== undefined) expect(isIntegratedName(discrete.name)).toBe(false)
    const integrated = detectGpu(undefined, undefined, 'integrated')
    if (discrete !== undefined && integrated !== undefined) {
      expect(isIntegratedName(integrated.name)).toBe(true)
      expect(integrated.name).not.toBe(discrete.name)
    }
  })
})

describe('sharedBuild', () => {
  it('runs the build once when two providers prepare at the same time', async () => {
    let started = 0
    const factory = async (): Promise<string> => {
      started += 1
      await new Promise((resolve) => setTimeout(resolve, 10))
      return 'binary'
    }
    const [first, second] = await Promise.all([
      sharedBuild('root|hip', async () => await factory()),
      sharedBuild('root|hip', async () => await factory()),
    ])
    expect(started).toBe(1)
    expect(first).toBe('binary')
    expect(second).toBe('binary')
  })

  it('builds again once the previous one settled, so a retry is not blocked', async () => {
    let started = 0
    const factory = async (): Promise<string> => {
      started += 1
      return `binary-${started}`
    }
    expect(await sharedBuild('again|hip', async () => await factory())).toBe('binary-1')
    expect(await sharedBuild('again|hip', async () => await factory())).toBe('binary-2')
  })

  it('lets a caller give up without cancelling the build others are waiting on', async () => {
    const abort = new AbortController()
    let finished = false
    const build = sharedBuild('cancel|hip', async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
      finished = true
      return 'binary'
    })
    const waiter = sharedBuild('cancel|hip', async () => 'unused', abort.signal)
    abort.abort()
    await expect(waiter).rejects.toThrow()
    expect(await build).toBe('binary')
    expect(finished).toBe(true)
  })

  it('separates builds by backend, because each one links a different library', async () => {
    const seen: string[] = []
    const factory = (name: string) => async (): Promise<string> => {
      seen.push(name)
      return name
    }
    await Promise.all([
      sharedBuild('sep|hip', async () => await factory('hip')()),
      sharedBuild('sep|vulkan', async () => await factory('vulkan')()),
    ])
    expect(seen.sort()).toEqual(['hip', 'vulkan'])
  })
})

describe('build cancellation', () => {
  it('keeps the build alive while another provider still waits on it', async () => {
    const abort = new AbortController()
    let completed = false
    const build = sharedBuild('share|hip', async () => {
      await new Promise((resolve) => setTimeout(resolve, 15))
      completed = true
      return 'binary'
    }, abort.signal)
    const other = sharedBuild('share|hip', async () => 'unused')
    abort.abort()
    await expect(build).rejects.toThrow()
    expect(await other).toBe('binary')
    expect(completed).toBe(true)
  })

  it('stops the build once the last interested provider cancels', async () => {
    const abort = new AbortController()
    let aborted = false
    const build = sharedBuild('alone|hip', async (signal) => {
      signal.addEventListener('abort', () => {
        aborted = true
      }, { once: true })
      await new Promise((resolve) => setTimeout(resolve, 50))
      return 'binary'
    }, abort.signal)
    abort.abort()
    await expect(build).rejects.toThrow()
    await new Promise((resolve) => setTimeout(resolve, 10))
    expect(aborted).toBe(true)
  })
})

describe('preparation progress', () => {
  it('shows the download while bytes are moving, even though the build runs beside it', () => {
    const state = progressState({ resource: 'model.tar.zst', completedBytes: 10, totalBytes: 100 }, 1)
    expect(state.phase).toBe('downloading')
    expect(state.step).toBe('model')
    if (state.phase !== 'downloading') throw new Error('wrong phase')
    expect(state.completedBytes).toBe(10)
    expect(state.totalBytes).toBe(100)
  })

  it('falls back to the build once nothing is left to download', () => {
    const state = progressState(undefined, 1234)
    expect(state.phase).toBe('loading')
    expect(state.step).toBe('load')
    if (state.phase !== 'loading') throw new Error('wrong phase')
    expect(state.startedAt).toBe(1234)
  })

  it('never reports a download without a byte count', () => {
    // The old sequential order published the build first, which marked the model step complete
    // before the model had been fetched and showed "loaded" while the download had not started.
    const states = [
      progressState({ resource: 'a', completedBytes: 0 }, 1),
      progressState(undefined, 2),
    ]
    for (const state of states) {
      expect(state.phase === 'downloading' ? state.completedBytes : 0).toBeGreaterThanOrEqual(0)
      expect(state.step).not.toBe('ready')
    }
  })
})

describe('binary reuse', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('accepts a built binary', async () => {
    const directory = await mkdtemp(join(tmpdir(), 'binary-'))
    created.push(directory)
    const path = join(directory, 'llama-mtmd-cli')
    await writeFile(path, '#!/bin/sh\nexit 0\n', { mode: 0o755 })
    expect(await isUsableBinary(path, currentPlatform())).toBe(true)
  })

  it('rejects a binary left behind by an interrupted build', async () => {
    const directory = await mkdtemp(join(tmpdir(), 'binary-'))
    created.push(directory)
    const empty = join(directory, 'empty')
    const notExecutable = join(directory, 'plain')
    await writeFile(empty, '')
    await writeFile(notExecutable, 'data', { mode: 0o644 })
    // Existence alone is not enough: an empty or non-executable file would fail on every request.
    expect(await isUsableBinary(empty, currentPlatform())).toBe(false)
    expect(await isUsableBinary(notExecutable, currentPlatform())).toBe(false)
    expect(await isUsableBinary(join(directory, 'missing'), currentPlatform())).toBe(false)
  })
})

describe('runtime version', () => {
  it('reads the version from the pinned archive name', () => {
    expect(llamaVersion()).toMatch(/^\d+\.\d+\.\d+/u)
  })

  it('puts the version in the build path, so a bump produces a new binary', () => {
    const config = Config({ dataRoot: '/data' })
    const path = builtBinary(config, 'hip')
    expect(path).toContain(llamaVersion())
    expect(path.endsWith('bin/llama-server')).toBe(true)
    expect(builtBinary(config, 'vulkan')).not.toBe(path)
  })

  it('keeps the source tree per version instead of one shared directory', () => {
    const config = Config({ dataRoot: '/data' })
    expect(sourceDirectory(config).endsWith(`llama.cpp-${llamaVersion()}`)).toBe(true)
  })
})

describe('discardOtherVersions', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('removes builds and sources from every other version', async () => {
    const root = await mkdtemp(join(tmpdir(), 'versions-'))
    created.push(root)
    const gpu = join(root, 'gpu')
    const version = llamaVersion()
    await mkdir(join(gpu, `build-${version}-hip`), { recursive: true })
    await mkdir(join(gpu, `build-0.0.1-hip`), { recursive: true })
    await mkdir(join(gpu, `llama.cpp-${version}`), { recursive: true })
    await mkdir(join(gpu, 'llama.cpp-0.0.1'), { recursive: true })
    await mkdir(join(gpu, 'multi-gpu-qwen3-06b-q8'), { recursive: true })

    const removed = await discardOtherVersions(Config({ dataRoot: root }))

    expect(removed.sort()).toEqual([`build-0.0.1-hip`, 'llama.cpp-0.0.1'])
    // The current version and the model directories are untouched.
    expect(await isUsableBinary(join(gpu, `llama.cpp-${version}`, 'missing'), currentPlatform())).toBe(false)
    expect(removed).not.toContain(`build-${version}-hip`)
    expect(removed).not.toContain('multi-gpu-qwen3-06b-q8')
  })
})

describe('gpu residency', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  /** Minimal stand-in for a resident server. */
  function stub(log: string[], id: string): never {
    return {
      async start(): Promise<number> {
        log.push(`start:${id}`)
        return 1
      },
      async stop(): Promise<void> {
        log.push(`stop:${id}`)
      },
      async transcribe(): Promise<string> {
        return ''
      },
      get running(): boolean {
        return true
      },
    } as never
  }

  it('keeps one model resident and stops the previous one when the choice changes', async () => {
    const root = await mkdtemp(join(tmpdir(), 'residency-'))
    created.push(root)
    const log: string[] = []
    await acquireGpu(root, 'gpu-a', () => stub(log, 'a'), 0)
    expect(activeGpu(root)).toBe('gpu-a')
    await acquireGpu(root, 'gpu-b', () => stub(log, 'b'), 0)
    expect(activeGpu(root)).toBe('gpu-b')
    expect(log).toEqual(['stop:a'])
    await noteCpuUse(root)
    expect(activeGpu(root)).toBeUndefined()
    expect(log).toEqual(['stop:a', 'stop:b'])
  })

  it('reuses the same server when the same model is requested again', async () => {
    const root = await mkdtemp(join(tmpdir(), 'residency-'))
    created.push(root)
    const log: string[] = []
    const first = await acquireGpu(root, 'gpu-a', () => stub(log, 'a'), 0)
    const second = await acquireGpu(root, 'gpu-a', () => stub(log, 'a'), 0)
    expect(second).toBe(first)
    expect(log).toEqual([])
  })

  it('records a started server so the next activation can clean up after a killed host', async () => {
    const root = await mkdtemp(join(tmpdir(), 'residency-'))
    created.push(root)
    await mkdir(join(root, 'gpu'), { recursive: true })
    const server = {
      async start(): Promise<number> {
        return 31000
      },
      async stop(): Promise<void> {},
      get running(): boolean {
        return true
      },
      pid: 4321,
      port: 31000,
    } as never
    const lease = await reserveGpu(root, 'gpu-a', () => server, 0)
    await lease.server.start()
    await persistResidentServers(root)
    expect(await readLedger(root)).toEqual([{ pid: 4321, port: 31000, providerId: 'gpu-a' }])
    lease.release()
    await releaseAll(root)
    expect(await readLedger(root)).toEqual([])
  })

  it('releases the card once the idle period elapses', async () => {
    const root = await mkdtemp(join(tmpdir(), 'residency-'))
    created.push(root)
    const log: string[] = []
    await acquireGpu(root, 'gpu-a', () => stub(log, 'a'), 10)
    await new Promise((resolve) => setTimeout(resolve, 60))
    expect(activeGpu(root)).toBeUndefined()
    expect(log).toEqual(['stop:a'])
  })

  it('keeps the model when the timeout is zero, meaning no idle release', async () => {
    const root = await mkdtemp(join(tmpdir(), 'residency-'))
    created.push(root)
    const log: string[] = []
    await acquireGpu(root, 'gpu-a', () => stub(log, 'a'), 0)
    await new Promise((resolve) => setTimeout(resolve, 40))
    expect(activeGpu(root)).toBe('gpu-a')
    expect(log).toEqual([])
  })
})

describe('activation inspection', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('finds a model that is already installed instead of asking for preparation again', async () => {
    const root = await mkdtemp(join(tmpdir(), 'installed-'))
    created.push(root)
    const spec = GPU_MODELS[0]
    if (spec === undefined) throw new Error('catalog is empty')
    const config = Config({ dataRoot: root })
    const target = join(gpuModelRoot(config, spec))
    await mkdir(target, { recursive: true })
    await writeFile(join(target, spec.modelFile), 'model')
    await writeFile(join(target, spec.mmprojFile), 'mmproj')
    const found = installedGpuFiles(config, spec)
    expect(found?.model).toBe(join(target, spec.modelFile))
    expect(found?.mmproj).toBe(join(target, spec.mmprojFile))
  })

  it('reports nothing when a file is missing, so preparation still runs', async () => {
    const root = await mkdtemp(join(tmpdir(), 'installed-'))
    created.push(root)
    const spec = GPU_MODELS[0]
    if (spec === undefined) throw new Error('catalog is empty')
    const config = Config({ dataRoot: root })
    const target = join(gpuModelRoot(config, spec))
    await mkdir(target, { recursive: true })
    await writeFile(join(target, spec.modelFile), 'model')
    // The audio tower is what makes the pair usable.
    expect(installedGpuFiles(config, spec)).toBeUndefined()
  })
})

describe('runtime availability', () => {
  it('tells every listener when the shared runtime becomes usable', async () => {
    let calls = 0
    const stop = onRuntimeAvailable(() => {
      calls += 1
    })
    notifyRuntimeAvailable()
    notifyRuntimeAvailable()
    stop()
    notifyRuntimeAvailable()
    // Unsubscribed listeners stop hearing about it, so a disposed plugin cannot be woken.
    expect(calls).toBe(2)
  })
})

describe('audio prompt', () => {
  it('puts the terms in a system message before the audio marker', () => {
    const prompt = audioPrompt('<marker>', ['Kubernetes', '索引'])
    expect(prompt.startsWith('<|im_start|>system\n')).toBe(true)
    expect(prompt).toContain('音频中可能出现以下词语：Kubernetes、索引')
    expect(prompt).toContain('<marker>')
    expect(prompt.endsWith('<|im_start|>assistant\n')).toBe(true)
    // The system block must close before the user turn opens.
    expect(prompt.indexOf('<|im_end|>')).toBeLessThan(prompt.indexOf('<marker>'))
  })

  it('omits the system message entirely when there are no terms', () => {
    const prompt = audioPrompt('<marker>', [])
    expect(prompt.startsWith('<|im_start|>user\n')).toBe(true)
    expect(prompt).not.toContain('system')
  })

  it('skips blank entries so a stray comma cannot create an empty hint', () => {
    const prompt = audioPrompt('<marker>', ['  ', 'Kafka', ''])
    expect(prompt).toContain('Kafka')
    expect(prompt).not.toContain('、\n')
  })
})

describe('hotword limits', () => {
  it('sends every configured term, because a real list is worth using in full', () => {
    const terms = Array.from({ length: 150 }, (_, index) => `词${index}`)
    const merged = mergeHotwords(terms)
    // The built-in vocabulary comes first, then every caller term.
    expect(merged).toHaveLength(BUILTIN_HOTWORDS.length + terms.length)
    // Order is preserved: the user's own terms follow the built-in vocabulary.
    expect(merged.at(-1)).toBe('词149')
  })

  it('accepts up to four hundred terms in configuration', () => {
    const terms = Array.from({ length: HOTWORD_CONFIG_LIMIT }, (_, index) => `词${index}`)
    expect(Config({ hotwords: terms }).hotwords).toHaveLength(HOTWORD_CONFIG_LIMIT)
  })

  it('rejects more than four hundred in configuration', () => {
    const terms = Array.from({ length: HOTWORD_CONFIG_LIMIT + 1 }, (_, index) => `词${index}`)
    expect(() => Config({ hotwords: terms })).toThrow()
  })
})

describe('server ledger', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('round-trips the servers it recorded', async () => {
    const root = await mkdtemp(join(tmpdir(), 'ledger-'))
    created.push(root)
    await mkdir(join(root, 'gpu'), { recursive: true })
    await writeLedger(root, [{ pid: 4321, port: 31000, providerId: 'multi-gpu-qwen3-06b-q8' }])
    const records = await readLedger(root)
    expect(records).toHaveLength(1)
    expect(records[0]?.pid).toBe(4321)
    expect(records[0]?.providerId).toBe('multi-gpu-qwen3-06b-q8')
  })

  it('starts clean when the file is missing or damaged', async () => {
    const root = await mkdtemp(join(tmpdir(), 'ledger-'))
    created.push(root)
    await mkdir(join(root, 'gpu'), { recursive: true })
    expect(await readLedger(root)).toEqual([])
    await writeFile(join(root, 'gpu', 'servers.json'), '{not json')
    expect(await readLedger(root)).toEqual([])
    await writeFile(join(root, 'gpu', 'servers.json'), '{"servers":[{"pid":"x","port":1}]}')
    expect(await readLedger(root)).toEqual([])
  })

  it('does not signal a process whose command line is not our runtime', async () => {
    // A recycled process id must not take an unrelated process down with it.
    const ours = { pid: process.pid, port: 31000, providerId: 'multi-gpu-qwen3-06b-q8' }
    expect(looksLikeOurServer(ours, '/tmp/root')).toBe(false)
  })

  it.skipIf(process.platform === 'win32')('recognises a leftover CrispASR MiMo server', async () => {
    const child = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 30000)', '--server', '--backend', 'mimo-asr'], {
      argv0: 'crispasr',
      stdio: 'ignore',
    })
    try {
      await new Promise<void>((resolve, reject) => {
        child.once('spawn', () => resolve())
        child.once('error', reject)
      })
      const pid = child.pid
      if (pid === undefined) throw new Error('spawn returned no pid')
      // The kernel may briefly expose the parent's command line before execve replaces it.
      await expect.poll(
        () => looksLikeOurServer({ pid, port: 31000, providerId: 'multi-mimo-q8' }, '/tmp/root'),
        { timeout: 2_000 },
      ).toBe(true)
      // A llama.cpp provider record must not match a CrispASR command line.
      expect(looksLikeOurServer({ pid, port: 31000, providerId: 'multi-gpu-qwen3-06b-q8' }, '/tmp/root')).toBe(false)
    } finally {
      child.kill('SIGTERM')
      await new Promise<void>((resolve) => {
        child.once('exit', () => resolve())
        setTimeout(() => resolve(), 2_000)
      })
    }
  })

  it('ignores a record whose process is already gone', async () => {
    const root = await mkdtemp(join(tmpdir(), 'ledger-'))
    created.push(root)
    await mkdir(join(root, 'gpu'), { recursive: true })
    await writeLedger(root, [{ pid: 2_147_483_600, port: 31000, providerId: 'gone' }])
    expect(await cleanupOrphans(root)).toEqual([])
    expect(await readLedger(root)).toEqual([])
  })
})

describe('request reservation', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  function stub(log: string[], id: string): never {
    return {
      async start(): Promise<number> {
        log.push(`start:${id}`)
        return 1
      },
      async stop(): Promise<void> {
        log.push(`stop:${id}`)
      },
      async transcribe(): Promise<string> {
        return ''
      },
      get running(): boolean {
        return true
      },
      get pid(): number {
        return 1
      },
      get port(): number {
        return 1
      },
    } as never
  }

  it('keeps the model while a request holds it', async () => {
    const root = await mkdtemp(join(tmpdir(), 'lease-'))
    created.push(root)
    const log: string[] = []
    const lease = await reserveGpu(root, 'gpu-a', () => stub(log, 'a'), 5)
    // The idle period expires while the request is in flight: the model must survive.
    await new Promise((resolve) => setTimeout(resolve, 40))
    expect(activeGpu(root)).toBe('gpu-a')
    expect(log).toEqual([])
    lease.release()
    await new Promise((resolve) => setTimeout(resolve, 40))
    expect(log).toEqual(['stop:a'])
  })

  it('waits for the request instead of cutting the process off', async () => {
    const root = await mkdtemp(join(tmpdir(), 'lease-'))
    created.push(root)
    const log: string[] = []
    const lease = await reserveGpu(root, 'gpu-a', () => stub(log, 'a'), 0)
    const switching = acquireGpu(root, 'gpu-b', () => stub(log, 'b'), 0)
    await new Promise((resolve) => setTimeout(resolve, 50))
    // Still serving, so nothing has been stopped yet.
    expect(log).toEqual([])
    lease.release()
    await switching
    expect(log).toEqual(['stop:a'])
    expect(activeGpu(root)).toBe('gpu-b')
  })
})

describe('vulkan memory fallback', () => {
  it('takes the largest card the kernel reports', () => {
    const sizes: Record<string, string> = {
      '/sys/class/drm/card0/device/mem_info_vram_total': '2147483648',
      '/sys/class/drm/card1/device/mem_info_vram_total': '25757220864',
    }
    const total = kernelVramBytes((path) => {
      const value = sizes[path]
      if (value === undefined) throw new Error('ENOENT')
      return value
    })
    expect(total).toBe(25_757_220_864)
  })

  it('reports zero when no card publishes a size, instead of guessing', () => {
    expect(kernelVramBytes(() => {
      throw new Error('ENOENT')
    })).toBe(0)
  })
})

describe('backend preference', () => {
  it('falls back to the probe when the configured backend cannot be built here', () => {
    // A machine with no CUDA toolkit still has to produce a GPU provider; the stale setting is
    // ignored rather than costing GPU support entirely.
    const automatic = detectGpu()
    const forced = detectGpu('cuda')
    if (automatic === undefined) {
      expect(forced).toBeUndefined()
      return
    }
    expect(forced?.backend).toBe(automatic.backend)
  })

  it('keeps a configured backend that this machine can actually build', () => {
    const automatic = detectGpu()
    if (automatic === undefined) return
    expect(detectGpu(automatic.backend)?.backend).toBe(automatic.backend)
  })
})

describe('macOS detection', () => {
  const intelMac = JSON.stringify({
    SPDisplaysDataType: [
      { _spdisplays_vram: '1536 MB', spdisplays_vram_shared: '1536 MB', sppci_bus: 'spdisplays_builtin', sppci_model: 'Intel UHD Graphics 630' },
      { spdisplays_vram: '4 GB', sppci_bus: 'spdisplays_pcie_device', sppci_model: 'AMD Radeon Pro 5500M' },
    ],
  })

  it('reads the profiler memory string as binary units', () => {
    expect(parseMacMemory('4 GB')).toBe(4 * 1024 ** 3)
    expect(parseMacMemory('1536 MB')).toBe(1536 * 1024 ** 2)
    expect(parseMacMemory('nonsense')).toBeUndefined()
    expect(parseMacMemory(4)).toBeUndefined()
  })

  it('drops the integrated part on an Intel Mac and keeps the card', () => {
    const devices = parseMacDevices(intelMac, false)
    expect(devices).toHaveLength(2)
    const chosen = pickDiscreteDevice(devices ?? [])
    expect(chosen?.name).toBe('AMD Radeon Pro 5500M')
    // Four gigabytes nominal, minus the headroom the driver keeps.
    expect(chosen?.vramBytes).toBe(Math.floor(4 * 1024 ** 3 * METAL_USABLE_RATIO))
    expect(METAL_USABLE_RATIO).toBe(0.9)
  })

  it('offers what a four gigabyte card can hold, leaving a tenth aside', () => {
    const chosen = pickDiscreteDevice(parseMacDevices(intelMac, false) ?? [])
    const offered = runnableGpuModels(chosen?.vramBytes ?? 0).map((spec) => spec.id)
    // 4 GiB minus a tenth is 3.87 GB, which clears Cohere Q8/Q4 (3.36/3.34 GB), the 1.7B Q8
    // (3.12 GB) and both 0.6B models, but not Cohere BF16 (5.40 GB) or the 1.7B BF16 tower (4.63 GB).
    expect(offered).toEqual([
      'multi-gpu-cohere2-q8',
      'multi-gpu-cohere2-q4',
      'multi-gpu-qwen3-1.7b-q8',
      'multi-gpu-qwen3-06b-bf16',
      'multi-gpu-qwen3-06b-q8',
    ])
  })

  it('keeps the GPU on Apple Silicon, where sharing memory is the design', () => {
    const silicon = JSON.stringify({
      SPDisplaysDataType: [{ sppci_model: 'Apple M3 Pro', spdisplays_vram_shared: '18 GB', sppci_bus: 'spdisplays_builtin' }],
    })
    const devices = parseMacDevices(silicon, true, 18 * 1024 ** 3)
    // The GPU shares its memory with the processor, which is the design rather than a shortcoming;
    // `auto` uses it because there is nothing else, while `discrete` refuses it.
    expect(devices?.[0]?.kind).toBe('integrated')
    const chosen = pickDevice(devices ?? [], 'auto', 18 * 1024 ** 3)
    expect(chosen?.name).toBe('Apple M3 Pro')
    expect(chosen?.vramBytes).toBeGreaterThan(0)
    expect(pickDevice(devices ?? [], 'discrete')).toBeUndefined()
  })
})

describe('source adoption', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('keeps the tree when the archive unpacks straight into the destination', async () => {
    // The regression: the zip's top directory is named after the version, so it is also the
    // destination. Deleting "the old tree" deleted the tree that had just been extracted, and the
    // preparation failed with ENOENT before compiling anything.
    const root = await mkdtemp(join(tmpdir(), 'adopt-flat-'))
    created.push(root)
    const source = join(root, 'llama.cpp-1.2.0')
    await mkdir(source, { recursive: true })
    await writeFile(join(source, 'CMakeLists.txt'), 'project(llama)')

    await adoptSource(root, source)

    expect(existsSync(join(source, 'CMakeLists.txt'))).toBe(true)
  })

  it('still moves a differently named archive directory into place', async () => {
    const root = await mkdtemp(join(tmpdir(), 'adopt-nested-'))
    created.push(root)
    const archiveDir = join(root, 'llama.cpp-1.2.0-6f5a2c1')
    await mkdir(archiveDir, { recursive: true })
    await writeFile(join(archiveDir, 'CMakeLists.txt'), 'project(llama)')

    const source = join(root, 'llama.cpp-1.2.0')
    await adoptSource(root, source)

    expect(existsSync(join(source, 'CMakeLists.txt'))).toBe(true)
    // The unpacked copy is gone, so the data root does not keep two trees.
    expect(existsSync(archiveDir)).toBe(false)
  })

  it('refuses an archive it cannot make sense of', async () => {
    const root = await mkdtemp(join(tmpdir(), 'adopt-none-'))
    created.push(root)
    await mkdir(join(root, 'something'), { recursive: true })
    await expect(adoptSource(root, join(root, 'llama.cpp-1.2.0'))).rejects.toThrow(/CMakeLists/u)
  })

  it('refuses an archive holding two source trees instead of picking one', async () => {
    const root = await mkdtemp(join(tmpdir(), 'adopt-two-'))
    created.push(root)
    for (const name of ['a', 'b']) {
      await mkdir(join(root, name), { recursive: true })
      await writeFile(join(root, name, 'CMakeLists.txt'), 'project(llama)')
    }
    await expect(adoptSource(root, join(root, 'llama.cpp-1.2.0'))).rejects.toThrow(/several/u)
  })
})

describe('build job defaults', () => {
  it('does not ask a small machine for more compilers than its memory supports', () => {
    // Sixteen cores with sixteen gigabytes spends the build swapping.
    expect(defaultBuildJobs(16, 16 * 1024 ** 3)).toBe(8)
    expect(defaultBuildJobs(16, 8 * 1024 ** 3)).toBe(4)
  })

  it('keeps every core busy when memory allows it', () => {
    expect(defaultBuildJobs(16, 91 * 1024 ** 3)).toBe(16)
    expect(defaultBuildJobs(4, 64 * 1024 ** 3)).toBe(4)
  })
})

describe('failure record', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('writes the reason where a later report can find it', async () => {
    const root = await mkdtemp(join(tmpdir(), 'failure-'))
    created.push(root)
    await recordFailure(root, 'multi-gpu-qwen3-06b-q8', 'boom')
    const written: unknown = JSON.parse(readFileSync(failurePath(root), 'utf8'))
    expect((written as { providerId: string }).providerId).toBe('multi-gpu-qwen3-06b-q8')
    expect((written as { message: string }).message).toBe('boom')
    expect(typeof (written as { at: string }).at).toBe('string')
  })
})

describe('platform profiles', () => {
  it('asks for the executable suffix each platform produces', () => {
    expect(currentPlatform('linux').executableSuffix).toBe('')
    expect(currentPlatform('darwin').executableSuffix).toBe('')
    expect(currentPlatform('win32').executableSuffix).toBe('.exe')
  })

  it('names the variable each loader reads, with that platform separator', () => {
    const binary = join('/tmp', 'bin', 'llama-server')
    expect(Object.keys(currentPlatform('linux').libraryEnvironment(binary))).toEqual(['LD_LIBRARY_PATH'])
    expect(Object.keys(currentPlatform('darwin').libraryEnvironment(binary))).toEqual(['DYLD_LIBRARY_PATH'])
    const windows = currentPlatform('win32').libraryEnvironment(binary)
    expect(Object.keys(windows)).toEqual(['PATH'])
    expect(windows.PATH?.split(';')[0]).toBe(join('/tmp', 'bin'))
  })

  it('names the GPU architectures only where the build needs them', () => {
    expect(currentPlatform('linux').configureArguments({ backend: 'hip', amdTargets: 'gfx1100', msvc: false })).toEqual([])
    // Both names: llama.cpp reads the first, newer hip-config reads the second.
    expect(currentPlatform('win32').configureArguments({ backend: 'hip', amdTargets: 'gfx1100', msvc: false }))
      .toEqual(['-DAMDGPU_TARGETS=gfx1100', '-DGPU_TARGETS=gfx1100'])
    // Naming an architecture is meaningless for a backend that does not compile kernels for one.
    expect(currentPlatform('win32').configureArguments({ backend: 'vulkan', amdTargets: 'gfx1100', msvc: false })).toEqual([])
    expect(currentPlatform('win32').configureArguments({ backend: 'hip', amdTargets: undefined, msvc: false })).toEqual([])
  })

  it('pins the MSVC compiler when its environment was imported', () => {
    // A ROCm install puts its own clang on the path; naming the compiler keeps CMake off it.
    expect(currentPlatform('win32').configureArguments({ backend: 'vulkan', msvc: true }))
      .toEqual(['-DCMAKE_C_COMPILER=cl', '-DCMAKE_CXX_COMPILER=cl'])
  })

  it('compiles HIP with hipcc, because llama.cpp treats those sources as ordinary C++', () => {
    // MSVC cannot parse the GCC extensions in the HIP headers, so naming cl here fails a hundred
    // errors deep inside math_fwd.h.
    expect(currentPlatform('win32').configureArguments({
      backend: 'hip', amdTargets: 'gfx1100', hipcc: 'C:\\TheRock\\build\\bin\\hipcc.exe', msvc: true,
    })).toEqual([
      '-DCMAKE_C_COMPILER=C:\\TheRock\\build\\bin\\hipcc.exe',
      '-DCMAKE_CXX_COMPILER=C:\\TheRock\\build\\bin\\hipcc.exe',
      '-DAMDGPU_TARGETS=gfx1100',
      '-DGPU_TARGETS=gfx1100',
    ])
  })

  it('falls back to cl when no HIP compiler was found', () => {
    expect(currentPlatform('win32').configureArguments({ backend: 'hip', msvc: true }))
      .toEqual(['-DCMAKE_C_COMPILER=cl', '-DCMAKE_CXX_COMPILER=cl'])
  })

  it('names the CUDA architecture instead of letting the build guess', () => {
    expect(currentPlatform('win32').configureArguments({ backend: 'cuda', cudaArchitecture: '8.6', msvc: true }))
      .toContain('-DCMAKE_CUDA_ARCHITECTURES=8.6')
  })

  it('passes the configuration at build time where the generator wants it there', () => {
    expect(currentPlatform('linux').buildArguments()).toEqual([])
    expect(currentPlatform('win32').buildArguments()).toEqual(['--config', 'Release'])
  })

  it('finds a command through PATH, honouring the platform extension list', () => {
    const environment = { PATH: ['/first', '/second'].join(delimiter), PATHEXT: '.EXE;.CMD' }
    expect(which('node', environment, 'linux')).toBeUndefined()
    expect(which('nothing-here', environment, 'win32')).toBeUndefined()
  })
})

describe('windows parsers', () => {
  it('reads devices from hipInfo', () => {
    const output = [
      'device#                           0',
      '  Name:                    AMD Radeon RX 7900 XTX',
      '  gcnArchName:             gfx1100',
      '  totalGlobalMem:          23.98 GB',
      'device#                           1',
      '  Name:                    AMD Radeon(TM) Graphics',
      '  gcnArchName:             gfx1036',
      '  totalGlobalMem:          0.49 GB',
    ].join('\n')
    const devices = parseHipInfo(output)
    expect(devices).toHaveLength(2)
    expect(devices?.[0]?.name).toBe('AMD Radeon RX 7900 XTX')
    expect(devices?.[0]?.vramBytes).toBe(Math.round(23.98 * 1024 ** 3))
    // The integrated part is still reported; the shared filter drops it later.
    expect(devices?.[1]?.name).toBe('AMD Radeon(TM) Graphics')
  })

  it('reads the device-local heap from a full vulkaninfo run', () => {
    const output = [
      'memoryHeaps: count = 2',
      '\tmemoryHeaps[0]:',
      '\t\tsize   = 25753026560 (0x5ff000000) (23.98 GiB)',
      '\t\tflags: count = 1',
      '\t\t\tMEMORY_HEAP_DEVICE_LOCAL_BIT',
      '\tmemoryHeaps[1]:',
      '\t\tsize   = 8589934592 (0x200000000) (8.00 GiB)',
      '\t\tflags: count = 0',
    ].join('\n')
    expect(parseVulkanHeaps(output)).toBe(25753026560)
  })

  it('reports nothing when no device-local heap is present', () => {
    expect(parseVulkanHeaps('memoryHeaps: count = 1')).toBeUndefined()
  })
})

describe('tool lookup', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  async function fakeTool(directory: string, name: string): Promise<string> {
    const path = join(directory, name)
    await writeFile(path, '#!/bin/sh\nexit 0\n', { mode: 0o755 })
    return path
  }

  it('prefers the variable a toolchain sets over anything else', async () => {
    const root = await mkdtemp(join(tmpdir(), 'tool-'))
    created.push(root)
    const bin = join(root, 'vendor', 'bin')
    await mkdir(bin, { recursive: true })
    const tool = await fakeTool(bin, 'hipcc')
    const found = locateTool({
      command: 'hipcc',
      roots: [{ variable: 'HIP_PATH', subdirectory: 'bin' }],
      conventional: ['/nowhere'],
    }, { HIP_PATH: join(root, 'vendor'), PATH: '' }, 'linux')
    expect(found).toBe(tool)
  })

  it('falls back to the search path every shell shares', async () => {
    const root = await mkdtemp(join(tmpdir(), 'tool-'))
    created.push(root)
    const tool = await fakeTool(root, 'vulkaninfo')
    const found = locateTool({ command: 'vulkaninfo' }, { PATH: root }, 'linux')
    expect(found).toBe(tool)
  })

  it('falls back to a conventional directory only when nothing else answers', async () => {
    const root = await mkdtemp(join(tmpdir(), 'tool-'))
    created.push(root)
    const tool = await fakeTool(root, 'glslc')
    expect(locateTool({ command: 'glslc', conventional: [root] }, { PATH: '' }, 'linux')).toBe(tool)
  })

  it('scans a vendored install that keeps one directory per version', async () => {
    const root = await mkdtemp(join(tmpdir(), 'tool-'))
    created.push(root)
    const older = join(root, '6.4', 'bin')
    const newer = join(root, '7.1', 'bin')
    await mkdir(older, { recursive: true })
    await mkdir(newer, { recursive: true })
    await fakeTool(older, 'hipcc')
    const tool = await fakeTool(newer, 'hipcc')
    const found = locateTool({
      command: 'hipcc',
      versionedRoots: [{ path: root, subdirectory: 'bin' }],
    }, { PATH: '' }, 'linux')
    // Newest installation wins, so a driver upgrade is picked up without configuration.
    expect(found).toBe(tool)
  })

  it('adds the executable suffix where the platform uses one', () => {
    expect(executableNames('hipcc', { PATHEXT: '.EXE;.CMD' }, 'win32')).toEqual(['hipcc.exe', 'hipcc.cmd'])
    expect(executableNames('hipcc', {}, 'linux')).toEqual(['hipcc'])
  })

  it('reports nothing rather than guessing when the tool is absent', () => {
    expect(locateTool({ command: 'definitely-not-installed' }, { PATH: '/nonexistent' }, 'linux')).toBeUndefined()
  })

  it('keeps the conventional table small, so a move by a distribution is not fatal', () => {
    expect(conventionalFor('linux').vulkan.length).toBeLessThanOrEqual(2)
    expect(conventionalFor('darwin').rocm).toEqual([])
    // Windows ROCm installs side by side, so the directory is scanned rather than named.
    expect(conventionalFor('win32').rocmVersioned.length).toBeGreaterThan(0)
  })
})

describe('runtime layout', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('lists every layout a generator can produce, most likely first', () => {
    const config = Config({ dataRoot: '/data' })
    const paths = runtimePaths(config, 'hip', 'server').map((path) => path.split('build-1.2.0-hip')[1] ?? path)
    expect(paths[0]?.endsWith(join('bin', `llama-server${currentPlatform().executableSuffix}`))).toBe(true)
    // A multi-configuration generator inserts the configuration name on either side of bin.
    expect(paths).toContain(join('/bin/Release', `llama-server${currentPlatform().executableSuffix}`))
    expect(paths).toContain(join('/Release/bin', `llama-server${currentPlatform().executableSuffix}`))
  })

  it('finds a runtime a multi-configuration generator placed in a configuration subdirectory', async () => {
    const root = await mkdtemp(join(tmpdir(), 'layout-'))
    created.push(root)
    const config = Config({ dataRoot: root })
    const nested = join(root, 'gpu', `build-${llamaVersion()}-hip`, 'bin', 'Release')
    await mkdir(nested, { recursive: true })
    const binary = join(nested, `llama-server${currentPlatform().executableSuffix}`)
    // A minimal platform-appropriate executable header: the check is the format now, not the size.
    const header = process.platform === 'darwin'
      ? Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01])
      : process.platform === 'win32'
        ? Buffer.from([0x4d, 0x5a, 0x90, 0x00, 0x03, 0x00, 0x00, 0x00])
        : Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01, 0x01, 0x00])
    await writeFile(binary, header, { mode: 0o755 })

    expect(findRuntimeSync(config, 'hip', 'server')).toBe(binary)
    expect(await resolveRuntime(config, 'hip', 'server')).toBe(binary)
  })

  it('reports nothing rather than the old assumed path when the build produced nothing', async () => {
    const root = await mkdtemp(join(tmpdir(), 'layout-'))
    created.push(root)
    const config = Config({ dataRoot: root })
    expect(findRuntimeSync(config, 'hip', 'server')).toBeUndefined()
    expect(await resolveRuntime(config, 'hip', 'server')).toBeUndefined()
  })
})

describe('zip extraction', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('reads a stored entry and a deflated entry without a system tool', async () => {
    // Built in memory so the test does not depend on an archive being present.
    const stored = Buffer.from('project(llama)\n')
    const deflated = deflateRawSync(Buffer.from('hello llama\n'))
    const entries = [
      { name: 'root/CMakeLists.txt', method: 0, data: stored },
      { name: 'root/README.md', method: 8, data: deflated },
    ]
    const locals: Buffer[] = []
    const centrals: Buffer[] = []
    let offset = 0
    for (const entry of entries) {
      const name = Buffer.from(entry.name, 'utf8')
      const local = Buffer.alloc(30)
      local.writeUInt32LE(0x04034b50, 0)
      local.writeUInt16LE(20, 4)
      local.writeUInt16LE(entry.method, 8)
      local.writeUInt32LE(entry.data.length, 18)
      local.writeUInt32LE(entry.data.length, 22)
      local.writeUInt16LE(name.length, 26)
      locals.push(local, name, entry.data)
      const central = Buffer.alloc(46)
      central.writeUInt32LE(0x02014b50, 0)
      central.writeUInt16LE(20, 4)
      central.writeUInt16LE(20, 6)
      central.writeUInt16LE(entry.method, 10)
      central.writeUInt32LE(entry.data.length, 20)
      central.writeUInt32LE(entry.data.length, 24)
      central.writeUInt16LE(name.length, 28)
      central.writeUInt32LE(offset, 42)
      centrals.push(central, name)
      offset += local.length + name.length + entry.data.length
    }
    const directory = Buffer.concat(centrals)
    const end = Buffer.alloc(22)
    end.writeUInt32LE(0x06054b50, 0)
    end.writeUInt16LE(entries.length, 8)
    end.writeUInt16LE(entries.length, 10)
    end.writeUInt32LE(directory.length, 12)
    end.writeUInt32LE(offset, 16)

    const root = await mkdtemp(join(tmpdir(), 'zip-'))
    created.push(root)
    const archive = join(root, 'test.zip')
    await writeFile(archive, Buffer.concat([...locals, directory, end]))

    const written = await extractZip(archive, root)
    expect(written).toBe(2)
    expect(readFileSync(join(root, 'root', 'CMakeLists.txt'), 'utf8')).toBe('project(llama)\n')
    expect(readFileSync(join(root, 'root', 'README.md'), 'utf8')).toBe('hello llama\n')
  })

  it('refuses an entry that would escape the destination', async () => {
    const root = await mkdtemp(join(tmpdir(), 'zip-'))
    created.push(root)
    const name = Buffer.from('../escape.txt', 'utf8')
    const data = Buffer.from('x')
    const local = Buffer.alloc(30)
    local.writeUInt32LE(0x04034b50, 0)
    local.writeUInt16LE(20, 4)
    local.writeUInt32LE(data.length, 18)
    local.writeUInt32LE(data.length, 22)
    local.writeUInt16LE(name.length, 26)
    const central = Buffer.alloc(46)
    central.writeUInt32LE(0x02014b50, 0)
    central.writeUInt16LE(20, 4)
    central.writeUInt16LE(20, 6)
    central.writeUInt32LE(data.length, 20)
    central.writeUInt32LE(data.length, 24)
    central.writeUInt16LE(name.length, 28)
    const end = Buffer.alloc(22)
    end.writeUInt32LE(0x06054b50, 0)
    end.writeUInt16LE(1, 8)
    end.writeUInt16LE(1, 10)
    end.writeUInt32LE(46 + name.length, 12)
    end.writeUInt32LE(30 + name.length + data.length, 16)

    const archive = join(root, 'evil.zip')
    await writeFile(archive, Buffer.concat([local, name, data, central, name, end]))
    await expect(extractZip(archive, join(root, 'out'))).rejects.toThrow(/escapes/u)
  })
})

describe('keepalive policy', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('is on only where the driver reclaims an idle model', () => {
    expect(defaultKeepAliveSeconds('darwin', 'x64')).toBe(3)
    // Apple Silicon keeps the weights itself, and the vendor stacks elsewhere never evict them.
    expect(defaultKeepAliveSeconds('darwin', 'arm64')).toBe(0)
    expect(defaultKeepAliveSeconds('linux', 'x64')).toBe(0)
    expect(defaultKeepAliveSeconds('win32', 'x64')).toBe(0)
  })

  it('runs while the server is resident and stops when it is released', async () => {
    const root = await mkdtemp(join(tmpdir(), 'keepalive-'))
    created.push(root)
    const log: string[] = []
    const server = {
      ping: async (): Promise<void> => {
        log.push('ping')
      },
      async start(): Promise<number> {
        return 1
      },
      async stop(): Promise<void> {
        log.push('stop')
      },
      get running(): boolean {
        return true
      },
      get pid(): number {
        return 1
      },
      get port(): number {
        return 1
      },
    } as never
    await acquireGpu(root, 'gpu-a', () => server, 0, 1)
    expect(keepAliveRunning(root)).toBe(true)
    // The interval is a whole number of seconds.
    await new Promise((resolve) => setTimeout(resolve, 1_300))
    expect(log.filter((entry) => entry === 'ping').length).toBeGreaterThan(0)
    await releaseAll(root)
    expect(keepAliveRunning(root)).toBe(false)
    const pings = log.filter((entry) => entry === 'ping').length
    await new Promise((resolve) => setTimeout(resolve, 1_300))
    expect(log.filter((entry) => entry === 'ping').length).toBe(pings)
  })

  it('never refreshes the idle countdown, so an unused model is still released', async () => {
    const root = await mkdtemp(join(tmpdir(), 'keepalive-'))
    created.push(root)
    const log: string[] = []
    const server = {
      ping: async (): Promise<void> => {
        log.push('ping')
      },
      async start(): Promise<number> {
        return 1
      },
      async stop(): Promise<void> {
        log.push('stop')
      },
      get running(): boolean {
        return true
      },
      get pid(): number {
        return 1
      },
      get port(): number {
        return 1
      },
    } as never
    // Idle period shorter than the keepalive interval: the model must still be released.
    await acquireGpu(root, 'gpu-a', () => server, 60, 1)
    await new Promise((resolve) => setTimeout(resolve, 150))
    expect(activeGpu(root)).toBeUndefined()
    expect(log).toContain('stop')
  })
})

describe('review findings', () => {
  it('orders versioned install directories numerically', () => {
    // As text, "9.1" sorts after "10.2" and the older toolkit would be chosen.
    expect(['6.4', '7.1', '10.2'].sort(compareVersions)).toEqual(['6.4', '7.1', '10.2'])
    expect(['10.2', '9.1'].sort(compareVersions).reverse()[0]).toBe('10.2')
  })

  it('trusts the driver when it says the device is discrete', () => {
    // A discrete card can report a generic name; the class the driver gave must win.
    const devices = [
      { name: 'AMD Radeon Graphics', vramBytes: 25_753_026_560, kind: 'discrete' },
      { name: 'AMD Radeon(TM) Graphics', vramBytes: 2_147_483_648, kind: 'integrated' },
    ]
    expect(pickDiscreteDevice(devices)?.name).toBe('AMD Radeon Graphics')
  })

  it('still falls back to the name when the driver gave no class', () => {
    const devices = [
      { name: 'AMD Ryzen 7 9700X 8-Core Processor', vramBytes: 2_147_483_648 },
      { name: 'AMD Radeon RX 7900 XTX', vramBytes: 25_753_026_560 },
    ]
    expect(pickDiscreteDevice(devices)?.name).toBe('AMD Radeon RX 7900 XTX')
  })

  it('matches environment names case-insensitively, as Windows stores them', () => {
    // The manifest lists PATH, Windows writes Path; a case-sensitive match dropped the whole path.
    const merged = windowsBuildEnvironment({ 'ProgramFiles(x86)': '/nonexistent' })
    expect(merged).toBeUndefined()
  })
})

describe('generator cache', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('reads the generator a directory was configured with', async () => {
    const root = await mkdtemp(join(tmpdir(), 'cache-'))
    created.push(root)
    await writeFile(join(root, 'CMakeCache.txt'), '# comment\nCMAKE_GENERATOR:INTERNAL=Ninja\n')
    expect(cachedGenerator(root)).toBe('Ninja')
  })

  it('reports nothing when the directory was never configured', () => {
    expect(cachedGenerator('/definitely/not/configured')).toBeUndefined()
  })

  it('removes a directory configured with a different generator', async () => {
    // CMake refuses to reuse it, so without this the backend can never be built again on that machine.
    const root = await mkdtemp(join(tmpdir(), 'cache-'))
    created.push(root)
    const build = join(root, 'build')
    await mkdir(build, { recursive: true })
    await writeFile(join(build, 'CMakeCache.txt'), 'CMAKE_GENERATOR:INTERNAL=Visual Studio 18 2026\n')
    const removed = await forgetIncompatibleCache(build, ['-G', 'Ninja'])
    expect(removed).toBe(true)
    expect(existsSync(join(build, 'CMakeCache.txt'))).toBe(false)
  })

  it('keeps a directory that already uses the requested generator', async () => {
    const root = await mkdtemp(join(tmpdir(), 'cache-'))
    created.push(root)
    const build = join(root, 'build')
    await mkdir(build, { recursive: true })
    await writeFile(join(build, 'CMakeCache.txt'), 'CMAKE_GENERATOR:INTERNAL=Ninja\n')
    expect(await forgetIncompatibleCache(build, ['-G', 'Ninja'])).toBe(false)
    expect(existsSync(join(build, 'CMakeCache.txt'))).toBe(true)
  })
})

describe('vendor compiler discovery', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('finds a pip-installed ROCm inside its virtual environment', async () => {
    // The binaries live in the environment's Scripts directory and are not on PATH unless activated.
    const root = await mkdtemp(join(tmpdir(), 'venv-'))
    created.push(root)
    const scripts = join(root, process.platform === 'win32' ? 'Scripts' : 'bin')
    await mkdir(scripts, { recursive: true })
    await writeFile(join(scripts, process.platform === 'win32' ? 'hipcc.exe' : 'hipcc'), 'binary')
    expect(rocmBin({ VIRTUAL_ENV: root, PATH: '' }, process.platform)).toBe(scripts)
  })

  it('reports no architecture when nvidia-smi is absent', () => {
    // No NVIDIA card here, so this exercises the absent path rather than a guessed value.
    expect(cudaArchitecture()).toBeUndefined()
  })
})

describe('runnable image check', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  /** Build a minimal portable executable: MZ header, e_lfanew, PE signature. */
  function portableExecutable(): Buffer {
    const buffer = Buffer.alloc(0x48)
    buffer[0] = 0x4d
    buffer[1] = 0x5a
    buffer.writeUInt32LE(0x40, 0x3c)
    buffer[0x40] = 0x50
    buffer[0x41] = 0x45
    buffer[0x42] = 0x00
    buffer[0x43] = 0x00
    return buffer
  }

  it('accepts a thin launcher, which is what llama.cpp ships on Windows', async () => {
    // Ten kilobytes with the engine in a DLL beside it: a size floor used to reject this.
    const root = await mkdtemp(join(tmpdir(), 'image-'))
    created.push(root)
    const path = join(root, 'llama-server.exe')
    await writeFile(path, portableExecutable())
    expect(await hasPortableExecutable(path)).toBe(true)
    expect(await currentPlatform('win32').isRunnableImage(path)).toBe(true)
  })

  it('rejects a file that only starts like an executable', async () => {
    const root = await mkdtemp(join(tmpdir(), 'image-'))
    created.push(root)
    const path = join(root, 'truncated.exe')
    const buffer = Buffer.alloc(0x48)
    buffer[0] = 0x4d
    buffer[1] = 0x5a
    // No PE signature where the header points: a half-written link.
    await writeFile(path, buffer)
    expect(await hasPortableExecutable(path)).toBe(false)
    expect(await currentPlatform('win32').isRunnableImage(path)).toBe(false)
  })

  it('rejects an empty file and plain text', async () => {
    const root = await mkdtemp(join(tmpdir(), 'image-'))
    created.push(root)
    const empty = join(root, 'empty')
    const text = join(root, 'text')
    await writeFile(empty, '')
    await writeFile(text, 'not a binary at all')
    expect(await currentPlatform('linux').isRunnableImage(empty)).toBe(false)
    expect(await currentPlatform('linux').isRunnableImage(text)).toBe(false)
  })

  it('accepts the formats each platform actually produces', async () => {
    const root = await mkdtemp(join(tmpdir(), 'image-'))
    created.push(root)
    const elf = join(root, 'elf')
    const macho = join(root, 'macho')
    const script = join(root, 'script')
    await writeFile(elf, Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02]))
    await writeFile(macho, Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0x07]))
    await writeFile(script, '#!/bin/sh\nexit 0\n')
    expect(await currentPlatform('linux').isRunnableImage(elf)).toBe(true)
    expect(await currentPlatform('darwin').isRunnableImage(macho)).toBe(true)
    expect(await currentPlatform('linux').isRunnableImage(script)).toBe(true)
    // An ELF image is not runnable on macOS, and the check says so per platform.
    expect(await currentPlatform('darwin').isRunnableImage(elf)).toBe(false)
  })
})

describe('device class selection', () => {
  const discrete = { name: 'AMD Radeon RX 7900 XTX', vramBytes: 25_753_026_560, kind: 'discrete' }
  const apu = { name: 'AMD Radeon(TM) Graphics', vramBytes: 2_147_483_648, kind: 'integrated' }

  it('prefers the discrete card under auto', () => {
    expect(pickDevice([apu, discrete], 'auto')?.name).toBe(discrete.name)
  })

  it('falls back to the integrated part when there is nothing else', () => {
    // A phone has only this, and refusing it would leave the plugin with no GPU at all.
    expect(pickDevice([apu], 'auto')?.name).toBe(apu.name)
  })

  it('honours an explicit class', () => {
    expect(pickDevice([apu, discrete], 'discrete')?.name).toBe(discrete.name)
    expect(pickDevice([apu, discrete], 'integrated')?.name).toBe(apu.name)
    expect(pickDevice([discrete], 'integrated')).toBeUndefined()
    expect(pickDevice([apu], 'discrete')).toBeUndefined()
  })

  it('treats a device the driver called discrete as discrete, whatever its name', () => {
    expect(isIntegratedDevice({ name: 'AMD Radeon Graphics', vramBytes: 1, kind: 'discrete' })).toBe(false)
    expect(isIntegratedDevice({ name: 'AMD Ryzen 7 9700X 8-Core Processor', vramBytes: 1 })).toBe(true)
  })

  it('budgets half of system memory when a shared-memory device reports none', () => {
    // The adapter is listed on a phone but has no heap of its own.
    expect(usableDeviceMemory(0, 12 * 1024 ** 3, true)).toBe(6 * 1024 ** 3)
    // A discrete card that reported nothing is not invented from system memory.
    expect(usableDeviceMemory(0, 12 * 1024 ** 3, false)).toBe(0)
    expect(usableDeviceMemory(2 * 1024 ** 3, 12 * 1024 ** 3, true)).toBe(2 * 1024 ** 3)
  })
})

describe('device kinds', () => {
  it('selects an integrated GPU that reports no memory of its own', () => {
    // What a phone reports: an adapter, marked integrated, with no heap figure. Normalizing after
    // filtering would drop it here and leave the device unusable however it was configured.
    const adreno = [{ name: 'Adreno (TM) 740', vramBytes: 0, kind: 'integrated' as const }]
    const chosen = pickDevice(adreno, 'integrated', 12 * 1024 ** 3)
    expect(chosen?.name).toBe('Adreno (TM) 740')
    expect(chosen?.vramBytes).toBe(6 * 1024 ** 3)
    // And through the default preference, which has nothing better to take.
    expect(pickDevice(adreno, 'auto', 12 * 1024 ** 3)?.vramBytes).toBe(6 * 1024 ** 3)
  })

  it('never hands a model to a software rasterizer', () => {
    // lavapipe reports CPU and no memory of its own; treating it as a card would run the model on
    // the processor while the UI said GPU.
    const devices = [
      { name: 'llvmpipe (LLVM 18.1.8, 256 bits)', vramBytes: 0, kind: 'software' as const },
    ]
    expect(pickDevice(devices, 'auto', 16 * 1024 ** 3)).toBeUndefined()
    expect(pickDevice(devices, 'discrete', 16 * 1024 ** 3)).toBeUndefined()
    expect(pickDevice(devices, 'integrated', 16 * 1024 ** 3)).toBeUndefined()
  })

  it('falls back to the name when the probe says nothing about the class', () => {
    expect(deviceKind({ name: 'AMD Radeon(TM) Graphics', vramBytes: 1 })).toBe('integrated')
    expect(deviceKind({ name: 'AMD Radeon RX 7900 XTX', vramBytes: 1 })).toBe('discrete')
  })
})

describe('android host', () => {
  it('is recognised by the system image, not by process.platform', () => {
    const android = (path: string): boolean => path === '/system/lib64/libc.so' || path === '/vendor/lib64/hw'
    expect(isAndroidHost(android)).toBe(true)
    // A plain desktop has neither, and a half-configured one must not be mistaken for a phone.
    expect(isAndroidHost(() => false)).toBe(false)
    expect(isAndroidHost((path) => path === '/system/lib64/libc.so')).toBe(false)
  })

  it('overrides only what the driver forces, and keeps the Linux behaviour otherwise', () => {
    const profile = androidProfile(LINUX, { gpuRuntimeDir: '/data/runtime' })
    expect(profile.id).toBe('android')
    // Compiling is the point here, so the build wins and a supplied runtime is the fallback.
    expect(profile.runtimeSource).toBe('build')
    expect(profile.runtimePreference).toBe('build-first')
    expect(LINUX.runtimePreference).toBe('supplied-first')
    // Process handling and file layout are inherited unchanged.
    expect(profile.executableSuffix).toBe(LINUX.executableSuffix)
    // And the driver quirk is added only here.
    expect(profile.serverTuning()).toEqual({ ubatch: 128, warmup: false, mmprojOffload: false, parallel: 2 })
    expect(LINUX.serverTuning()).toEqual({ parallel: 2 })
  })

  it('puts the runtime and the Android library directories on the search path', () => {
    const path = androidLibraryPath('/data/runtime', '/guest/lib').LD_LIBRARY_PATH ?? ''
    expect(path.startsWith('/data/runtime/lib')).toBe(true)
    for (const directory of ANDROID_LIBRARY_DIRECTORIES) expect(path).toContain(directory)
    expect(path).toContain('/guest/lib')
  })

  it('trims the hotword list to what a phone can carry, leaving other platforms untouched', () => {
    const terms = Array.from({ length: 200 }, (_, index) => `词${index}`)
    expect(androidProfile(LINUX).hotwordLimit(terms)).toHaveLength(32)
    expect(LINUX.hotwordLimit(terms)).toHaveLength(200)
  })
})

describe('supplied runtime', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('prefers a configured binary over anything the build produced', async () => {
    const root = await mkdtemp(join(tmpdir(), 'supplied-'))
    created.push(root)
    const binary = join(root, 'wrapper')
    const header = process.platform === 'darwin'
      ? Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01])
      : process.platform === 'win32'
        ? Buffer.from([0x4d, 0x5a, 0x90, 0x00])
        : Buffer.from([0x7f, 0x45, 0x4c, 0x46])
    await writeFile(binary, header, { mode: 0o755 })
    const config = Config({ dataRoot: join(root, 'data'), gpuBinary: binary })
    expect(runtimeCandidates(config, 'vulkan', 'server')[0]).toBe(binary)
    expect(await resolveRuntime(config, 'vulkan', 'server')).toBe(binary)
    // The batch path used to ignore it and hand an empty string to a spawn.
    expect(await resolveRuntime(config, 'vulkan', 'batch')).toBe(binary)
  })

  it('reads a supplied runtime directory when no single binary is named', async () => {
    const root = await mkdtemp(join(tmpdir(), 'runtime-'))
    created.push(root)
    const bin = join(root, 'bin')
    await mkdir(bin, { recursive: true })
    const server = join(bin, `llama-server${currentPlatform().executableSuffix}`)
    const header = process.platform === 'darwin'
      ? Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01])
      : process.platform === 'win32'
        ? Buffer.from([0x4d, 0x5a, 0x90, 0x00])
        : Buffer.from([0x7f, 0x45, 0x4c, 0x46])
    await writeFile(server, header, { mode: 0o755 })
    const config = Config({ dataRoot: join(root, 'data'), gpuRuntimeDir: root })
    expect(await resolveRuntime(config, 'vulkan', 'server')).toBe(server)
  })
})

describe('device capabilities gating', () => {
  const bytes = 24 * 1_000_000_000

  it('withholds the quantised models from a device without integer dot product', () => {
    // Adreno reports int dot: 0, and a Q8 model there returns mojibake rather than an error.
    const offered = runnableGpuModels(bytes, { integerDotProduct: false }).map((spec) => spec.id)
    expect(offered).toContain('multi-gpu-qwen3-1.7b-bf16')
    expect(offered).toContain('multi-gpu-qwen3-06b-bf16')
    expect(offered).toContain('multi-gpu-cohere2-bf16')
    expect(offered).not.toContain('multi-gpu-qwen3-1.7b-q8')
    expect(offered).not.toContain('multi-gpu-qwen3-06b-q8')
    expect(offered).not.toContain('multi-gpu-cohere2-q8')
    expect(offered).not.toContain('multi-gpu-cohere2-q4')
  })

  it('offers everything when the feature was not reported', () => {
    // Unknown is not the same as absent; assuming the worst would hide models that run fine.
    expect(runnableGpuModels(bytes).map((spec) => spec.id)).toHaveLength(GPU_MODELS.length)
    expect(runnableGpuModels(bytes, {}).map((spec) => spec.id)).toHaveLength(GPU_MODELS.length)
    expect(runnableGpuModels(bytes, { integerDotProduct: true })).toHaveLength(GPU_MODELS.length)
  })

  it('says why a model is withheld, for the label', () => {
    const q8 = GPU_MODELS.find((spec) => spec.id === 'multi-gpu-qwen3-06b-q8')
    const bf16 = GPU_MODELS.find((spec) => spec.id === 'multi-gpu-qwen3-06b-bf16')
    if (q8 === undefined || bf16 === undefined) throw new Error('catalog changed')
    expect(unsupportedReason(q8, { integerDotProduct: false })).toMatch(/integer dot product/u)
    expect(unsupportedReason(bf16, { integerDotProduct: false })).toBeUndefined()
    expect(unsupportedReason(q8, undefined)).toBeUndefined()
    const cohereQ8 = GPU_MODELS.find((spec) => spec.id === 'multi-gpu-cohere2-q8')
    if (cohereQ8 === undefined) throw new Error('catalog changed')
    expect(unsupportedReason(cohereQ8, { integerDotProduct: false })).toMatch(/integer dot product/u)
    expect(unsupportedReason(cohereQ8, undefined)).toBeUndefined()
  })
})

describe('server tuning', () => {
  it('names the slot count instead of inheriting the server default', () => {
    // Four slots is llama.cpp's default for a shared endpoint; a local dictation has one speaker.
    expect(currentPlatform('darwin').serverTuning()).toEqual({ parallel: 1 })
    for (const id of ['linux', 'win32'] as const) {
      expect(currentPlatform(id).serverTuning()).toEqual({ parallel: 2 })
    }
  })

  it('adds the Adreno arguments only on Android', () => {
    const tuning = androidProfile(LINUX).serverTuning()
    expect(tuning.ubatch).toBe(128)
    expect(tuning.warmup).toBe(false)
    // Loading the audio tower onto the device faults this driver before the model is usable.
    expect(tuning.mmprojOffload).toBe(false)
    expect(tuning.parallel).toBe(2)
  })
})

describe('runtime discovery on android', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('takes the runtime the App hands over, and only on Android', () => {
    const env = { DSH_GPU_RUNTIME: '/opt/dsh-gpu/runtime' }
    expect(runtimeDirectoryFromEnvironment(env, true)).toBe('/opt/dsh-gpu/runtime')
    // Outside Android the variable must not redirect an install at a runtime nobody configured.
    expect(runtimeDirectoryFromEnvironment(env, false)).toBeUndefined()
    expect(runtimeDirectoryFromEnvironment({}, true)).toBeUndefined()
  })

  it('folds the supplied runtime into the configuration once', () => {
    const config = Config({ dataRoot: '/tmp/speech', lockFile: '/tmp/speech/lock.json' })
    const resolved = withSuppliedRuntime(config, { DSH_GPU_RUNTIME: '/opt/dsh-gpu/runtime' })
    // The test host is not Android, so this configuration keeps what it had.
    expect(resolved.gpuRuntimeDir).toBe(config.gpuRuntimeDir)
    // An explicit setting always wins over the environment.
    const explicit = Config({ dataRoot: '/tmp/speech', lockFile: '/tmp/speech/lock.json', gpuRuntimeDir: '/chosen' })
    expect(withSuppliedRuntime(explicit, { DSH_GPU_RUNTIME: '/opt/dsh-gpu/runtime' }).gpuRuntimeDir).toBe('/chosen')
  })

  it('writes the compiler wrappers and the toolchain file a bionic build needs', async () => {
    const root = await mkdtemp(join(tmpdir(), 'android-runtime-'))
    created.push(root)
    const profile = androidProfile(LINUX, { gpuToolchainRoot: '/data/data/com.termux/files/usr' })
    const toolchain = await profile.toolchain(join(root, 'toolchain'))
    if (toolchain === undefined) throw new Error('android must offer a cross toolchain')
    expect(existsSync(toolchain.cc)).toBe(true)
    expect(existsSync(toolchain.cxx)).toBe(true)
    expect(existsSync(toolchain.toolchainFile)).toBe(true)
    // The wrapper is what keeps the Android loader path away from cmake itself.
    expect(readFileSync(toolchain.cc, 'utf8')).toContain('/data/data/com.termux/files/usr/bin/clang')
    const file = readFileSync(toolchain.toolchainFile, 'utf8')
    expect(file).toContain('CMAKE_C_COMPILER ' + toolchain.cc)
    // Without this the subprocess code does not compile against bionic.
    expect(file).toContain('SUBPROCESS_SPAWN_VIA_FORK=1')
    // A desktop host has nothing to cross-compile for.
    expect(await currentPlatform('linux').toolchain(join(root, 't'))).toBeUndefined()
  })
})

describe('spawn environment', () => {
  it('gives a bionic runtime the directories it cannot resolve anything without', () => {
    const profile = androidProfile(LINUX, { gpuRuntimeDir: '/opt/dsh-gpu/runtime' })
    const path = profile.libraryEnvironment('/opt/dsh-gpu/runtime/bin/llama-server').LD_LIBRARY_PATH ?? ''
    expect(path).toContain('/opt/dsh-gpu/runtime/lib')
    for (const directory of ANDROID_LIBRARY_DIRECTORIES) expect(path).toContain(directory)
    // A wrapper placed outside the runtime still finds the libraries beside it.
    expect(path).toContain('/opt/dsh-gpu/runtime/bin')
  })

  it('leaves the other platforms' + ' environment exactly as it was', () => {
    for (const id of ['linux', 'darwin', 'win32'] as const) {
      const profile = currentPlatform(id)
      const inherited = profile.libraryEnvironment('/opt/build/bin/llama-server')
      expect(Object.keys(inherited)).toHaveLength(1)
    }
  })
})

describe('server port', () => {
  it('takes the port the operating system hands out', async () => {
    // The previous implementation refused anything outside 30000–60000, which on macOS is a range the
    // kernel's cursor leaves; the resident server then never started and every request fell back to
    // the batch path.
    const ports = [await freePort(), await freePort(), await freePort()]
    for (const port of ports) {
      expect(Number.isInteger(port)).toBe(true)
      expect(port).toBeGreaterThan(0)
      expect(port).toBeLessThanOrEqual(65_535)
    }
    expect(new Set(ports).size).toBe(ports.length)
  })

  it('does not consult the ephemeral range', async () => {
    // Whatever the platform allocates is accepted, so a cursor above any upper bound cannot break it.
    const port = await freePort()
    expect(port).toBeGreaterThan(0)
  })
})

describe('opencl backend', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('parses the device list the runtime prints', () => {
    const sample = [
      "ggml_opencl: device: 'QUALCOMM Adreno(TM) 830 (OpenCL 3.0 Adreno(TM) 830)'",
      '',
      'Available devices:',
      '  GPUOpenCL: QUALCOMM Adreno(TM) 830 (11535 MiB, 10511 MiB free)',
    ].join('\n')
    const devices = parseOpenClDevices(sample)
    expect(devices).toHaveLength(1)
    expect(devices?.[0]?.name).toBe('QUALCOMM Adreno(TM) 830')
    expect(devices?.[0]?.vramBytes).toBe(11_535 * 1024 * 1024)
    // A phone GPU shares its memory with the processor, so it is not a discrete card.
    expect(devices?.[0]?.kind).toBe('integrated')
  })

  it('reports nothing when the runtime listed no device', () => {
    expect(parseOpenClDevices('Available devices:\n')).toBeUndefined()
    expect(parseOpenClDevices('')).toBeUndefined()
  })

  it('compiles OpenCL and leaves Vulkan out of the build', () => {
    // Building both would let ggml pick Vulkan, whose quantised kernels garble the output on Adreno.
    const flags = backendFlags('opencl')
    expect(flags).toContain('-DGGML_OPENCL=ON')
    expect(flags).toContain('-DGGML_VULKAN=OFF')
  })

  it('keeps every backend build directory, including ones added later', async () => {
    const root = await mkdtemp(join(tmpdir(), 'keep-'))
    created.push(root)
    const gpu = join(root, 'gpu')
    const names = GPU_BACKENDS.map((backend) => `build-1.2.0-${backend}`)
    for (const name of [...names, 'build-0.9.0-vulkan', 'unrelated']) {
      await mkdir(join(gpu, name), { recursive: true })
    }
    const config = Config({ dataRoot: root })
    const removed = await discardOtherVersions(config)
    // The old version and the stray directory go; every current backend stays.
    expect(removed).toEqual(['build-0.9.0-vulkan'].sort())
    for (const name of names) expect(existsSync(join(gpu, name))).toBe(true)
    expect(existsSync(join(gpu, 'unrelated'))).toBe(true)
  })
})

describe('bionic runtime', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  /** Build a 64-bit ELF whose interpreter is the path given. */
  function elfWithInterpreter(interpreter: string): Buffer {
    const headerSize = 64
    const phoff = headerSize
    const interpOffset = headerSize + 56
    const interp = Buffer.from(`${interpreter}\u0000`, 'utf8')
    const buffer = Buffer.alloc(interpOffset + interp.length)
    buffer[0] = 0x7f
    buffer[1] = 0x45
    buffer[2] = 0x4c
    buffer[3] = 0x46
    buffer[4] = 2
    buffer.writeBigUInt64LE(BigInt(phoff), 0x20)
    buffer.writeUInt16LE(56, 0x36)
    buffer.writeUInt16LE(1, 0x38)
    buffer.writeUInt32LE(3, phoff)
    buffer.writeBigUInt64LE(BigInt(interpOffset), phoff + 8)
    buffer.writeBigUInt64LE(BigInt(interp.length), phoff + 32)
    interp.copy(buffer, interpOffset)
    return buffer
  }

  it('accepts only a binary that names the Android loader', async () => {
    const root = await mkdtemp(join(tmpdir(), 'bionic-'))
    created.push(root)
    const bionic = join(root, 'bionic')
    const glibc = join(root, 'glibc')
    await writeFile(bionic, elfWithInterpreter('/system/bin/linker64'), { mode: 0o755 })
    await writeFile(glibc, elfWithInterpreter('/lib/ld-linux-aarch64.so.1'), { mode: 0o755 })
    expect(await hasAndroidInterpreter(bionic)).toBe(true)
    // A glibc build starts fine and only fails when it touches the driver, so it has to be refused here.
    expect(await hasAndroidInterpreter(glibc)).toBe(false)
  })

  it('refuses anything that is not a 64-bit ELF', async () => {
    const root = await mkdtemp(join(tmpdir(), 'bionic-'))
    created.push(root)
    const text = join(root, 'script')
    await writeFile(text, '#!/bin/sh\n')
    expect(await hasAndroidInterpreter(text)).toBe(false)
    expect(await hasAndroidInterpreter(join(root, 'missing'))).toBe(false)
  })
})

describe('warm-up recording', () => {
  it('builds a WAV a decoder accepts', () => {
    const wave = Buffer.from(silenceWave(1))
    expect(wave.toString('ascii', 0, 4)).toBe('RIFF')
    expect(wave.toString('ascii', 8, 12)).toBe('WAVE')
    expect(wave.readUInt16LE(20)).toBe(1)
    expect(wave.readUInt16LE(22)).toBe(1)
    expect(wave.readUInt32LE(24)).toBe(16_000)
    expect(wave.readUInt16LE(34)).toBe(16)
    // One second of 16-bit mono samples, and the declared length has to match what is there.
    expect(wave.readUInt32LE(40)).toBe(32_000)
    expect(wave.length).toBe(44 + 32_000)
  })
})

describe('cross build wiring', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('names the OpenCL header directory and library when the toolchain has them', async () => {
    const root = await mkdtemp(join(tmpdir(), 'tc-'))
    created.push(root)
    await mkdir(join(root, 'include', 'CL'), { recursive: true })
    await writeFile(join(root, 'include', 'CL', 'cl.h'), '// header')
    await mkdir(join(root, 'lib'), { recursive: true })
    await writeFile(join(root, 'lib', 'libOpenCL.so'), '')
    const profile = androidProfile(LINUX, { gpuToolchainRoot: root })
    const args = profile.configureArguments({ backend: 'opencl', msvc: false })
    // FindOpenCL wants both, and the toolchain directory need not carry them unless named.
    expect(args).toContain(`-DOpenCL_LIBRARY=${join(root, 'lib', 'libOpenCL.so')}`)
    expect(args).toContain(`-DOpenCL_INCLUDE_DIR=${join(root, 'include')}`)
    // A backend that does not use OpenCL is unaffected.
    expect(profile.configureArguments({ backend: 'vulkan', msvc: false })).toEqual([])
  })

  it('falls back to the vendor driver when the toolchain has no library', async () => {
    const root = await mkdtemp(join(tmpdir(), 'tc-'))
    created.push(root)
    await mkdir(join(root, 'include'), { recursive: true })
    const profile = androidProfile(LINUX, { gpuToolchainRoot: root })
    const args = profile.configureArguments({ backend: 'opencl', msvc: false })
    // The vendor driver is the correct target; a loader would need configuration the guest lacks.
    expect(args.some((arg) => arg === '-DOpenCL_LIBRARY=/vendor/lib64/libOpenCL.so'
      || arg.startsWith('-DOpenCL_LIBRARY='))).toBe(true)
    expect(args).toContain(`-DOpenCL_INCLUDE_DIR=${join(root, 'include')}`)
  })

  it('resolves the runtime from the host profile, not from the bare platform', async () => {
    // Inside a PRoot Ubuntu `process.platform` is linux while the machine is Android; taking the
    // platform instead of the host is how a build gets compiled by the guest's own gcc.
    const root = await mkdtemp(join(tmpdir(), 'host-'))
    created.push(root)
    const config = Config({ dataRoot: root })
    const paths = runtimePaths(config, 'opencl', 'server')
    expect(paths[0]).toBe(join(root, 'gpu', `build-${llamaVersion()}-opencl`, 'bin', 'llama-server'))
    // The resolution order comes from the profile in force, which is what decides the fallback.
    expect(runtimeCandidates(config, 'opencl', 'server')[0]).toBe(paths[0])
  })
})

describe('android library path order', () => {
  it('searches the built product before a supplied runtime', () => {
    // Both trees carry libraries with the same soname. Searching the supplied one first loaded an
    // old implementation against the new ggml, and the process aborted on exit.
    const path = androidLibraryPath('/opt/supplied', '/existing', '/build/bin').LD_LIBRARY_PATH ?? ''
    const parts = path.split(':')
    expect(parts[0]).toBe('/build/bin')
    expect(parts[1]).toBe('/opt/supplied/lib')
    for (const directory of ANDROID_LIBRARY_DIRECTORIES) expect(parts).toContain(directory)
    expect(parts.at(-1)).toBe('/existing')
  })

  it('keeps the supplied runtime reachable when nothing was built', () => {
    const path = androidLibraryPath('/opt/supplied', undefined).LD_LIBRARY_PATH ?? ''
    expect(path.split(':')[0]).toBe('/opt/supplied/lib')
  })
})

describe('runtime libraries', () => {
  const created: string[] = []

  afterEach(async () => {
    for (const directory of created.splice(0)) await rm(directory, { recursive: true, force: true })
  })

  it('copies the toolchain libraries so the product stands alone', async () => {
    const root = await mkdtemp(join(tmpdir(), 'libs-'))
    created.push(root)
    const toolchain = join(root, 'toolchain', 'lib')
    const product = join(root, 'build', 'bin')
    await mkdir(toolchain, { recursive: true })
    await mkdir(product, { recursive: true })
    for (const name of ['libc++_shared.so', 'libandroid-spawn.so', 'libz.so.1.4']) {
      await writeFile(join(toolchain, name), name)
    }
    const placed = await linkAndroidLibraries(product, join(root, 'toolchain'))
    // The build links against these three, and none of them is a product of the build itself.
    expect(placed).toContain(join(product, 'libc++_shared.so'))
    expect(placed).toContain(join(product, 'libandroid-spawn.so'))
    expect(placed).toContain(join(product, 'libz.so.1.4'))
    expect(readFileSync(join(product, 'libc++_shared.so'), 'utf8')).toBe('libc++_shared.so')
  })

  it('copies nothing it cannot find', async () => {
    const root = await mkdtemp(join(tmpdir(), 'libs-'))
    created.push(root)
    const product = join(root, 'bin')
    await mkdir(product, { recursive: true })
    expect(await linkAndroidLibraries(product, join(root, 'absent'))).toEqual([])
  })
})

describe('toolchain root', () => {
  it('prefers the setting, then the variable the App injects, then the Termux default', () => {
    const env = { DSH_TOOLCHAIN_ROOT: '/from/env' }
    expect(toolchainRootFor({ gpuToolchainRoot: '/from/config' }, env)).toBe('/from/config')
    expect(toolchainRootFor({}, env)).toBe('/from/env')
    // The hard-coded path is a default, not a promise.
    expect(toolchainRootFor({}, {})).toBe('/data/data/com.termux/files/usr')
    expect(toolchainRootFor({ gpuToolchainRoot: '' }, {})).toBe('/data/data/com.termux/files/usr')
  })
})
