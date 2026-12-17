/**
 * A resident CrispASR HTTP server for one MiMo model.
 *
 * The batch CLI reloads the 7.5B model on every request. CrispASR's `--server` mode loads it once
 * and keeps it resident; the plugin owns the process lifetime through the shared GPU residency
 * registry, so switching models or an idle timeout unloads it. Each provider variant has its own
 * server object, and the registry decides which one is currently allowed to hold the GPU.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import { delimiter, dirname } from 'node:path'
import { freePort } from '../gpu/server.ts'
import type { MimoPaths } from './spec.ts'

/** How long a server may take to load the model and answer its health endpoint. */
const START_TIMEOUT_MS = 300_000

/** Grace before a shutdown escalates to SIGKILL. */
const STOP_GRACE_MS = 5_000

/**
 * Generation budget for one MiMo slice. The backend's own default is 256 tokens, which leaves
 * little room on a 30-second slice; the OpenAI-compatible endpoint also does not forward the
 * per-request limit to the MiMo backend, so it has to be set globally.
 */
const MAX_NEW_TOKENS = 4_096

/** Slice length for long recordings; matches CrispASR's generic default. */
const CHUNK_SECONDS = 30

/** Where a resident CrispASR server listens and what it serves. */
export interface CrispServerOptions {
  /** Path to the CrispASR executable, ideally the GPU build. */
  readonly binary: string
  /** Main model and audio-tokenizer GGUF paths, used by the MiMo argument list. */
  readonly paths?: MimoPaths | undefined
  /** CPU threads used for the audio tokenizer and prompt work. */
  readonly threads: number
  /** Library path the runtime needs; supplied by the caller, which knows the platform. */
  readonly environment?: Record<string, string> | undefined
  /** Receives diagnostic lines; the caller decides where they go. */
  readonly onLog?: ((line: string) => void) | undefined
  /** Complete argument list after the executable; overrides the MiMo-specific default. */
  readonly arguments?: ((port: number) => string[]) | undefined
  /** Chunk length sent with each request; defaults to MiMo's 30-second slices. */
  readonly chunkSeconds?: number | undefined
  /** Chunk overlap sent with each request; defaults to zero. */
  readonly chunkOverlap?: number | undefined
  /** Called after the process is gone; GPU providers release their memory reservation here. */
  readonly onStopped?: (() => void | Promise<void>) | undefined
}

/**
 * Build the arguments for one resident MiMo server.
 *
 * `--no-warmup` avoids the known Vulkan warmup hang; the first recorded request pays the warmup
 * cost instead, which is acceptable because the model itself stays loaded for subsequent requests.
 * `--max-new-tokens` is explicit because the OpenAI-compatible endpoint does not forward the
 * per-request generation limit to the MiMo backend.
 * @param paths - CrispASR and model paths.
 * @param port - loopback port to listen on.
 * @param threads - CPU threads.
 * @returns arguments after the executable name.
 */
export function serverArguments(paths: MimoPaths, port: number, threads: number): string[] {
  return [
    '--server',
    '--backend', 'mimo-asr',
    '-m', paths.main,
    '--codec-model', paths.tokenizer,
    '--host', '127.0.0.1',
    '--port', String(port),
    '-t', String(threads),
    '--max-new-tokens', String(MAX_NEW_TOKENS),
    '--no-warmup',
  ]
}

/**
 * Add the runtime directory to the loader path so shared libraries next to the executable are
 * found without an installation step.
 * @param binary - CrispASR executable path.
 * @returns environment additions.
 */
export function runtimeEnvironment(binary: string): Record<string, string> {
  const directory = dirname(binary)
  const key = process.platform === 'win32' ? 'PATH' : process.platform === 'darwin' ? 'DYLD_LIBRARY_PATH' : 'LD_LIBRARY_PATH'
  const current = process.env[key]
  return { [key]: current === undefined || current.length === 0 ? directory : `${directory}${delimiter}${current}` }
}

