/**
 * Own the optional G9N9N remote for the IME.
 *
 * The controller is deliberately the only place that decides whether a device
 * link is open: enabled is false by default, an address must be chosen by the
 * user, and nothing here inspects or arbitrates against another process. The
 * settings server and standalone settings process share this object; only the
 * live IME helper enables links and voice delivery.
 */
import type { Backend, Remote, AccessState } from './host/platform/backend.ts'
import { accessFor, loadBackend } from './host/platform/index.ts'
import { watchKeys, type KeySession } from './host/core/keys/key-session.ts'
import { VoiceSession } from './host/core/voice-session.ts'
import { profileForFirmware, resolveFirmwareProfile } from './host/core/voice-firmware.ts'
import type { RoutedEvent } from './host/core/key-source.ts'
import { KEYS, type RemoteKey } from './host/devices/g9n9n.ts'
import { loadPlatformActions, type PlatformActions } from './actions/platform.ts'
import { RemoteActionExecutor, type RemoteImeActions } from './actions/executor.ts'
import {
  defaultRemoteSettings,
  readRemoteSettings,
  validateRemoteSettings,
  writeRemoteSettings,
  type RemoteSettings,
} from './config.ts'

/** Shortest remote press worth sending to the recognizer. */
const MIN_REMOTE_UTTERANCE_SECONDS = 0.3

/** Where remote voice audio and key actions go in a live helper. */
export interface RemoteVoiceSink {
  start(id: number): boolean
  finish(id: number, audio: Uint8Array): Promise<void>
  cancel(id: number): void
  cancelActive(): void
}

/** Status shown by the settings page; it is not a connectivity guarantee. */
export interface RemoteStatus {
  readonly enabled: boolean
  readonly address: string | null
  readonly active: boolean
  readonly voiceConnected: boolean
  readonly keysConnected: boolean
  readonly keyPath?: string | undefined
  readonly lastError?: string | undefined
  readonly lastActionError?: string | undefined
}

/** The complete state the local settings page reads. */
export interface RemoteControllerState {
  readonly platform: string
  readonly settings: RemoteSettings
  readonly devices: readonly Remote[]
  readonly access: AccessState
  readonly keyboardAccess: AccessState
  readonly status: RemoteStatus
  readonly keys: readonly RemoteKey[]
}

/** Options for the controller. */
export interface RemoteControllerOptions {
  readonly environment?: NodeJS.ProcessEnv | undefined
  readonly platform?: NodeJS.Platform | undefined
  /** True only inside the live IME helper. */
  readonly live?: boolean | undefined
  /** Remote key actions that call back into the IME. */
  readonly ime: RemoteImeActions
  /** Remote microphone delivery; absent in a standalone settings process. */
  readonly remoteVoice?: RemoteVoiceSink | undefined
  /** Errors from key actions, in addition to the status field. */
  readonly reportError?: ((message: string) => void) | undefined
  /** Test seams; the shipped helper uses the default loaders. */
  readonly loadBackend?: (() => Promise<Backend | null>) | undefined
  readonly loadPlatformActions?: ((environment: NodeJS.ProcessEnv) => Promise<PlatformActions | null>) | undefined
}

/** Manage settings, optional device links and the remote settings page state. */
export class RemoteController {
  private readonly environment: NodeJS.ProcessEnv
  private readonly platform: NodeJS.Platform
  private readonly live: boolean
  private settings: RemoteSettings = defaultRemoteSettings()
  private backend: Backend | null | undefined
  private platformActions: PlatformActions | null | undefined
  private executor: RemoteActionExecutor | undefined
  private voice: VoiceSession | undefined
  private keys: KeySession | undefined
  private stopKeyLoop: (() => void) | undefined
  private generation = 0
  private started = false
  private disposed = false
  private status: RemoteStatus = {
    enabled: false,
    address: null,
    active: false,
    voiceConnected: false,
    keysConnected: false,
  }

  constructor(private readonly options: RemoteControllerOptions) {
    this.environment = options.environment ?? process.env
    this.platform = options.platform ?? process.platform
    this.live = options.live ?? true
  }

  /** Load settings, resolve platform services, and start the link when configured. */
  async init(): Promise<void> {
    try {
      this.settings = await readRemoteSettings(this.environment)
    } catch (error) {
      this.settings = defaultRemoteSettings()
      this.setStatus({ lastError: error instanceof Error ? error.message : String(error) })
    }
    this.platformActions = await (this.options.loadPlatformActions ?? (env => loadPlatformActions(this.platform, env)))(
      this.environment,
    ).catch(() => null)
    this.executor = new RemoteActionExecutor({
      settings: () => this.settings,
      platformActions: this.platformActions,
      ime: this.options.ime,
      reportError: (message) => {
        this.setStatus({ lastActionError: message })
        this.options.reportError?.(message)
      },
    })
    this.started = true
    await this.applyLinks()
  }

  /** Current settings (useful for tests and the settings page). */
  get currentSettings(): RemoteSettings {
    return this.settings
  }

  /**
   * Validate, store and apply settings from the settings page.
   * @param value - a full settings document from the page.
   * @returns the resulting controller state.
   */
  async updateSettings(value: unknown): Promise<RemoteControllerState> {
    const next = validateRemoteSettings(value)
    await writeRemoteSettings(next, this.environment)
    const linkChanged = next.enabled !== this.settings.enabled || next.address !== this.settings.address
    this.settings = next
    this.executor?.reset()
    if (linkChanged) await this.applyLinks()
    else this.setStatus({ enabled: next.enabled, address: next.address })
    return await this.describe()
  }

