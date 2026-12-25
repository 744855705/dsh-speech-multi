import { existsSync, readFileSync } from 'node:fs'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import { Config } from '../src/config.ts'
import { ALL_PROVIDERS } from '../src/engine/catalog.ts'
import { isUsableBinary } from '../src/gpu/build.ts'
import { currentPlatform } from '../src/gpu/platform.ts'
import { GpuProvider, gpuProviderInfo } from '../src/gpu/provider.ts'
import { transcribeArguments, transcribeWithLlama } from '../src/gpu/run.ts'
import { LlamaServer } from '../src/gpu/server.ts'
import { COHERE_LANGUAGES, GPU_MODELS, runnableGpuModels, supports, unsupportedReason, type GpuModelSpec } from '../src/gpu/spec.ts'
import { silenceWave } from '../src/gpu/wave.ts'
import { loadManifest } from '../src/runtime/assets.ts'

/** The one fake runtime that plays llama-server and llama-mtmd-cli, chosen by its arguments. */
const FAKE_RUNTIME = [
  "const http = require('node:http')",
  "const fs = require('node:fs')",
  "const args = process.argv.slice(2)",
  "const base = process.argv[1]",
  "const logFile = process.env.FAKE_SERVER_LOG || base + '.requests.jsonl'",
  "const controlFile = process.env.FAKE_SERVER_CONTROL || base + '.control.json'",
  "const cliArgsFile = process.env.FAKE_CLI_ARGS || base + '.cli-args.json'",
  "if (args.includes('--audio')) {",
  "  fs.writeFileSync(cliArgsFile, JSON.stringify(args))",
  "  process.stdout.write((process.env.FAKE_CLI_OUTPUT || 'batch cohere text') + '\\n')",
  "  process.exit(0)",
  "}",
  "const port = Number(args[args.indexOf('--port') + 1])",
  "const state = () => {",
  "  try { return JSON.parse(fs.readFileSync(controlFile, 'utf8')) } catch { return {} }",
  "}",
  "let transcriptionCount = 0",
  "const record = (entry) => {",
  "  if (logFile) fs.appendFileSync(logFile, JSON.stringify(entry) + '\\n')",
  "}",
  "const server = http.createServer((req, res) => {",
  "  const chunks = []",
  "  req.on('data', (chunk) => chunks.push(chunk))",
  "  req.on('end', () => {",
  "    const raw = Buffer.concat(chunks)",
  "    const body = raw.toString('utf8')",
  "    const riff = raw.indexOf(Buffer.from('RIFF'))",
  "    const audioSeconds = riff >= 0 && raw.length >= riff + 44 && raw.readUInt32LE(riff + 24) === 16000",
  "      ? raw.readUInt32LE(riff + 40) / 2 / 16000 : 0",
  "    const current = state()",
  "    record({ method: req.method, url: req.url, contentType: req.headers['content-type'] || '', body, audioSeconds })",
  "    const send = (status, json) => {",
  "      res.writeHead(status, { 'content-type': 'application/json' })",
  "      res.end(JSON.stringify(json))",
  "    }",
  "    if (req.url === '/health') {",
  "      const status = current.healthStatus || 200",
  "      send(status, { status: status === 200 ? 'ok' : 'loading model' })",
  "      return",
  "    }",
  "    if (req.url === '/props') {",
  "      send(200, current.props === false ? {} : { media_marker: current.mediaMarker || '<__media__>' })",
  "      return",
  "    }",
  "    if (req.url === '/v1/audio/transcriptions') {",
  "      const status = current.transcribeStatus || 200",
  "      const chunkIndex = transcriptionCount",
  "      transcriptionCount += 1",
  "      const reply = () => {",
  "        const text = current.varied ? '第' + (chunkIndex + 1) + '段测试转写结果' : current.text || '你好世界'",
  "        send(status, status === 200 ? { text } : { error: current.transcribeMessage || 'transcription failed' })",
  "      }",
  "      const delay = current.transcribeDelayMs || 0",
  "      if (delay > 0) setTimeout(reply, delay)",
  "      else reply()",
  "      return",
  "    }",
  "    if (req.url === '/completion') {",
  "      send(200, { content: current.completionText || 'language Chinese<asr_text>你好' })",
  "      return",
  "    }",
  "    res.writeHead(404, { 'content-type': 'application/json' })",
  "    res.end('{}')",
  "  })",
  "})",
  "server.listen(port, '127.0.0.1')",
].join('\n')

