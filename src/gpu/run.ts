/**
 * Running llama.cpp's multimodal CLI for one recording.
 *
 * The runtime is a batch tool, not a server: `llama-mtmd-cli` loads the model, transcribes, and
 * exits. Measured on the 7900 XTX, load is about a second and a three-minute recording finishes in
 * roughly five, so a fresh process per request costs little and keeps nothing resident between
 * dictations. Results go to stdout while every log line goes to stderr, which is what makes the
 * transcript readable without post-processing heuristics.
 */
import { spawn } from 'node:child_process'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { sanitize } from '../health.ts'
import type { GpuFilePaths } from './files.ts'
import { contextFor, type GpuInferenceProtocol } from './spec.ts'

/** Media placeholder `llama-mtmd-cli` substitutes with the loaded audio. */
const MTMD_MEDIA_MARKER = '<__media__>'

/** The Qwen3-ASR instruction; Cohere's chat template supplies its own task turn. */
const QWEN3_PROMPT = '转写这段音频。'

/** Everything one transcription needs. */
export interface LlamaRequest {
  /** Path to `llama-mtmd-cli` inside the built tree. */
  readonly binary: string
  /** Model and audio tower, already resolved on disk. */
  readonly files: GpuFilePaths
  /** WAV bytes as received from the Host. */
  readonly audio: Uint8Array
  /** Decoded length, which selects the context size. */
  readonly audioSeconds: number
  /** CPU threads; the audio tower runs on the CPU while the text model runs on the GPU. */
  readonly threads: number
  /** Cancels the process. */
  readonly signal: AbortSignal
  /** Library path the runtime needs; the caller knows the platform. */
  readonly environment?: Record<string, string> | undefined
  /** Force the processor backend; the default offloads every layer to the GPU. */
  readonly cpu?: boolean | undefined
  /** Wire protocol the model is driven over; omitted keeps the Qwen3 batch path. */
  readonly protocol?: GpuInferenceProtocol | undefined
  /** Requested language, or `auto` for detection. */
  readonly language?: string | undefined
}

/** One transcription result. */
export interface LlamaResult {
  readonly text: string
  /** Wall time spent inside the runtime, in seconds. */
  readonly inferenceSeconds: number
}

/**
 * Strip the runtime's own framing from stdout.
 *
 * The model answers with a language tag in front of the transcript — `language Chinese<asr_text>`
 * — which is part of the model's output format rather than the audio, so it never reaches the user.
 * {@link sanitize} also removes the marker tokens and the decoder's other control strings.
 * @param stdout - everything the process wrote to standard output.
 * @returns the transcript.
 */
export function parseTranscript(stdout: string): string {
  const lines = stdout.split('\n').map((line) => line.trim()).filter((line) => line.length > 0)
  return sanitize(lines.join('')).trim()
}

/**
 * Arguments for one batch transcription.
 *
 * On the processor every layer stays off the device, and the audio tower must be pinned there too:
 * its offload default follows the selected device, so without the flag a CPU run would still claim
 * GPU memory and fail where the card is full.
 * @param files - model and audio tower.
 * @param audioPath - WAV file to transcribe.
 * @param audioSeconds - recording length, which selects the context size.
 * @param threads - CPU threads.
 * @param cpu - true to run entirely on the processor.
 * @param protocol - wire protocol the model is driven over.
 * @param language - requested language, or `auto` for detection.
 * @returns the arguments after the program name.
 */
export function transcribeArguments(files: GpuFilePaths, audioPath: string, audioSeconds: number,
  threads: number, cpu = false, protocol: GpuInferenceProtocol = 'qwen3-completion',
  language?: string | undefined): string[] {
  const prompt: string[] = protocol === 'openai-transcription'
    // Cohere selects the transcript mode and language through its system turn, and its chat
    // template expects the media marker as the only user content. The CLI still needs a
    // non-empty prompt to take the single-shot path, so the marker itself is handed over; the
    // Qwen3 Chinese instruction is not used here.
    ? [
        ...language !== undefined && language.length > 0 && language !== 'auto'
          ? ['-sys', `<|verbatim|><|${language.toLowerCase()}|>`]
          : [],
        '-p', MTMD_MEDIA_MARKER,
      ]
    : ['-p', QWEN3_PROMPT]
  return [
    '-m', files.model,
    '--mmproj', files.mmproj,
    '--audio', audioPath,
    ...prompt,
    '-n', '4096',
    '--temp', '0',
    '-ngl', cpu ? '0' : '99',
    ...cpu ? ['--no-mmproj-offload'] : [],
    '-t', String(threads),
    '-c', String(contextFor(audioSeconds)),
  ]
}

/**
 * Transcribe one recording.
 * @param request - binary, model files, audio and cancellation.
 * @returns the transcript and how long the runtime took.
 * @throws when the process exits non-zero, or when cancellation fired.
 */
export async function transcribeWithLlama(request: LlamaRequest): Promise<LlamaResult> {
  const directory = await mkdtemp(join(tmpdir(), 'dsh-speech-gpu-'))
  const wav = join(directory, 'recording.wav')
  await writeFile(wav, request.audio)
  const started = Date.now()
  try {
    const argv = transcribeArguments(request.files, wav, request.audioSeconds, request.threads, request.cpu === true,
      request.protocol, request.language)
    const stdout = await runProcess(request.binary, argv, request.signal, request.environment)
    return { text: parseTranscript(stdout), inferenceSeconds: (Date.now() - started) / 1000 }
  } finally {
    await rm(directory, { recursive: true, force: true })
  }
}

/**
 * Run the CLI and collect standard output.
 *
 * The shared libraries sit next to the binary in a source build, so the loader path is pointed at
 * that directory instead of relying on an installed one.
 * @param binary - executable path.
 * @param argv - arguments after the program name.
 * @param signal - cancellation; the process is killed when it fires.
 * @returns standard output.
 */
async function runProcess(binary: string, argv: readonly string[], signal: AbortSignal,
  environment?: Record<string, string> | undefined): Promise<string> {
  signal.throwIfAborted()
  return await new Promise<string>((resolve, reject) => {
    const child = spawn(binary, [...argv], {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, ...environment ?? {} },
    })
    const out: Buffer[] = []
    let stderr = ''
    const abort = (): void => {
      child.kill('SIGTERM')
    }
    signal.addEventListener('abort', abort, { once: true })
    child.stdout.on('data', (chunk: Buffer) => out.push(chunk))
    child.stderr.on('data', (chunk: Buffer) => {
      stderr = `${stderr}${chunk.toString('utf8')}`.slice(-4000)
    })
    child.on('error', (error) => {
      signal.removeEventListener('abort', abort)
      reject(error)
    })
    child.on('close', (code) => {
      signal.removeEventListener('abort', abort)
      if (signal.aborted) {
        reject(new Error('speech-multi transcription cancelled'))
        return
      }
      if (code !== 0) {
        reject(new Error(`llama-mtmd-cli exited with ${String(code)}: ${stderr.trim().slice(-400)}`))
        return
      }
      resolve(Buffer.concat(out).toString('utf8'))
    })
  })
}
