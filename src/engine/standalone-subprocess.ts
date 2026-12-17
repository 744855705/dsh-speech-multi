/**
 * The small slice of the subprocess service the engine's ONNX worker needs.
 *
 * The plugin gets this from DeepSeek Harness; the standalone backend has no harness, so it
 * implements the same shape with Node's own `child_process`. Only the modes the worker actually
 * uses are supported, and unsupported combinations fail loudly instead of silently changing
 * behaviour.
 */
import { spawn as spawnChild, type ChildProcess } from 'node:child_process'
import type { Readable, Writable } from 'node:stream'

interface CollectedSpec {
  readonly maxBytes: number
  readonly spill?: { readonly maxBytes: number } | undefined
}

interface SpawnStdio {
  readonly stdin: 'ignore' | 'pipe' | { readonly data: string }
  readonly stdout: 'pipe' | 'inherit' | CollectedSpec
  readonly stderr: 'pipe' | 'inherit' | CollectedSpec
  readonly control?: 'pipe' | undefined
}

interface SpawnSpec {
  readonly argv: readonly string[]
  readonly cwd: string
  readonly stdio: SpawnStdio
  readonly graceMs: number
  readonly signal?: AbortSignal | undefined
  readonly env?: NodeJS.ProcessEnv | undefined
}

interface Outcome {
  readonly exitCode: number | null
  readonly signal: NodeJS.Signals | null
}

interface OutputRead {
  readonly text: string
  readonly nextOffset: number
  readonly lossy: boolean
}

interface OutputReader {
  readFrom(offset: number): OutputRead
}

interface Handle {
  readonly stdin: Writable | undefined
  readonly stdout: Readable | undefined
  readonly stderr: Readable | undefined
  readonly control: undefined
  readonly collected: {
    readonly stdout?: OutputReader | undefined
    readonly stderr?: OutputReader | undefined
  }
  readonly done: Promise<Outcome>
  terminate(): void
  waitForExit(signal?: AbortSignal): Promise<boolean>
}

/** Bounded tail of one collected stream. */
class Collect {
  private text = ''
  private total = 0
  private truncated = false

  constructor(private readonly limit: number) {}

  append(chunk: Buffer): void {
    const value = chunk.toString('utf8')
    this.total += Buffer.byteLength(value)
    this.text += value
    let bytes = Buffer.byteLength(this.text)
    while (bytes > this.limit && this.text.length > 1) {
      this.truncated = true
      const excess = bytes - this.limit
      let cut = 0
      let cutBytes = 0
      while (cut < this.text.length && cutBytes < excess) {
        const code = this.text.codePointAt(cut)
        const size = code === undefined ? 1 : code > 0xffff ? 4 : 1
        cut += size
        cutBytes += Buffer.byteLength(this.text.slice(cut - size, cut))
      }
      this.text = this.text.slice(cut)
      bytes = Buffer.byteLength(this.text)
    }
  }

  reader(): OutputReader {
    return {
      readFrom: (offset: number): OutputRead => ({
        text: this.text,
        nextOffset: this.total,
        lossy: this.truncated || offset < this.total - Buffer.byteLength(this.text),
      }),
    }
  }
}

function childEnvironment(extra: NodeJS.ProcessEnv | undefined): NodeJS.ProcessEnv {
  const merged: NodeJS.ProcessEnv = { ...process.env }
  for (const [key, value] of Object.entries(extra ?? {})) {
    if (value === undefined) delete merged[key]
    else merged[key] = value
  }
  return merged
}

function stdioMode(spec: 'ignore' | 'pipe' | 'inherit' | CollectedSpec): 'ignore' | 'pipe' | 'inherit' {
  return typeof spec === 'object' ? 'pipe' : spec
}

/**
 * Spawn one child process with the handle shape the worker provider expects.
 * @param spec - fully specified argv, cwd and stdio.
 * @returns a live handle.
 */