const GB = 1_000_000_000

interface FakeRuntime {
  readonly binary: string
  readonly logFile: string
  readonly controlFile: string
  readonly cliArgsFile: string
  control(state: Record<string, unknown>): Promise<void>
  records(): FakeRecord[]
}

interface FakeRecord {
  readonly method: string
  readonly url: string
  readonly contentType: string
  readonly body: string
  readonly audioSeconds: number
}

const dirs: string[] = []
const servers: LlamaServer[] = []

afterEach(async () => {
  for (const server of servers.splice(0)) await server.stop().catch(() => undefined)
  for (const dir of dirs.splice(0)) await rm(dir, { recursive: true, force: true })
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'cohere-test-'))
  dirs.push(dir)
  return dir
}

/** Write a fake runtime with the executable format the current platform launches. */
async function prepareFakeRuntime(root: string): Promise<FakeRuntime> {
  const binary = join(root, process.platform === 'win32' ? 'fake-runtime.cmd' : 'fake-runtime')
  if (process.platform === 'win32') {
    // Windows cannot launch a shebang script directly; the spawn scenarios skip there.
    await writeFile(join(root, 'fake-runtime.js'), FAKE_RUNTIME)
    await writeFile(binary, `@echo off\r\n"${process.execPath}" "%~dp0fake-runtime.js" %*\r\n`)
  } else {
    await writeFile(binary, `#!${process.execPath}\n${FAKE_RUNTIME}`, { mode: 0o755 })
  }
  const logFile = `${binary}.requests.jsonl`
  const controlFile = `${binary}.control.json`
  const cliArgsFile = `${binary}.cli-args.json`
  return {
    binary,
    logFile,
    controlFile,
    cliArgsFile,
    async control(state) {
      await writeFile(controlFile, JSON.stringify(state))
    },
    records() {
      if (!existsSync(logFile)) return []
      return readFileSync(logFile, 'utf8').trim().split('\n').filter((line) => line.length > 0)
        .map((line) => JSON.parse(line) as FakeRecord)
    },
  }
}

function cohereSpecs(): readonly GpuModelSpec[] {
  return GPU_MODELS.filter((spec) => spec.protocol === 'openai-transcription')
}

function findSpec(id: string): GpuModelSpec {
  const spec = GPU_MODELS.find((item) => item.id === id)
  if (spec === undefined) throw new Error(`missing GPU spec ${id}`)
  return spec
}

function serverFor(runtime: FakeRuntime, protocol?: GpuModelSpec['protocol']): LlamaServer {
  const server = new LlamaServer({
    binary: runtime.binary,
    files: { model: join(join(runtime.binary, '..'), 'model.gguf'), mmproj: join(join(runtime.binary, '..'), 'mmproj.gguf') },
    threads: 1,
    ...protocol === undefined ? {} : { protocol },
  })
  servers.push(server)
  return server
}

