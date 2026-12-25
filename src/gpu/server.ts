/**
 * A resident llama.cpp server for one GPU model.
 *
 * The batch CLI reloads the weights on every invitation, which costs a second or two each time and
 * showed up as the model paging in and out during dictation. `llama-server` keeps them resident, so
 * a recording only pays for the decode. Measured on this machine: one second to become ready,
 * identical transcripts to the CLI, and no `language Chinese<asr_text>` prefix to strip.
 *
 * One process serves exactly one model, so changing models restarts it rather than reloading.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import { createServer } from 'node:net'
import type { GpuFilePaths } from './files.ts'
import { CONTEXT_LONG, type GpuInferenceProtocol } from './spec.ts'
import type { ServerTuning } from './platform.ts'

/** How long the server may take to answer its health endpoint. */
const START_TIMEOUT_MS = 120_000

/** Grace before a shutdown escalates to SIGKILL. */
const STOP_GRACE_MS = 5_000

/** OpenAI-compatible transcription endpoint llama.cpp serves for Cohere Transcribe 2.0. */
const TRANSCRIPTION_ENDPOINT = '/v1/audio/transcriptions'

/** Where a resident server listens. */
export interface ServerOptions {
  /** Path to `llama-server` inside the built tree. */
  readonly binary: string
  /** Model and audio tower. */
  readonly files: GpuFilePaths
  /** Wire protocol the runtime serves; omitted keeps the Qwen3 completion path. */
  readonly protocol?: GpuInferenceProtocol | undefined
  /** CPU threads for the audio tower and prompt work. */
  readonly threads: number
  /** Library path the runtime needs; supplied by the caller, which knows the platform. */
  readonly environment?: Record<string, string> | undefined
  /** Receives diagnostic lines; the caller decides where they go. */
  readonly onLog?: ((line: string) => void) | undefined
  /** Terms to bias towards; already trimmed to the prompt limit by the caller. */
  readonly hotwords?: readonly string[] | undefined
  /** Driver-specific arguments; absent means the defaults are fine. */
  readonly tuning?: ServerTuning | undefined
  /** Called after the process is gone; providers release their memory reservation here. */
  readonly onStopped?: (() => void | Promise<void>) | undefined
}

/**
 * Build the prompt that carries a recording.
 *
 * The transcription endpoint builds its prompt internally and has nowhere to put a system message,
 * which is why hotwords were silently ignored on this path. The completion endpoint takes the whole
 * prompt, so the terms go where the model was trained to read them.
 * @param marker - the server's media marker, read from its properties.
 * @param hotwords - terms to bias towards.
 * @returns the prompt string, ending where the answer begins.
 */
export function audioPrompt(marker: string, hotwords: readonly string[]): string {
  const terms = hotwords.filter((term) => term.trim().length > 0)
  const system = terms.length === 0
    ? ''
    : `<|im_start|>system\n音频中可能出现以下词语：${terms.join('、')}\n<|im_end|>`
  return `${system}<|im_start|>user\n${marker}<|im_end|><|im_start|>assistant\n`
}

/**
 * Ask the kernel for a free loopback port in the high range.
 *
 * Binding port zero lets the kernel pick, but the server needs a number in advance, so a throwaway
 * listener finds one and is closed again. The race that leaves is handled by the start retry.
 * @returns a free loopback port, as the operating system allocates it.
 */
export async function freePort(): Promise<number> {
  // The kernel already answered the question this function asks: a port from `listen(0)` is free by
  // construction. Comparing it against a chosen range only asserted that the kernel allocates inside
  // that range, which it does not promise anywhere — macOS hands out ports from 49152 upward and its
  // cursor walks past any upper bound, so every attempt was refused and the resident server could
  // never start. The port is taken as given; the caller learns the address it must connect to.
  return await new Promise<number>((resolve, reject) => {
    const probe = createServer()
    probe.once('error', reject)
    probe.listen(0, '127.0.0.1', () => {
      const address = probe.address()
      probe.close()
      if (address === null || typeof address === 'string') {
        reject(new Error('speech-multi could not inspect a loopback port'))
        return
      }
      resolve(address.port)
    })
  })
}

/**
 * Wait until the server reports itself healthy, cancelling immediately if `signal` aborts.
 *
 * The listener accepts connections well before the weights are on the device: `/health` answers 503
 * while the model loads, so a plain TCP probe would hand a request to a server that cannot serve it.
 * @param port - port to probe.
 * @param deadline - epoch milliseconds after which the wait fails.
 * @param signal - optional caller cancellation.
 * @returns true when the server answered 200 before the deadline.
 */
