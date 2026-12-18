/**
 * Record one utterance to a 16 kHz mono PCM16 WAV with the host's own audio tool.
 *
 * The IME does not link an audio library: PipeWire/PulseAudio/ALSA already expose command-line
 * recorders that negotiate 16 kHz mono s16 directly. Starting one is cheap and the finished WAV
 * feeds the engine's strict decoder without a resampling step.
 *
 * macOS uses the IME's own InputMethodKit executable in `--record` mode: Node cannot
 * drive AVAudioEngine itself, and the executable already owns the app bundle whose
 * Info.plist carries the microphone usage description.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import { existsSync } from 'node:fs'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { basename, delimiter, dirname, join } from 'node:path'

/** Live recording handle. */
export interface Recording {
  /** WAV file path while recording. */
  readonly path: string
  /** Stop politely and return the finished WAV bytes. */
  stop(): Promise<Uint8Array>
  /** Stop and discard the recording. */
  cancel(): Promise<void>
}

/** Options for starting one recording. */
export interface RecorderOptions {
  /** Input source name; undefined uses the system default. */
  readonly device?: string | undefined
  /** Hard ceiling; the recording stops automatically at this length. */
  readonly maxSeconds?: number | undefined
  /** Recorder executable or kind override (`pw-record`, `parecord`, `arecord`, or a path). */
  readonly tool?: string | undefined
  readonly environment?: NodeJS.ProcessEnv | undefined
}

export type RecorderKind = 'pw-record' | 'parecord' | 'arecord' | 'wasapi' | 'macos'

function executableExists(path: string): boolean {
  try {
    return existsSync(path)
  } catch {
    return false
  }
}

export function findOnPath(command: string, environment: NodeJS.ProcessEnv = process.env): string | undefined {
  // Windows spells the variable Path and separates entries with ';'. Looking only
  // for `PATH`/':' there silently broke recorder discovery on Windows.
  let pathValue: string | undefined
  for (const key of Object.keys(environment)) {
    if (key.toLowerCase() === 'path') {
      pathValue = environment[key]
      break
    }
  }
  const path = pathValue ?? process.env.PATH ?? ''
  for (const directory of path.split(delimiter)) {
    if (directory.length === 0) continue
    const candidate = join(directory, command)
    if (executableExists(candidate)) return candidate
  }
  return undefined
}

/**
 * Decide which protocol a recorder executable speaks.
 * @param tool - executable path or name.
 * @param environment - optional explicit kind set by the macOS frontend.
 * @returns the recorder protocol.
 */
export function recorderKind(tool: string, environment: NodeJS.ProcessEnv = process.env): RecorderKind {
  const override = environment.DSH_SPEECH_IME_RECORDER_KIND?.trim()
  if (override === 'macos' || override === 'wasapi' || override === 'parecord' || override === 'arecord' || override === 'pw-record') {
    return override
  }
  const name = basename(tool)
  if (name.includes('wasapi')) return 'wasapi'
  if (name.includes('macos')) return 'macos'
  if (name.includes('parecord')) return 'parecord'
  if (name.includes('arecord')) return 'arecord'
  return 'pw-record'
}