describe('Cohere Transcribe 2.0 GPU specs', () => {
  it('defines the three precisions in order with the OpenAI transcription protocol', () => {
    const cohere = cohereSpecs()
    expect(cohere.map((spec) => spec.id)).toEqual([
      'multi-gpu-cohere2-bf16',
      'multi-gpu-cohere2-q8',
      'multi-gpu-cohere2-q4',
    ])
    expect(cohere.map((spec) => spec.quant)).toEqual(['bf16', 'q8_0', 'q4_k_m'])
    expect(cohere.map((spec) => spec.archive)).toEqual([
      'cohere-transcribe-2-bf16.tar.zst',
      'cohere-transcribe-2-q8_0.tar.zst',
      'cohere-transcribe-2-q4_k_m.tar.zst',
    ])
    expect(cohere.map((spec) => spec.modelFile)).toEqual([
      'cohere-transcribe-2.0-BF16.gguf',
      'cohere-transcribe-2.0-Q8_0.gguf',
      'cohere-transcribe-2.0-Q4_K_M.gguf',
    ])
    expect(cohere.map((spec) => spec.mmprojFile)).toEqual([
      'mmproj-cohere-transcribe-2.0-BF16.gguf',
      'mmproj-cohere-transcribe-2.0-Q8_0.gguf',
      'mmproj-cohere-transcribe-2.0-Q8_0.gguf',
    ])
    for (const spec of cohere) {
      expect(spec.supportsHotwords).toBe(false)
      expect([...spec.languages]).toEqual([...COHERE_LANGUAGES])
    }
    const [bf16, q8, q4] = cohere
    if (bf16 === undefined || q8 === undefined || q4 === undefined) throw new Error('missing cohere specs')
    expect(bf16.requiredBytes).toBeGreaterThan(q8.requiredBytes)
    expect(q8.requiredBytes).toBeGreaterThanOrEqual(q4.requiredBytes)
    expect(q4.requiredBytes).toBeGreaterThan(0)
    for (const spec of cohere) {
      expect(spec.expectedMemoryBytes).toBeGreaterThanOrEqual(spec.requiredBytes)
      expect(spec.recommendedDiskBytes).toBeGreaterThan(0)
    }
  })

  it('keeps the four Qwen3 specs on the completion protocol with hotword support', () => {
    const qwen = GPU_MODELS.filter((spec) => spec.protocol === 'qwen3-completion')
    expect(qwen.map((spec) => spec.id)).toEqual([
      'multi-gpu-qwen3-1.7b-bf16',
      'multi-gpu-qwen3-1.7b-q8',
      'multi-gpu-qwen3-06b-bf16',
      'multi-gpu-qwen3-06b-q8',
    ])
    for (const spec of qwen) {
      expect(spec.supportsHotwords).toBe(true)
      expect([...spec.languages]).toEqual(['auto', 'zh', 'en'])
    }
  })

  it('exempts uncompressed precisions from the integer dot product gate', () => {
    const bf16 = findSpec('multi-gpu-cohere2-bf16')
    const q8 = findSpec('multi-gpu-cohere2-q8')
    const q4 = findSpec('multi-gpu-cohere2-q4')
    expect(supports(bf16, { integerDotProduct: false })).toBe(true)
    expect(supports({ ...bf16, quant: 'f16' }, { integerDotProduct: false })).toBe(true)
    expect(supports({ ...bf16, quant: 'q6_k' }, { integerDotProduct: false })).toBe(false)
    expect(supports(q8, { integerDotProduct: false })).toBe(false)
    expect(supports(q4, { integerDotProduct: false })).toBe(false)
    expect(supports(q8, undefined)).toBe(true)
    expect(unsupportedReason(q8, { integerDotProduct: false })).toMatch(/integer dot product/u)
    const offered = runnableGpuModels(24 * GB, { integerDotProduct: false }).map((spec) => spec.id)
    expect(offered).toContain('multi-gpu-cohere2-bf16')
    expect(offered).not.toContain('multi-gpu-cohere2-q8')
    expect(offered).not.toContain('multi-gpu-cohere2-q4')
  })

  it('advertises every Cohere language on provider info and catalog descriptors', () => {
    for (const spec of cohereSpecs()) {
      expect(gpuProviderInfo(spec).languages).toEqual([...COHERE_LANGUAGES])
      const descriptor = ALL_PROVIDERS.find((provider) => provider.id === spec.id)
      if (descriptor === undefined) throw new Error(`missing descriptor ${spec.id}`)
      expect(descriptor.runtime).toBe('llama.cpp')
      expect(descriptor.kind).toBe('gpu')
      expect(descriptor.hidden).toBe(false)
      expect([...descriptor.languages]).toEqual([...COHERE_LANGUAGES])
    }
    const qwen = findSpec('multi-gpu-qwen3-06b-q8')
    expect(gpuProviderInfo(qwen).languages).toEqual(['auto', 'zh', 'en'])
  })

  it('accepts the executable image format of the current platform', async () => {
    const root = await tempDir()
    const path = join(root, 'fake-binary')
    const header = process.platform === 'darwin'
      ? Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01])
      : process.platform === 'win32'
        ? Buffer.from([0x4d, 0x5a, 0x90, 0x00, 0x03, 0x00, 0x00, 0x00])
        : Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01, 0x01, 0x00])
    await writeFile(path, header, { mode: 0o755 })
    expect(await isUsableBinary(path, currentPlatform())).toBe(true)
  })
})