export async function waitServerReady(port: number, deadline: number, signal?: AbortSignal | undefined): Promise<boolean> {
  const aborted = (): boolean => signal?.aborted === true
  while (Date.now() < deadline && !aborted()) {
    try {
      const probeSignal = signal === undefined
        ? AbortSignal.timeout(1000)
        : AbortSignal.any([signal, AbortSignal.timeout(1000)])
      const response = await fetch(`http://127.0.0.1:${port}/health`, { signal: probeSignal })
      await response.text().catch(() => '')
      if (response.ok) return true
    } catch {
      if (aborted()) return false
      // Not accepting yet, or still loading.
    }
    if (aborted()) return false
    await new Promise<void>((resolve) => {
      const timer = setTimeout(() => {
        signal?.removeEventListener('abort', onAbort)
        resolve()
      }, 100)
      const onAbort = (): void => {
        clearTimeout(timer)
        resolve()
      }
      signal?.addEventListener('abort', onAbort, { once: true })
    })
  }
  return false
}

/** One resident model server. */
export class LlamaServer {
  private child: ChildProcess | undefined
  private portNumber: number | undefined
  /** Start in progress, shared by every caller that arrives while it runs. */
  private starting: Promise<number> | undefined
  /** Marker the server substitutes with the audio; its value is random per process. */
  private marker: string | undefined
  private tail = ''

  constructor(private readonly options: ServerOptions) {}

  /** The protocol this server speaks; callers that predate Cohere keep the Qwen3 path. */
  private get protocol(): GpuInferenceProtocol {
    return this.options.protocol ?? 'qwen3-completion'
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
    return this.child !== undefined && this.child.exitCode === null && this.child.signalCode === null
  }