/**
 * Extract the transcript from CrispASR's OpenAI-compatible JSON response.
 * @param payload - parsed response body.
 * @returns the transcript, or an empty string when the server omitted it.
 * @throws when the response is not an object with an optional string `text`.
 */
export function transcriptionText(payload: unknown): string {
  if (payload === null || typeof payload !== 'object') {
    throw new Error('speech-multi CrispASR server returned a non-object response')
  }
  const text = (payload as { text?: unknown }).text
  if (text === undefined) return ''
  if (typeof text !== 'string') throw new Error('speech-multi CrispASR server returned a non-string text field')
  return text
}

/**
 * Wait until the server reports itself healthy.
 * @param port - port to probe.
 * @param deadline - epoch milliseconds after which the wait fails.
 * @returns true when the server answered 200 before the deadline.
 */
async function serverReady(port: number, deadline: number): Promise<boolean> {
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/health`, { signal: AbortSignal.timeout(1000) })
      await response.text().catch(() => '')
      if (response.ok) return true
    } catch {
      // Not accepting yet, or still loading.
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  return false
}

/** One resident CrispASR server. */
export class CrispServer {
  private child: ChildProcess | undefined
  private portNumber: number | undefined
  /** Start in progress, shared by every caller that arrives while it runs. */
  private starting: Promise<number> | undefined
  private tail = ''

  constructor(private readonly options: CrispServerOptions) {}

  /**
   * Build the arguments for one server start, preferring an explicit provider-specific list.
   * @param port - loopback port to listen on.
   * @returns arguments after the executable name.
   */
  private argumentList(port: number): string[] {
    if (this.options.arguments !== undefined) return this.options.arguments(port)
    if (this.options.paths === undefined) {
      throw new Error('speech-multi CrispASR server has no model paths or arguments')
    }
    return serverArguments(this.options.paths, port, this.options.threads)
  }

  /** @returns the port it listens on, when running. */
  get port(): number | undefined {
    return this.portNumber
  }

  /** @returns the process id, when running. */
  get pid(): number | undefined {
    return this.child?.pid
  }

  /** @returns true while the process is alive. */
  get running(): boolean {
    return this.child !== undefined && this.child.pid !== undefined && this.child.exitCode === null && this.child.signalCode === null
  }

  /**
   * Start the server and wait until it accepts requests.
   * @param signal - cancellation.
   * @returns the port it listens on.
   * @throws when the process exits, cannot start, or never becomes ready.
   */
  async start(signal: AbortSignal): Promise<number> {
    if (this.running && this.portNumber !== undefined) return this.portNumber
    // One start at a time: two callers arriving together would each spawn a process, and the second
    // would overwrite the handle of the first, leaving it running and holding the device.
    const pending = this.starting ?? this.spawn(signal)
    this.starting = pending
    try {
      return await pending
    } finally {
      if (this.starting === pending) this.starting = undefined
    }
  }

  /**
   * Spawn the process and wait for it to answer its health endpoint.
   * @param signal - cancellation.
   * @returns the port it listens on.
   */
  private async spawn(signal: AbortSignal): Promise<number> {
    signal.throwIfAborted()
    const port = await freePort()
    const child = spawn(this.options.binary, this.argumentList(port), {
      stdio: ['ignore', 'pipe', 'pipe'],
      // On RADV/RDNA3 the Vulkan FP16 kernels return an empty MiMo transcript while the FP32
      // path is correct. The variable is ignored by CUDA, HIP and Metal builds.
      env: { ...process.env, ...this.options.environment ?? {}, GGML_VK_DISABLE_F16: '1' },
      windowsHide: true,
    })
    this.child = child
    this.tail = ''
    const exited = new Promise<void>((resolve) => {
      child.once('exit', () => resolve())
    })
    const failed = new Promise<boolean>((resolve) => {
      child.once('error', (error) => {
        this.options.onLog?.(`crispasr could not start: ${error.message}`)
        resolve(false)
      })
    })
    const collect = (chunk: Buffer): void => {
      const text = chunk.toString('utf8')
      this.tail = `${this.tail}${text}`.slice(-4000)
      for (const line of text.split('\n')) {
        if (line.trim().length > 0) this.options.onLog?.(line.trimEnd())
      }
    }
    child.stdout?.on('data', collect)
    child.stderr?.on('data', collect)
    const deadline = Date.now() + START_TIMEOUT_MS
    const ready = Promise.race([
      serverReady(port, deadline),
      exited.then(() => false),
      failed,
    ])
    const ok = await ready
    if (!ok) {
      const reason = this.tail.trim().split('\n').slice(-4).join(' | ')
      await this.stop()
      throw new Error(`speech-multi CrispASR server did not become ready: ${reason.slice(-400)}`)
    }
    this.portNumber = port
    return port
  }

  /**
   * Transcribe one recording over the OpenAI-compatible HTTP endpoint.
   *
   * Long recordings keep CrispASR's 30-second slices, but with `chunk_overlap=0`. MiMo's backend
   * does not return token or word timestamps, so the generic overlap-save dedup cannot trim the
   * text repeated at each 3-second seam. Zero overlap avoids those repeats. A single unchunked
   * pass is not a substitute: on a two-minute recording it either stops early or starts repeating.
   * @param audio - WAV bytes.
   * @param signal - cancellation.
   * @param language - provider language hint.
   * @returns the transcript.
   * @throws when the server is not running or answers with an error.
   */
  async transcribe(audio: Uint8Array, signal: AbortSignal, language: string): Promise<string> {
    const port = this.portNumber
    if (port === undefined || !this.running) throw new Error('speech-multi CrispASR server is not running')
    const form = new FormData()
    form.append('file', new Blob([audio], { type: 'audio/wav' }), 'recording.wav')
    form.append('language', language)
    form.append('response_format', 'json')
    form.append('chunk_seconds', String(this.options.chunkSeconds ?? CHUNK_SECONDS))
    form.append('chunk_overlap', String(this.options.chunkOverlap ?? 0))
    const response = await fetch(`http://127.0.0.1:${port}/v1/audio/transcriptions`, {
      method: 'POST',
      body: form,
      signal,
    })
    const payload: unknown = await response.json().catch(() => undefined)
    if (!response.ok) {
      throw new Error(`speech-multi CrispASR server answered ${response.status}: ${JSON.stringify(payload).slice(0, 200)}`)
    }
    return transcriptionText(payload)
  }

  /**
   * Probe the server without running a transcription.
   * @param signal - cancellation.
   * @throws when the server does not answer healthily.
   */
  async ping(signal: AbortSignal): Promise<void> {
    const port = this.portNumber
    if (port === undefined || !this.running) throw new Error('speech-multi CrispASR server is not running')
    const response = await fetch(`http://127.0.0.1:${port}/health`, { signal })
    await response.text().catch(() => '')
    if (!response.ok) throw new Error(`speech-multi CrispASR server answered ${response.status} to a keepalive`)
  }

  /**
   * Stop the process and release its memory.
   *
   * Terminates politely first, then escalates if it ignores SIGTERM. A server whose spawn failed
   * has no pid and is simply forgotten.
   */
  async stop(): Promise<void> {
    const child = this.child
    this.child = undefined
    this.portNumber = undefined
    if (child === undefined || child.pid === undefined || child.exitCode !== null || child.signalCode !== null) {
      await Promise.resolve(this.options.onStopped?.()).catch(() => undefined)
      return
    }
    const exited = new Promise<void>((resolve) => {
      child.once('exit', (code, signal) => {
        if (code !== null && code !== 0) {
          this.options.onLog?.(`crispasr-server exited with code ${code} (signal ${signal ?? 'none'})`)
        }
        resolve()
      })
      child.once('error', () => resolve())
    })
    child.kill('SIGTERM')
    const timer = setTimeout(() => {
      child.kill('SIGKILL')
    }, STOP_GRACE_MS)
    await exited
    clearTimeout(timer)
    await Promise.resolve(this.options.onStopped?.()).catch(() => undefined)
  }
}