describe('Cohere transcription over the resident server', () => {
  it.skipIf(process.platform === 'win32')('starts on /health alone and transcribes through /v1/audio/transcriptions', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    // No media_marker: the Qwen3 readiness check must not apply to the transcription protocol.
    await runtime.control({ props: false })
    const server = serverFor(runtime, 'openai-transcription')
    const port = await server.start(new AbortController().signal)
    expect(port).toBeGreaterThan(0)
    const text = await server.transcribe(silenceWave(1), new AbortController().signal, 2048, [], 'auto')
    expect(text).toBe('你好世界')
    const records = runtime.records()
    expect(records.some((record) => record.url === '/props')).toBe(false)
    const transcription = records.find((record) => record.url === '/v1/audio/transcriptions')
    if (transcription === undefined) throw new Error('missing transcription request')
    expect(transcription.method).toBe('POST')
    expect(transcription.contentType).toContain('multipart/form-data')
    expect(transcription.body).toContain('name="file"; filename="recording.wav"')
    expect(transcription.body).toContain('Content-Type: audio/wav')
    expect(transcription.body).toContain('name="response_format"')
    expect(transcription.body).toContain('json')
    expect(transcription.body).not.toContain('name="language"')
  })

  it.skipIf(process.platform === 'win32')('sends the language only when it is not auto', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    const server = serverFor(runtime, 'openai-transcription')
    const signal = new AbortController().signal
    await server.start(signal)
    await server.transcribe(silenceWave(1), signal, 2048, [], 'zh')
    await server.transcribe(silenceWave(1), signal, 2048, [], 'en')
    const bodies = runtime.records().filter((record) => record.url === '/v1/audio/transcriptions').map((record) => record.body)
    expect(bodies).toHaveLength(2)
    expect(bodies[0]).toContain('name="language"\r\n\r\nzh')
    expect(bodies[1]).toContain('name="language"\r\n\r\nen')
  })

  it.skipIf(process.platform === 'win32')('pings through /health and reports an unhealthy server', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    const server = serverFor(runtime, 'openai-transcription')
    const signal = new AbortController().signal
    await server.start(signal)
    await server.ping(signal)
    const afterPing = runtime.records()
    expect(afterPing.some((record) => record.method === 'GET' && record.url === '/health')).toBe(true)
    expect(afterPing.some((record) => record.url === '/completion')).toBe(false)
    await runtime.control({ healthStatus: 503 })
    await expect(server.ping(signal)).rejects.toThrow(/answered 503 to a keepalive/u)
  })

  it.skipIf(process.platform === 'win32')('surfaces a 500 with the status and a response summary', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    await runtime.control({ transcribeStatus: 500, transcribeMessage: 'boom' })
    const server = serverFor(runtime, 'openai-transcription')
    const signal = new AbortController().signal
    await server.start(signal)
    await expect(server.transcribe(silenceWave(1), signal, 2048, [], 'auto'))
      .rejects.toThrow(/answered 500: .*boom/u)
  })

  it.skipIf(process.platform === 'win32')('aborts an in-flight transcription', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    await runtime.control({ transcribeDelayMs: 5_000 })
    const server = serverFor(runtime, 'openai-transcription')
    await server.start(new AbortController().signal)
    const abort = new AbortController()
    const pending = server.transcribe(silenceWave(1), abort.signal, 2048, [], 'auto')
    setTimeout(() => { abort.abort() }, 100)
    await expect(pending).rejects.toThrow(/abort/iu)
  })

  it.skipIf(process.platform === 'win32')('still requires a media marker for the Qwen3 completion protocol', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    await runtime.control({ props: false })
    const server = serverFor(runtime, 'qwen3-completion')
    await expect(server.start(new AbortController().signal)).rejects.toThrow(/did not report a media marker/u)
  })

  it.skipIf(process.platform === 'win32')('keeps the Qwen3 completion protocol unchanged', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    const server = serverFor(runtime)
    const signal = new AbortController().signal
    await server.start(signal)
    const text = await server.transcribe(silenceWave(1), signal, 2048, ['Kubernetes'])
    expect(text).toBe('language Chinese<asr_text>你好')
    await server.ping(signal)
    const records = runtime.records()
    expect(records.some((record) => record.url === '/props')).toBe(true)
    const completions = records.filter((record) => record.url === '/completion')
    expect(completions).toHaveLength(2)
    expect(completions[0]?.body).toContain('Kubernetes')
    expect(completions[0]?.body).toContain('<__media__>')
    expect(completions[0]?.body).toContain('multimodal_data')
    expect(records.some((record) => record.url === '/v1/audio/transcriptions')).toBe(false)
  })
})