  /**
   * Start the server and wait until it accepts requests.
   * @param signal - cancellation.
   * @returns the port it listens on.
   * @throws when the process exits, or never becomes ready.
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
   * Spawn the process and wait for it to answer.
   * @param signal - cancellation.
   * @returns the port it listens on.
   */
  private async spawn(signal: AbortSignal): Promise<number> {
    signal.throwIfAborted()
    const port = await freePort()
    const child = spawn(this.options.binary, [
      '-m', this.options.files.model,
      '--mmproj', this.options.files.mmproj,
      '--host', '127.0.0.1',
      '--port', String(port),
      '-ngl', '99',
      '-c', String(CONTEXT_LONG),
      // llama.cpp sizes itself for four concurrent clients unless told otherwise. A local
      // dictation has one speaker, so the platform names the count it wants.
      '--parallel', String(this.options.tuning?.parallel ?? 2),
      '-t', String(this.options.threads),
      '--no-webui',
      // Driver quirks are the platform's business: only one that needs them supplies them, so the
      // command line on every other platform is unchanged.
      ...this.options.tuning?.ubatch === undefined ? [] : ['-ub', String(this.options.tuning.ubatch)],
      ...this.options.tuning?.warmup === false ? ['--no-warmup'] : [],
      // Placing the audio tower on the device faults the Adreno driver during load, so a platform
      // that reports the limitation keeps it on the processor.
      ...this.options.tuning?.mmprojOffload === false ? ['--no-mmproj-offload'] : [],
    ], {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, ...this.options.environment ?? {} },
    })
    this.child = child
    const exited = new Promise<void>((resolve) => {
      child.once('exit', () => {
        resolve()
      })
    })
    const collect = (chunk: Buffer): void => {
      const text = chunk.toString('utf8')
      this.tail = `${this.tail}${text}`.slice(-2000)
      for (const line of text.split('\n')) {
        if (line.trim().length > 0) this.options.onLog?.(line.trimEnd())
      }
    }
    child.stdout?.on('data', collect)
    child.stderr?.on('data', collect)
    const deadline = Date.now() + START_TIMEOUT_MS
    const ready = Promise.race([
      waitServerReady(port, deadline, signal),
      exited.then(() => false),
    ])
    const ok = await ready
    if (!ok) {
      const reason = this.tail.trim().split('\n').slice(-3).join(' | ')
      await this.stop()
      if (signal.aborted) throw (signal.reason instanceof Error ? signal.reason : new Error('speech-multi llama-server startup cancelled'))
      throw new Error(`speech-multi llama-server did not become ready: ${reason.slice(-400)}`)
    }
    this.portNumber = port
    // The transcription endpoint builds its Cohere prompt from the server's chat template, so the
    // Qwen3-only media marker is not published there; a healthy /health response is the readiness
    // gate and there is nothing else to fetch.
    if (this.protocol === 'openai-transcription') return port
    const props = await fetch(`http://127.0.0.1:${port}/props`, { signal }).then(async (response) => await response.json()).catch(() => undefined)
    const marker = (props as { media_marker?: unknown } | undefined)?.media_marker
    if (typeof marker !== 'string' || marker.length === 0) {
      await this.stop()
      throw new Error('speech-multi llama-server did not report a media marker')
    }
    this.marker = marker
    return port
  }

  /**
   * Transcribe one recording over the HTTP API.
   * @param audio - WAV bytes.
   * @param signal - cancellation.
   * @returns the transcript.
   * @throws when the server is not running or answers with an error.
   */
  async transcribe(audio: Uint8Array, signal: AbortSignal, maxTokens = 2048,
    hotwords: readonly string[] = this.options.hotwords ?? [], language?: string | undefined): Promise<string> {
    const port = this.portNumber
    if (port === undefined || !this.running) throw new Error('speech-multi llama-server is not running')
    if (this.protocol === 'openai-transcription') {
      const form = new FormData()
      form.append('file', new Blob([audio], { type: 'audio/wav' }), 'recording.wav')
      form.append('response_format', 'json')
      // An explicit `auto` means detection, which the server selects by leaving the field out.
      if (language !== undefined && language.length > 0 && language !== 'auto') form.append('language', language)
      const response = await fetch(`http://127.0.0.1:${port}${TRANSCRIPTION_ENDPOINT}`, { method: 'POST', body: form, signal })
      const payload: unknown = await response.json().catch(() => undefined)
      if (!response.ok) {
        throw new Error(`speech-multi llama-server answered ${response.status}: ${JSON.stringify(payload).slice(0, 200)}`)
      }
      const text = (payload as { text?: unknown } | undefined)?.text
      return typeof text === 'string' ? text : ''
    }
    const marker = this.marker
    if (marker === undefined) throw new Error('speech-multi llama-server is not running')
    const response = await fetch(`http://127.0.0.1:${port}/completion`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        prompt: { prompt_string: audioPrompt(marker, hotwords), multimodal_data: [Buffer.from(audio).toString('base64')] },
        temperature: 0,
        n_predict: maxTokens,
      }),
      signal,
    })
    const payload: unknown = await response.json().catch(() => undefined)
    if (!response.ok) {
      throw new Error(`speech-multi llama-server answered ${response.status}: ${JSON.stringify(payload).slice(0, 200)}`)
    }
    const text = (payload as { content?: unknown } | undefined)?.content
    return typeof text === 'string' ? text : ''
  }

  /**
   * Send one minimal completion, purely to keep the device busy.
   *
   * On the Intel Mac Metal path the driver reclaims an idle model within about five seconds, and the
   * next recording then pays around a second to put the weights back. One token costs milliseconds
   * and keeps them resident. The answer is discarded: nothing here is a transcription.
   * @param signal - cancellation.
   * @throws when the server does not answer, so a caller can stop trying.
   */
  async ping(signal: AbortSignal): Promise<void> {
    const port = this.portNumber
    if (port === undefined || !this.running) throw new Error('speech-multi llama-server is not running')
    if (this.protocol === 'openai-transcription') {
      // The Cohere server is encoder-decoder: a text-only completion is not a valid request, and
      // /health already answers only once the weights are loaded.
      const response = await fetch(`http://127.0.0.1:${port}/health`, { signal })
      await response.text().catch(() => '')
      if (!response.ok) throw new Error(`speech-multi llama-server answered ${response.status} to a keepalive`)
      return
    }
    const response = await fetch(`http://127.0.0.1:${port}/completion`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      // The prompt cache is left alone so a real recording does not inherit a warm-up entry.
      body: JSON.stringify({ prompt: 'a', n_predict: 1, temperature: 0, cache_prompt: false }),
      signal,
    })
    await response.text().catch(() => '')
    if (!response.ok) throw new Error(`speech-multi llama-server answered ${response.status} to a keepalive`)
  }

  /**
   * Stop the process and release its memory.
   *
   * Terminates politely first: llama.cpp frees the device buffers on SIGTERM, and a forced kill
   * would leave the driver reclaiming them on its own schedule.
   */
  async stop(): Promise<void> {
    const child = this.child
    this.child = undefined
    this.portNumber = undefined
    this.marker = undefined
    if (child === undefined || child.exitCode !== null || child.signalCode !== null) {
      await Promise.resolve(this.options.onStopped?.()).catch(() => undefined)
      return
    }
    const exited = new Promise<void>((resolve) => {
      child.once('exit', (code, signal) => {
        // A non-zero exit is how a corrupted library combination shows up: the process aborts on
        // shutdown after answering correctly, so without this line the fault leaves no trace at all.
        if (code !== null && code !== 0) {
          this.options.onLog?.(`llama-server exited with code ${code} (signal ${signal ?? 'none'})`)
        }
        resolve()
      })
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