export function spawnStandalone(spec: SpawnSpec): Handle {
  if (spec.stdio.control === 'pipe') throw new Error('speech-multi standalone subprocess does not support a control channel')
  const stdoutCollect = typeof spec.stdio.stdout === 'object' ? new Collect(spec.stdio.stdout.maxBytes) : undefined
  const stderrCollect = typeof spec.stdio.stderr === 'object' ? new Collect(spec.stdio.stderr.maxBytes) : undefined
  const child: ChildProcess = spawnChild(spec.argv[0] ?? '', spec.argv.slice(1), {
    cwd: spec.cwd,
    env: childEnvironment(spec.env),
    stdio: [
      spec.stdio.stdin === 'ignore' ? 'ignore' : 'pipe',
      stdioMode(spec.stdio.stdout),
      stdioMode(spec.stdio.stderr),
    ],
    windowsHide: true,
  })
  if (spec.stdio.stdin !== 'ignore' && spec.stdio.stdin !== 'pipe') {
    child.stdin?.end(spec.stdio.stdin.data)
  }
  child.stdout?.on('data', (chunk: Buffer) => {
    stdoutCollect?.append(chunk)
  })
  child.stderr?.on('data', (chunk: Buffer) => {
    stderrCollect?.append(chunk)
  })
  const done = new Promise<Outcome>((resolve) => {
    let settled = false
    const settle = (outcome: Outcome): void => {
      if (settled) return
      settled = true
      resolve(outcome)
    }
    child.once('close', (code, signal) => {
      settle({ exitCode: code, signal })
    })
    child.once('error', () => {
      settle({ exitCode: null, signal: null })
    })
  })
  let terminated = false
  const terminate = (): void => {
    if (terminated) return
    terminated = true
    try {
      child.kill('SIGTERM')
    } catch {
      // The process may have exited between the exit observation and the signal.
    }
    const timer = setTimeout(() => {
      try {
        child.kill('SIGKILL')
      } catch {
        // Already gone.
      }
    }, Math.max(1, spec.graceMs))
    timer.unref?.()
  }
  const abort = (): void => {
    terminate()
  }
  if (spec.signal !== undefined) {
    if (spec.signal.aborted) terminate()
    else spec.signal.addEventListener('abort', abort, { once: true })
  }
  return {
    stdin: spec.stdio.stdin === 'ignore' ? undefined : child.stdin ?? undefined,
    stdout: spec.stdio.stdout === 'pipe' ? child.stdout ?? undefined : undefined,
    stderr: spec.stdio.stderr === 'pipe' ? child.stderr ?? undefined : undefined,
    control: undefined,
    collected: {
      ...stdoutCollect === undefined ? {} : { stdout: stdoutCollect.reader() },
      ...stderrCollect === undefined ? {} : { stderr: stderrCollect.reader() },
    },
    done,
    terminate,
    waitForExit: async (signal?: AbortSignal): Promise<boolean> => {
      if (signal?.aborted === true) return false
      return await new Promise<boolean>((resolve) => {
        let settled = false
        const finish = (value: boolean): void => {
          if (settled) return
          settled = true
          signal?.removeEventListener('abort', onAbort)
          resolve(value)
        }
        const onAbort = (): void => finish(false)
        signal?.addEventListener('abort', onAbort, { once: true })
        void done.then(() => finish(true))
      })
    },
  }
}

/** Minimal logger shape accepted by the engine providers. */
export interface EngineLogger {
  info(message: string): void
  warn(message: string, error?: unknown): void
  debug?(message: string): void
}

/**
 * Build the Context-shaped object the existing providers expect.
 * @param logger - where provider diagnostics go.
 * @returns object with `logger` and `subprocess.spawn`.
 */
export function standaloneContext(logger: EngineLogger): { logger: EngineLogger; subprocess: { spawn: (spec: SpawnSpec) => Handle } } {
  return {
    logger,
    subprocess: {
      spawn: (spec: SpawnSpec): Handle => spawnStandalone(spec),
    },
  }
}
