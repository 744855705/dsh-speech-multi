/**
 * Keep one client's selection hold and GPU pre-check in step with the provider chosen by its UI.
 *
 * DeepSeek Harness owns the plugin selection and exposes changes through its official `follow()`
 * stream; the plugin does not wrap `configure()` to make this work. The native engine owns the
 * selection ledger and VRAM pre-check: this adapter only calls `dsh-speech-engine select` and
 * `release-selection`.
 */
import { execFile } from 'node:child_process'
import type { Context } from '@deepseek-ai/cordis'
import type { Config } from '../config.ts'
import { resolveEngineBinary } from '../engine/binary.ts'
import type { EngineSpeechProvider, VisibleProviders } from './engine-provider.ts'

interface SelectionSnapshot {
  readonly selection: { readonly providerId: string }
}

interface FollowService {
  follow(caller: AbortSignal): AsyncIterable<SelectionSnapshot>
  snapshot(): SelectionSnapshot
}

interface SelectionOutcome {
  readonly ok: boolean
  readonly error?: string | undefined
}

/** Run one engine CLI command and collect its output. */
function runEngineCli(args: readonly string[]): Promise<string> {
  const binary = resolveEngineBinary()
  return new Promise((resolvePromise, rejectPromise) => {
    execFile(binary, [...args], { encoding: 'utf8', env: process.env, timeout: 60_000, windowsHide: true }, (error, stdout, stderr) => {
      if (error !== null) {
        rejectPromise(new Error(stderr.trim() || error.message))
        return
      }
      resolvePromise(stdout)
    })
  })
}

/** Keeps the plugin's selected provider held and pre-checked. */
export class SelectionSync {
  private readonly abort = new AbortController()
  private task: Promise<void> | undefined
  private current: string | undefined
  private disposed = false

  constructor(
    private readonly ctx: Context,
    private readonly config: Config,
    private readonly visible: VisibleProviders,
    private readonly providers: ReadonlyMap<string, EngineSpeechProvider>,
    private readonly clientId: string,
  ) {}

  /** Start observing the host's selection. */
  start(): void {
    for (const [id, provider] of this.providers) {
      provider.setRecheckHandler?.(async () => {
        await this.recheck(id)
      })
    }
    const speech = (this.ctx as unknown as { speechToText?: FollowService }).speechToText
    if (speech === undefined || typeof speech.follow !== 'function') return
    this.task = (async () => {
      try {
        const initial = speech.snapshot().selection.providerId
        await this.apply(initial)
      } catch (error) {
        this.ctx.logger.warn(`speech-multi could not read the initial selection: ${String(error)}`)
      }
      await this.follow(speech)
    })().catch((error: unknown) => {
      if (!this.abort.signal.aborted) this.ctx.logger.warn(`speech-multi selection observer stopped: ${String(error)}`)
    })
  }

  private async select(providerId: string): Promise<SelectionOutcome> {
    const output = await runEngineCli([
      'select', '--data-root', this.config.dataRoot, '--client-id', this.clientId,
      '--role', 'plugin', '--provider', providerId, '--pid', String(process.pid),
    ])
    let parsed: unknown
    try {
      parsed = JSON.parse(output)
    } catch {
      return { ok: false, error: `speech-multi engine returned an unreadable selection result for ${providerId}` }
    }
    if (typeof parsed !== 'object' || parsed === null) return { ok: false, error: `speech-multi engine returned an unreadable selection result for ${providerId}` }
    const record = parsed as { readonly ok?: unknown; readonly error?: unknown }
    return {
      ok: record.ok === true,
      error: typeof record.error === 'string' ? record.error : undefined,
    }
  }

  private async release(): Promise<void> {
    await runEngineCli(['release-selection', '--data-root', this.config.dataRoot, '--client-id', this.clientId])
  }

  private markUnavailable(providerId: string, message: string): void {
    this.providers.get(providerId)?.setUnavailable(message)
    this.ctx.logger.warn(message)
  }

  /** Re-run the selection and VRAM pre-check for the currently selected provider. */
  async recheck(providerId: string): Promise<void> {
    if (this.disposed || this.current !== providerId || !this.visible.byId.has(providerId)) return
    try {
      const result = await this.select(providerId)
      if (this.disposed || this.current !== providerId) return
      if (result.ok) {
        this.providers.get(providerId)?.setUnavailable(undefined)
      } else {
        this.markUnavailable(providerId, result.error ?? `speech-multi provider ${providerId} is unavailable`)
      }
    } catch (error) {
      if (!this.disposed) this.ctx.logger.warn(`speech-multi could not re-check ${providerId}: ${String(error)}`)
    }
  }

  private async follow(speech: FollowService): Promise<void> {
    for await (const snapshot of speech.follow(this.abort.signal)) {
      if (this.disposed) return
      await this.apply(snapshot.selection.providerId)
    }
  }

  private async apply(providerId: string): Promise<void> {
    if (this.disposed || providerId === this.current) return
    const previous = this.current
    this.current = providerId
    try {
      for (const provider of this.providers.values()) provider.setUnavailable(undefined)
      if (!this.visible.byId.has(providerId)) {
        await this.release()
        if (previous !== undefined) this.providers.get(previous)?.disconnect?.()
        return
      }
      const result = await this.select(providerId)
      if (previous !== undefined && previous !== providerId) this.providers.get(previous)?.disconnect?.()
      if (!result.ok && !this.disposed) {
        this.markUnavailable(providerId, result.error ?? `speech-multi provider ${providerId} is unavailable`)
      }
    } catch (error) {
      this.current = undefined
      if (!this.disposed) this.ctx.logger.warn(`speech-multi could not update the selection hold: ${String(error)}`)
    }
  }

  /** Stop observing and release this plugin's hold; other clients keep their providers. */
  async dispose(): Promise<void> {
    this.disposed = true
    for (const provider of this.providers.values()) provider.setRecheckHandler?.(undefined)
    this.abort.abort(new Error('speech-multi selection observer disposed'))
    await this.task?.catch(() => undefined)
    try {
      await this.release()
    } catch (error) {
      this.ctx.logger.warn(`speech-multi could not release the selection hold: ${String(error)}`)
    }
  }
}