describe('Cohere batch CLI and provider chain', () => {
  const files = { model: '/models/model.gguf', mmproj: '/models/mmproj.gguf' }

  it('builds Cohere CLI arguments without the Qwen3 instruction', () => {
    const auto = transcribeArguments(files, '/tmp/a.wav', 5, 8, false, 'openai-transcription', 'auto')
    expect(auto).toContain('--audio')
    expect(auto).not.toContain('转写这段音频。')
    expect(auto).toContain('<__media__>')
    expect(auto).not.toContain('-sys')
    const zh = transcribeArguments(files, '/tmp/a.wav', 5, 8, false, 'openai-transcription', 'zh')
    expect(zh[zh.indexOf('-sys') + 1]).toBe('<|verbatim|><|zh|>')
    const qwen = transcribeArguments(files, '/tmp/a.wav', 5, 8, false)
    expect(qwen).toContain('转写这段音频。')
    expect(qwen).not.toContain('-sys')
  })

  it.skipIf(process.platform === 'win32')('runs the batch CLI with Cohere arguments', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    const result = await transcribeWithLlama({
      binary: runtime.binary,
      files: { model: join(root, 'model.gguf'), mmproj: join(root, 'mmproj.gguf') },
      audio: silenceWave(1),
      audioSeconds: 1,
      threads: 2,
      signal: new AbortController().signal,
      protocol: 'openai-transcription',
      language: 'zh',
    })
    expect(result.text).toBe('batch cohere text')
    const args = JSON.parse(readFileSync(runtime.cliArgsFile, 'utf8')) as string[]
    expect(args).toContain('--audio')
    expect(args).not.toContain('转写这段音频。')
    expect(args[args.indexOf('-sys') + 1]).toBe('<|verbatim|><|zh|>')
    expect(args[args.indexOf('-p') + 1]).toBe('<__media__>')
  })

  it.skipIf(process.platform === 'win32')('drives a Cohere provider end to end without hotwords', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    const spec = findSpec('multi-gpu-cohere2-q8')
    await writeFile(join(root, spec.modelFile), 'model')
    await writeFile(join(root, spec.mmprojFile), 'mmproj')
    const warnings: string[] = []
    const config = Config({
      dataRoot: join(root, 'data'),
      gpuLocalRoot: root,
      gpuBinary: runtime.binary,
      idleTimeoutMs: 0,
      keepAliveSeconds: 0,
      hotwords: ['自定义热词'],
      hotwordsEnabled: true,
    })
    const ctx = {
      logger: { info: () => {}, warn: (message: string) => { warnings.push(message) }, debug: () => {} },
    } as never
    const provider = new GpuProvider(ctx, config, spec,
      { backend: 'hip', vramBytes: 24 * GB, name: 'test card' }, loadManifest())
    try {
      provider.inspect()
      expect(provider.snapshot().phase).toBe('standby')
      const transcript = await provider.transcribe({ audio: silenceWave(1), language: 'zh' }, new AbortController().signal)
      expect(transcript.text).toBe('你好世界')
      const post = runtime.records().find((record) => record.url === '/v1/audio/transcriptions')
      if (post === undefined) throw new Error('missing transcription request')
      expect(post.body).toContain('name="language"')
      expect(post.body).toContain('zh')
      expect(post.body).not.toContain('自定义热词')
      expect(warnings.some((line) => line.includes('falling back to CPU'))).toBe(false)
    } finally {
      await provider.dispose()
    }
  })

  it.skipIf(process.platform === 'win32')('falls back to the Cohere batch CLI when the server rejects the request', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    await runtime.control({ transcribeStatus: 500, transcribeMessage: 'boom' })
    const spec = findSpec('multi-gpu-cohere2-bf16')
    await writeFile(join(root, spec.modelFile), 'model')
    await writeFile(join(root, spec.mmprojFile), 'mmproj')
    const warnings: string[] = []
    const config = Config({
      dataRoot: join(root, 'data'),
      gpuLocalRoot: root,
      gpuBinary: runtime.binary,
      idleTimeoutMs: 0,
      keepAliveSeconds: 0,
    })
    const ctx = {
      logger: { info: () => {}, warn: (message: string) => { warnings.push(message) }, debug: () => {} },
    } as never
    const provider = new GpuProvider(ctx, config, spec,
      { backend: 'hip', vramBytes: 24 * GB, name: 'test card' }, loadManifest())
    try {
      provider.inspect()
      const transcript = await provider.transcribe({ audio: silenceWave(1), language: 'zh' }, new AbortController().signal)
      expect(transcript.text).toBe('batch cohere text')
      expect(warnings.some((line) => line.includes('falling back to CPU'))).toBe(true)
      const args = JSON.parse(readFileSync(runtime.cliArgsFile, 'utf8')) as string[]
      expect(args).toContain('--audio')
      expect(args).not.toContain('转写这段音频。')
      expect(args[args.indexOf('-sys') + 1]).toBe('<|verbatim|><|zh|>')
    } finally {
      await provider.dispose()
    }
  })

  it.skipIf(process.platform === 'win32')('splits a long Cohere recording into single-chunk requests and joins the transcripts', async () => {
    const root = await tempDir()
    const runtime = await prepareFakeRuntime(root)
    await runtime.control({ varied: true })
    const spec = findSpec('multi-gpu-cohere2-q8')
    await writeFile(join(root, spec.modelFile), 'model')
    await writeFile(join(root, spec.mmprojFile), 'mmproj')
    const config = Config({
      dataRoot: join(root, 'data'),
      gpuLocalRoot: root,
      gpuBinary: runtime.binary,
      idleTimeoutMs: 0,
      keepAliveSeconds: 0,
    })
    const ctx = { logger: { info: () => {}, warn: () => {}, debug: () => {} } } as never
    const provider = new GpuProvider(ctx, config, spec,
      { backend: 'hip', vramBytes: 24 * GB, name: 'test card' }, loadManifest())
    try {
      provider.inspect()
      const transcript = await provider.transcribe({ audio: silenceWave(61), language: 'auto' }, new AbortController().signal)
      const posts = runtime.records().filter((record) => record.url === '/v1/audio/transcriptions')
      expect(posts.length).toBeGreaterThan(1)
      for (const post of posts) {
        expect(post.audioSeconds).toBeGreaterThan(0)
        expect(post.audioSeconds).toBeLessThanOrEqual(30)
        expect(post.body).not.toContain('name="language"')
      }
      expect(transcript.text).toBe(posts.map((_, index) => `第${index + 1}段测试转写结果`).join(''))
    } finally {
      await provider.dispose()
    }
  })
})