  /** Read everything the settings page renders. */
  async describe(options: { readonly fresh?: boolean } = {}): Promise<RemoteControllerState> {
    const backend = await this.ensureBackend().catch(() => null)
    let devices: readonly Remote[] = []
    let access: AccessState
    try {
      if (backend !== null) {
        devices = await backend.list(options)
        access = await backend.access(this.settings.address, options)
      } else {
        access = accessFor(this.platform)
      }
    } catch (error) {
      access = { state: 'unknown', detail: error instanceof Error ? error.message : String(error) }
    }
    let keyboardAccess: AccessState
    try {
      keyboardAccess = this.platformActions === null || this.platformActions === undefined
        ? { state: 'unsupported', detail: `no system-action backend for ${this.platform}` }
        : await this.platformActions.keyboard.access()
    } catch (error) {
      keyboardAccess = { state: 'unknown', detail: error instanceof Error ? error.message : String(error) }
    }
    return {
      platform: this.platform,
      settings: this.settings,
      devices,
      access,
      keyboardAccess,
      status: this.status,
      keys: KEYS,
    }
  }

  /** Stop links and release all resources. */
  async dispose(): Promise<void> {
    if (this.disposed) return
    this.disposed = true
    this.generation += 1
    this.stopLinks()
    this.executor?.dispose()
    try {
      await this.platformActions?.keyboard.dispose?.()
    } catch {
      // a helper that is already gone must not block shutdown
    }
  }

  private setStatus(patch: Partial<RemoteStatus>): void {
    this.status = { ...this.status, ...patch }
  }

  private async ensureBackend(): Promise<Backend | null> {
    if (this.backend === undefined) {
      this.backend = await (this.options.loadBackend ?? (() => loadBackend(this.platform)))()
    }
    return this.backend
  }

  private stopLinks(): void {
    this.generation += 1
    this.stopKeyLoop?.()
    this.stopKeyLoop = undefined
    const keys = this.keys
    this.keys = undefined
    keys?.stop()
    const voice = this.voice
    this.voice = undefined
    voice?.stop()
    this.options.remoteVoice?.cancelActive()
    this.setStatus({
      active: false,
      voiceConnected: false,
      keysConnected: false,
      keyPath: undefined,
    })
  }

  private async applyLinks(): Promise<void> {
    this.stopLinks()
    this.setStatus({ enabled: this.settings.enabled, address: this.settings.address })
    if (!this.started || !this.live) return
    if (!this.settings.enabled) return
    const address = this.settings.address
    if (address === null) {
      this.setStatus({ lastError: 'remote is enabled but no remote address has been selected' })
      return
    }
    const backend = await this.ensureBackend().catch((error: unknown) => {
      this.setStatus({ lastError: error instanceof Error ? error.message : String(error) })
      return null
    })
    if (backend === null) {
      this.setStatus({ lastError: 'no remote platform backend is available on this host' })
      return
    }
    const generation = this.generation
    const reportedFirmware = typeof backend.firmware === 'function'
      ? await backend.firmware(address).catch(() => null)
      : null
    if (this.generation !== generation || this.disposed) return
    const profileOverride = this.environment.G9N9N_VOICE_PROFILE?.trim()
    let profile = profileForFirmware(reportedFirmware)
    if (profileOverride !== undefined && profileOverride.length > 0) {
      const resolved = resolveFirmwareProfile(profileOverride)
      profile = resolved.profile
      if (resolved.problems.length > 0) {
        this.setStatus({ lastError: resolved.problems.join('; ') })
      }
    }
    const voice = new VoiceSession(
      handlers => backend.openVoice(address, handlers),
      {
        onStart: id => {
          if (this.generation !== generation) return
          if (this.options.remoteVoice?.start(id) === false) {
            this.setStatus({ lastError: 'remote voice key pressed while the IME was busy' })
          }
        },
        onCapture: capture => {
          if (this.generation !== generation) return
          if (capture.seconds < MIN_REMOTE_UTTERANCE_SECONDS) {
            this.options.remoteVoice?.cancel(capture.id)
            return
          }
          void this.options.remoteVoice?.finish(capture.id, capture.wav).catch((error: unknown) => {
            this.setStatus({ lastError: error instanceof Error ? error.message : String(error) })
          })
        },
        onEmpty: id => {
          if (this.generation !== generation) return
          this.options.remoteVoice?.cancel(id)
        },
        onLink: connected => {
          if (this.generation !== generation) return
          this.setStatus({ voiceConnected: connected })
        },
      },
      profile,
      'remote',
      profile.keepAliveMs,
      address,
    )
    this.voice = voice
    voice.start()

    const keyLoopState = { stopped: false }
    this.stopKeyLoop = () => {
      keyLoopState.stopped = true
    }
    const keys = watchKeys(backend, address, {
      publish: event => {
        if (this.generation !== generation) return
        const routed = event as { kind?: unknown; keys?: unknown; keyPath?: unknown; reason?: unknown }
        if (routed.kind === 'key') {
          this.executor?.handleEvent(event as RoutedEvent)
          return
        }
        if (routed.kind === 'status') {
          const status = routed as { keys?: boolean; keyPath?: string; reason?: string }
          this.setStatus({
            keysConnected: status.keys === true,
            ...(status.keyPath === undefined ? {} : { keyPath: status.keyPath }),
            ...(status.reason === undefined ? {} : { lastError: status.reason }),
          })
        }
      },
      onPath: path => {
        if (this.generation !== generation) return
        this.setStatus({ keyPath: path })
      },
      isStopped: () => keyLoopState.stopped || this.generation !== generation,
    })
    this.keys = keys
    this.setStatus({ active: true, lastError: undefined })
  }
}
