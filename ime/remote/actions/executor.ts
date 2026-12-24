/**
 * Turn remote key edges into system actions.
 *
 * The remote settings decide whether a key is taken over. A taken-over key runs
 * exactly one action; shortcut and media keys repeat while the key is held, as
 * the remote plugin's bound keys do. Non-mic keys default to not taken over, so
 * this class never invents an action from the old fixed key map.
 */
import type { RemoteKey } from '../host/devices/g9n9n.ts'
import type { RoutedEvent } from '../host/core/key-source.ts'
import type { RemoteAction, RemoteMediaAction, RemoteSettings } from '../config.ts'
import type { PlatformActions } from './platform.ts'
import { parseChord, type ParsedChord } from './chord.ts'
import { runShellCommand } from './command.ts'

/** Input-method actions a remote key may request. */
export interface RemoteImeActions {
  toggleDictation(): Promise<void>
  cancelDictation(): Promise<void>
  confirmDictation(): Promise<void>
  prepareProvider(): Promise<void>
  openSettings(): Promise<void>
}

/** Options for one executor. */
export interface RemoteActionExecutorOptions {
  /** Read the latest settings; config reloads do not need to rebuild the executor. */
  readonly settings: () => RemoteSettings
  readonly platformActions: PlatformActions | null
  readonly ime: RemoteImeActions
  readonly runCommand?: (command: string) => Promise<void>
  readonly reportError?: (message: string) => void
  readonly repeat?: { readonly delayMs: number; readonly intervalMs: number }
}

const DEFAULT_REPEAT = { delayMs: 500, intervalMs: 80 } as const

const MEDIA_CHORDS: Readonly<Record<RemoteMediaAction, string>> = {
  'play-pause': 'MediaPlayPause',
  next: 'MediaTrackNext',
  previous: 'MediaTrackPrevious',
  'volume-up': 'AudioVolumeUp',
  'volume-down': 'AudioVolumeDown',
  mute: 'AudioVolumeMute',
}

interface RepeatState {
  timeout: NodeJS.Timeout | undefined
  interval: NodeJS.Timeout | undefined
}

/** Dispatch remote key events according to the current settings. */
export class RemoteActionExecutor {
  private readonly repeats = new Map<RemoteKey, RepeatState>()
  private readonly repeat: { delayMs: number; intervalMs: number }
  private chain: Promise<void> = Promise.resolve()

  constructor(private readonly options: RemoteActionExecutorOptions) {
    this.repeat = options.repeat ?? DEFAULT_REPEAT
  }

  /** Feed one routed key event. */
  handleEvent(event: RoutedEvent): void {
    if (event.kind !== 'key') return
    this.handleKey(event.key, event.edge)
  }

  /** Handle one key edge directly. */
  handleKey(key: RemoteKey, edge: 'down' | 'up'): void {
    if (edge === 'up') {
      this.stopRepeat(key)
      return
    }
    const binding = this.options.settings().keys[key]
    if (binding?.takeover !== true || binding.action === undefined) return
    const action = binding.action
    this.invoke(key, action)
    if (action.kind === 'shortcut' || action.kind === 'media') this.startRepeat(key, action)
  }

  /** Stop repeats, for example when keys are released by a link loss or config reload. */
  reset(): void {
    for (const key of [...this.repeats.keys()]) this.stopRepeat(key)
  }

  /** Release every timer. */
  dispose(): void {
    this.reset()
  }

  private startRepeat(key: RemoteKey, action: RemoteAction): void {
    this.stopRepeat(key)
    const state: RepeatState = { timeout: undefined, interval: undefined }
    state.timeout = setTimeout(() => {
      state.timeout = undefined
      this.invoke(key, action)
      state.interval = setInterval(() => {
        this.invoke(key, action)
      }, this.repeat.intervalMs)
      state.interval.unref?.()
    }, this.repeat.delayMs)
    state.timeout.unref?.()
    this.repeats.set(key, state)
  }

  private stopRepeat(key: RemoteKey): void {
    const state = this.repeats.get(key)
    if (state === undefined) return
    if (state.timeout !== undefined) clearTimeout(state.timeout)
    if (state.interval !== undefined) clearInterval(state.interval)
    this.repeats.delete(key)
  }

  private invoke(key: RemoteKey, action: RemoteAction): void {
    const run = async (): Promise<void> => {
      try {
        await this.execute(action)
      } catch (error) {
        this.options.reportError?.(
          `remote key ${key}: ${error instanceof Error ? error.message : String(error)}`,
        )
      }
    }
    this.chain = this.chain.then(run, run)
  }

  private async execute(action: RemoteAction): Promise<void> {
    switch (action.kind) {
      case 'shortcut': {
        const chord = parseChord(action.chord)
        if (chord === null) throw new Error(`invalid shortcut: ${action.chord}`)
        await this.inject(chord)
        return
      }
      case 'media':
        await this.inject(this.mediaChord(action.media))
        return
      case 'launch':
        if (this.options.platformActions === null) throw new Error('platform launcher is unavailable')
        await this.options.platformActions.launcher.open(action.target)
        return
      case 'command':
        await (this.options.runCommand ?? runShellCommand)(action.command)
        return
      case 'ime':
        await this.runImeAction(action)
        return
    }
  }

  private mediaChord(media: RemoteMediaAction): ParsedChord {
    const parsed = parseChord(MEDIA_CHORDS[media])
    if (parsed === null) throw new Error(`unsupported media action: ${media}`)
    return parsed
  }

  private async inject(chord: ParsedChord): Promise<void> {
    const platform = this.options.platformActions
    if (platform === null) throw new Error('platform keyboard injection is unavailable')
    await platform.keyboard.inject(chord)
  }

  private async runImeAction(action: Extract<RemoteAction, { kind: 'ime' }>): Promise<void> {
    switch (action.command) {
      case 'toggle-dictation':
        await this.options.ime.toggleDictation()
        return
      case 'cancel-dictation':
        await this.options.ime.cancelDictation()
        return
      case 'confirm-dictation':
        await this.options.ime.confirmDictation()
        return
      case 'prepare-provider':
        await this.options.ime.prepareProvider()
        return
      case 'open-settings':
        await this.options.ime.openSettings()
        return
    }
  }
}