/** Arguments for one recorder protocol. */
export function recorderArguments(kind: RecorderKind, file: string, device: string | undefined): string[] {
  switch (kind) {
    case 'pw-record':
      return [
        '--rate', '16000',
        '--channels', '1',
        '--format', 's16',
        '--latency', '20ms',
        '--container', 'wav',
        ...device === undefined ? [] : ['--target', device],
        file,
      ]
    case 'parecord':
      return [
        `--device=${device ?? '@DEFAULT_SOURCE@'}`,
        '--rate=16000',
        '--channels=1',
        '--format=s16le',
        '--file-format=wav',
        '--client-name=dsh-speech-ime',
        file,
      ]
    case 'arecord':
      return [
        '-q',
        '-f', 'S16_LE',
        '-r', '16000',
        '-c', '1',
        '-t', 'wav',
        ...device === undefined ? [] : ['-D', device],
        file,
      ]
    case 'wasapi':
      return ['--output', file]
    case 'macos':
      return ['--record', file]
  }
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function waitExit(child: ChildProcess, timeoutMs: number): Promise<boolean> {
  if (child.exitCode !== null || child.signalCode !== null) return true
  return await new Promise<boolean>((resolve) => {
    const timer = setTimeout(() => {
      resolve(false)
    }, timeoutMs)
    child.once('exit', () => {
      clearTimeout(timer)
      resolve(true)
    })
  })
}

async function terminate(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return
  child.kill('SIGINT')
  if (await waitExit(child, 3_000)) return
  child.kill('SIGTERM')
  if (await waitExit(child, 1_000)) return
  child.kill('SIGKILL')
  await waitExit(child, 1_000)
}

/**
 * Start one recording.
 * @param options - device, maximum length and recorder choice.
 * @returns the live handle.
 * @throws when no recorder is available or it fails to start.
 */
export async function startRecording(options: RecorderOptions = {}): Promise<Recording> {
  const environment = options.environment ?? process.env
  const explicit = options.tool ?? environment.DSH_SPEECH_IME_RECORDER?.trim()
  const platform = process.platform
  const bundledWindowsRecorder = join(dirname(process.execPath), 'wasapi-recorder.exe')
  const tool = explicit !== undefined && explicit.length > 0
    ? (explicit.includes('/') ? explicit : findOnPath(explicit, environment) ?? explicit)
    : platform === 'win32'
      ? (executableExists(bundledWindowsRecorder) ? bundledWindowsRecorder : findOnPath('wasapi-recorder.exe', environment))
      : findOnPath('pw-record', environment) ?? findOnPath('parecord', environment) ?? findOnPath('arecord', environment)
  if (tool === undefined || !executableExists(tool)) {
    throw new Error(platform === 'win32'
      ? 'speech-multi IME found no Windows audio recorder (wasapi-recorder.exe)'
      : platform === 'darwin'
        ? 'speech-multi IME found no macOS recorder (the InputMethodKit app should set DSH_SPEECH_IME_RECORDER)'
        : 'speech-multi IME found no audio recorder (pw-record, parecord or arecord)')
  }
  const kind = recorderKind(tool, environment)
  const directory = await mkdtemp(join(tmpdir(), 'dsh-speech-ime-'))
  const file = join(directory, 'recording.wav')
  const argv = recorderArguments(kind, file, options.device)
  const interactive = kind === 'wasapi' || kind === 'macos'
  const child = spawn(tool, argv, { stdio: [interactive ? 'pipe' : 'ignore', 'ignore', 'pipe'], windowsHide: true })
  let stderr = ''
  child.stderr?.on('data', (chunk: Buffer) => {
    stderr = `${stderr}${chunk.toString('utf8')}`.slice(-4_000)
  })
  const started = await new Promise<boolean>((resolve) => {
    let settled = false
    const onSpawn = (): void => {
      if (settled) return
      settled = true
      resolve(true)
    }
    const onError = (): void => {
      if (settled) return
      settled = true
      resolve(false)
    }
    child.once('spawn', onSpawn)
    child.once('error', onError)
    child.once('exit', () => {
      if (settled) return
      settled = true
      resolve(false)
    })
  })
  if (!started) {
    await rm(directory, { recursive: true, force: true })
    throw new Error(`speech-multi IME recorder ${tool} could not start${stderr.trim().length > 0 ? `: ${stderr.trim()}` : ''}`)
  }
  // Catch an immediate configuration error (bad source name, no server) before reporting success.
  await sleep(120)
  if (child.exitCode !== null || child.signalCode !== null) {
    await rm(directory, { recursive: true, force: true })
    throw new Error(`speech-multi IME recorder ${tool} exited immediately${stderr.trim().length > 0 ? `: ${stderr.trim()}` : ''}`)
  }
  let finished = false
  const cleanup = async (): Promise<void> => {
    await terminate(child)
    await rm(directory, { recursive: true, force: true }).catch(() => undefined)
  }
  const stop = async (): Promise<Uint8Array> => {
    if (finished) throw new Error('speech-multi IME recording already finished')
    finished = true
    if (interactive) {
      child.stdin?.write('stop\n')
      child.stdin?.end()
      if (!(await waitExit(child, 5_000))) await terminate(child)
    } else {
      await terminate(child)
    }
    try {
      const audio = await readFile(file)
      if (audio.length < 46) {
        throw new Error(`speech-multi IME recorder produced no audio${stderr.trim().length > 0 ? `: ${stderr.trim()}` : ''}`)
      }
      return audio
    } finally {
      await rm(directory, { recursive: true, force: true }).catch(() => undefined)
    }
  }
  const cancel = async (): Promise<void> => {
    if (finished) return
    finished = true
    await cleanup()
  }
  return { path: file, stop, cancel }
}
