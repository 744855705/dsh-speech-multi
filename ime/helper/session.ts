/**
 * The input method's session: selection, recording, transcription and commit.
 *
 * The session is the IME client of the shared engine. It holds its selected provider the same way
 * the plugin does, records through the host recorder, and sends each utterance to the selected
 * provider backend with the IME's own language and hotwords. Trigger sources are interchangeable;
 * a remote control can be added later without changing this state machine.
 */
import { randomBytes } from 'node:crypto'
import { open } from 'node:fs/promises'
import { defaultDataRoot } from '../../src/config.ts'
import type { Config } from '../../src/config.ts'
import type { ProviderDescriptor, ResolvedProvider, VisibleProviders } from '../../src/engine/catalog.ts'
import { resolveVisibleProviders } from '../../src/engine/catalog.ts'
import { EngineClient } from '../../src/engine/client.ts'
import { inspectProviderLocal } from '../../src/engine/local-inspect.ts'
import { readSharedConfig, sharedToConfig } from '../../src/engine/shared-config.ts'
import { releaseClientSelection, switchSelection } from '../../src/engine/selection.ts'
import { withSuppliedRuntime } from '../../src/gpu/host.ts'
import { mergeHotwords } from '../../src/hotwords.ts'
import { startRecording, type Recording } from './recorder.ts'
import { SilenceAutoStop } from './auto-stop.ts'
import type { FloatingMicPosition, ImeSettings } from './settings.ts'
import { readImeSettings, writeImeSettings } from './settings.ts'
import type { TriggerEvent, TriggerHub } from './triggers.ts'
import type { DarwinHotkeySpec, LinuxHotkeySpec, WindowsHotkeySpec } from './hotkey-spec.ts'

/** How the current recording was initiated so HUDs and notifications show accurate stop hints. */
export type TriggerSourceKind = 'hold-key' | 'toggle-key' | 'floating-mic' | 'remote'

/** Detailed provider status returned to the unified settings center. */
export interface ImeProviderStatus {
  readonly id: string
  readonly name: string
  readonly device: 'cpu' | 'gpu'
  readonly runtime: string
  readonly expectedMemoryBytes: number
  readonly requiredBytes?: number | undefined
  readonly recommendedDiskBytes?: number | undefined
  readonly preparation: unknown
}

/** Events the session sends to its UI (addon or CLI). */
export type ImeSessionEvent =
  | {
    readonly type: 'state'
    readonly state: 'idle' | 'recording' | 'transcribing' | 'preview' | 'loading' | 'preparing'
    readonly message?: string
    readonly triggerSource?: TriggerSourceKind
    readonly previewText?: string
    readonly preserveError?: boolean
    readonly providerName?: string
    readonly preparationPhase?: string
  }
  | { readonly type: 'commit'; readonly text: string }
  | { readonly type: 'preview'; readonly text: string }
  | { readonly type: 'error'; readonly message: string; readonly code?: string; readonly expiresMs?: number }
  | { readonly type: 'providers'; readonly selected: string; readonly providers: readonly { readonly id: string; readonly name: string; readonly device: string }[] }
  | { readonly type: 'prepare'; readonly providerId: string; readonly preparation: unknown }
  | {
    readonly type: 'settings'
    readonly settings: {
      readonly hotkey: string
      readonly triggerMode: 'hold' | 'toggle'
      readonly autoCommit: boolean
      readonly language: string
      readonly floatingMicSize: number
      readonly hudEnabled?: boolean
      readonly floatingMicPosition?: FloatingMicPosition | null
      readonly hotkeySpec?: WindowsHotkeySpec | null
      readonly darwinHotkeySpec?: DarwinHotkeySpec | null
      readonly linuxHotkeySpec?: LinuxHotkeySpec | null
    }
  }

/** Options for creating a session. */
export interface ImeSessionOptions {
  readonly environment?: NodeJS.ProcessEnv | undefined
  readonly dataRoot?: string | undefined
  readonly settings?: ImeSettings | undefined
  readonly onEvent: (event: ImeSessionEvent) => void
}

type SessionState = 'idle' | 'recording' | 'transcribing' | 'preview'

/** One IME client session. */
export class ImeSession {
  private readonly environment: NodeJS.ProcessEnv
  private readonly onEvent: (event: ImeSessionEvent) => void
  private settings!: ImeSettings
  private dataRoot!: string
  private visible!: VisibleProviders
  private descriptor!: ProviderDescriptor
  private resolved!: ResolvedProvider
  private client!: EngineClient
  private readonly clients = new Map<string, EngineClient>()
  private readonly clientId = `ime:${process.pid}:${randomBytes(6).toString('hex')}`
  private state: SessionState = 'idle'
  private recording: Recording | undefined
  private remoteEpisodeId: number | undefined
  private recordingTimer: ReturnType<typeof setTimeout> | undefined
  private autoStopTimer: ReturnType<typeof setInterval> | undefined
  private autoStopOffset = 44
  private transcribeAbort: AbortController | undefined
  private pendingText: string | undefined
  private stopped = false
  private available = true
  private availabilityError: string | undefined
  private startingUtterance = false
  private pendingRelease = false
  private readonly livePreparations = new Map<string, unknown>()

  constructor(options: ImeSessionOptions) {
    this.environment = options.environment ?? process.env
    this.onEvent = options.onEvent
    this.optionsDataRoot = options.dataRoot
    this.initialSettings = options.settings
  }

  private readonly optionsDataRoot: string | undefined
  private readonly initialSettings: ImeSettings | undefined

  /** Effective settings (available after init). */
  get currentSettings(): ImeSettings {
    return this.settings
  }

  /** Data root in use. */
  get root(): string {
    return this.dataRoot
  }

  /** Selected provider descriptor. */
  get provider(): ProviderDescriptor {
    return this.descriptor
  }

  /** Visible providers offered by the settings page. */
  get providerOptions(): readonly { readonly id: string; readonly name: string }[] {
    return this.visible.all.map((provider) => ({
      id: provider.descriptor.id,
      name: provider.descriptor.displayName,
    }))
  }

  /** Why the selected provider is unavailable, if it is. */
  get unavailableError(): string | undefined {
    return this.availabilityError
  }

  /** Current session state. */
  get currentState(): SessionState {
    return this.state
  }

  /**
   * Load shared configuration, resolve visible providers, and hold the IME's selection.
   * @returns after the initial state was published.
   */
  async init(): Promise<void> {
    this.settings = this.initialSettings ?? await readImeSettings(this.environment)
    const override = this.environment.DSH_SPEECH_IME_DATA_ROOT?.trim()
    this.dataRoot = this.optionsDataRoot ?? (override === undefined || override.length === 0 ? defaultDataRoot(this.environment) : override)
    const shared = await readSharedConfig(this.dataRoot)
    const config: Config = withSuppliedRuntime(sharedToConfig(shared), this.environment)
    this.visible = resolveVisibleProviders(config, { platform: process.platform, logger: { info: () => {}, warn: () => {} } })
    const defaultId = this.visible.defaultImeProviderId
    const wanted = this.settings.providerId !== null && this.visible.byId.has(this.settings.providerId)
      ? this.settings.providerId
      : defaultId
    if (wanted === undefined) throw new Error('speech-multi IME found no visible CPU provider to select')
    await this.select(wanted, false)
    this.emit({
      type: 'providers',
      selected: this.descriptor.id,
      providers: this.visible.all.map((provider) => ({
        id: provider.descriptor.id,
        name: provider.descriptor.displayName,
        device: provider.descriptor.device,
      })),
    })
    this.emit({ type: 'state', state: 'idle' })
  }

  private emit(event: ImeSessionEvent): void {
    this.onEvent(event)
  }

  private clientFor(providerId: string): EngineClient {
    let client = this.clients.get(providerId)
    if (client === undefined) {
      client = new EngineClient({
        dataRoot: this.dataRoot,
        providerId,
        role: 'ime',
        clientId: `${this.clientId}:${providerId}`,
      })
      client.onEvent((event) => {
        if (event.event !== 'state') return
        this.livePreparations.set(providerId, event.data)
        if (providerId !== this.descriptor.id) return
        this.emit({ type: 'prepare', providerId, preparation: event.data })
        const state = event.data
        if (typeof state === 'object' && state !== null) {
          const phase = (state as { phase?: unknown }).phase
          if (this.state === 'idle' && (phase === 'loading' || phase === 'downloading' || phase === 'checking' || phase === 'waking')) {
            this.emit({
              type: 'state',
              state: 'preparing',
              providerName: this.descriptor.displayName,
              preparationPhase: String(phase),
            })
          } else if (this.state === 'idle' && (phase === 'ready' || phase === 'standby' || phase === 'unprepared')) {
            this.emit({
              type: 'state',
              state: 'idle',
              providerName: this.descriptor.displayName,
              preparationPhase: String(phase),
            })
          } else if (this.state === 'idle' && phase === 'failed') {
            const msg = typeof (state as { message?: unknown }).message === 'string'
              ? (state as { message: string }).message
              : '模型准备失败'
            this.emit({ type: 'error', code: 'prepare-failed', message: msg, expiresMs: 5_000 })
            this.emit({ type: 'state', state: 'idle', preserveError: true })
          }
        }
      })
      this.clients.set(providerId, client)
    }
    return client
  }

  private async unloadProvider(providerId: string): Promise<void> {
    const client = this.clients.get(providerId) ?? new EngineClient({ dataRoot: this.dataRoot, providerId, role: 'ime', clientId: `${this.clientId}:${providerId}` })
    try {
      await client.unloadExisting()
    } finally {
      if (!this.clients.has(providerId)) client.close()
    }
  }

  /**
   * Switch the IME's selected provider, releasing the old hold before pre-checking the new one.
   * @param providerId - visible provider id.
   * @param persist - write the choice into the IME's own settings.
   */
  async select(providerId: string, persist = true): Promise<void> {
    const target = this.visible.byId.get(providerId)
    if (target === undefined) throw new Error(`speech-multi IME provider is not visible on this host: ${providerId}`)
    const previousId = this.descriptor?.id
    const gpu = target.descriptor.device === 'gpu' && target.descriptor.requiredBytes !== undefined
      && target.device?.vramBytes !== undefined && target.device.vramBytes > 0
      ? { requiredBytes: target.descriptor.requiredBytes, capacityBytes: target.device.vramBytes }
      : undefined
    const result = await switchSelection({
      dataRoot: this.dataRoot,
      clientId: this.clientId,
      role: 'ime',
      providerId,
      ...gpu === undefined ? {} : { gpu },
      unload: async (id) => {
        await this.unloadProvider(id)
      },
    })
    if (previousId !== undefined && previousId !== providerId) {
      const oldClient = this.clients.get(previousId)
      if (oldClient !== undefined) {
        oldClient.close()
        this.clients.delete(previousId)
      }
      this.livePreparations.delete(previousId)
    }
    this.descriptor = target.descriptor
    this.resolved = target
    this.available = result.ok
    this.availabilityError = result.ok ? undefined : result.error
    this.client = this.clientFor(providerId)
    if (persist) {
      this.settings = { ...this.settings, providerId }
      await this.writeSettings()
    }
    this.emit({
      type: 'providers',
      selected: providerId,
      providers: this.visible.all.map((provider) => ({
        id: provider.descriptor.id,
        name: provider.descriptor.displayName,
        device: provider.descriptor.device,
      })),
    })
    if (!result.ok) this.emit({ type: 'error', code: 'insufficient-vram', message: result.error, expiresMs: 5_000 })
  }

  /** Re-check GPU VRAM availability for the currently selected provider (e.g. after another client frees VRAM). */
  async recheckAvailability(): Promise<boolean> {
    const target = this.resolved
    const gpu = target.descriptor.device === 'gpu' && target.descriptor.requiredBytes !== undefined
      && target.device?.vramBytes !== undefined && target.device.vramBytes > 0
      ? { requiredBytes: target.descriptor.requiredBytes, capacityBytes: target.device.vramBytes }
      : undefined
    const result = await switchSelection({
      dataRoot: this.dataRoot,
      clientId: this.clientId,
      role: 'ime',
      providerId: target.descriptor.id,
      ...gpu === undefined ? {} : { gpu },
      unload: async (id) => {
        await this.unloadProvider(id)
      },
    })
    this.available = result.ok
    this.availabilityError = result.ok ? undefined : result.error
    return this.available
  }

  /** Write current settings to the IME-owned file. */
  async writeSettings(): Promise<void> {
    await writeImeSettings(this.settings, this.environment)
  }

  private hotwordsFor(descriptor: ProviderDescriptor): readonly string[] | undefined {
    switch (descriptor.kind) {
      case 'onnx':
        return this.settings.hotwordsEnabled && descriptor.model !== undefined
          && this.settings.hotwordsModels.includes(descriptor.model.family)
          ? mergeHotwords(this.settings.hotwords)
          : []
      case 'gpu':
        return this.settings.hotwordsEnabled ? mergeHotwords(this.settings.hotwords) : []
      case 'mimo':
      case 'xasr':
        return undefined
    }
  }

  /**
   * Handle one trigger event.
   * @param event - press/release/cancel/confirm from a trigger source.
   */
  async handleTrigger(event: TriggerEvent): Promise<void> {
    if (this.stopped) return
    switch (event.action) {
      case 'press':
        if (this.state === 'preview') return
        if (this.state === 'idle') {
          if (this.startingUtterance) return
          this.startingUtterance = true
          this.pendingRelease = false
          const source: TriggerSourceKind = event.source === 'floating-mic'
            ? 'floating-mic'
            : this.settings.triggerMode === 'hold'
              ? 'hold-key'
              : 'toggle-key'
          try {
            await this.startUtterance(source)
          } finally {
            this.startingUtterance = false
            const finish = this.pendingRelease
              && this.settings.triggerMode === 'hold'
              && (this.state as SessionState) === 'recording'
            this.pendingRelease = false
            if (finish) await this.finishUtterance()
          }
        } else if (this.state === 'recording' && this.settings.triggerMode === 'toggle') {
          await this.finishUtterance()
        }
        return
      case 'release':
        if (this.settings.triggerMode !== 'hold') return
        if (this.state === 'recording') await this.finishUtterance()
        else if (this.startingUtterance) this.pendingRelease = true
        return
      case 'cancel':
        await this.cancelUtterance()
        return
      case 'confirm':
        if (this.state === 'preview' && this.pendingText !== undefined) {
          const text = this.pendingText
          this.pendingText = undefined
          this.state = 'idle'
          this.emit({ type: 'commit', text })
          this.emit({ type: 'state', state: 'idle' })
        }
    }
  }

  /**
   * Begin a remote-microphone utterance. The remote's own state machine owns
   * the audio; this session only mirrors its recording/transcribing states so
   * the addon and the existing engine path stay unchanged.
   * @param id - the remote episode id.
   * @returns false when the session is busy with another utterance.
   */
  startRemoteUtterance(id: number): boolean {
    if (this.stopped) return false
    if (this.state !== 'idle') return false
    this.remoteEpisodeId = id
    this.state = 'recording'
    this.emit({ type: 'state', state: 'recording', triggerSource: 'remote' })
    return true
  }

  /**
   * Finish one remote utterance and transcribe its WAV through the current provider.
   * @param id - the remote episode id.
   * @param audio - the finished WAV bytes.
   */
  async finishRemoteUtterance(id: number, audio: Uint8Array): Promise<void> {
    if (this.stopped || this.remoteEpisodeId !== id || this.state !== 'recording') return
    this.remoteEpisodeId = undefined
    this.state = 'transcribing'
    this.emit({ type: 'state', state: 'transcribing' })
    await this.transcribeAudio(audio)
  }

  /** End a remote utterance that produced no usable audio. */
  cancelRemoteUtterance(id: number): void {
    if (this.remoteEpisodeId !== id) return
    this.remoteEpisodeId = undefined
    if (this.state === 'recording') {
      this.state = 'idle'
      this.emit({ type: 'state', state: 'idle' })
    }
  }

  /** End any active remote capture without touching a local recording. */
  cancelRemoteCapture(): void {
    if (this.remoteEpisodeId === undefined) return
    this.remoteEpisodeId = undefined
    if (this.state === 'recording') {
      this.state = 'idle'
      this.emit({ type: 'state', state: 'idle' })
    }
  }

  /** Toggle the local, system-microphone dictation path (used by floating mic or remote function key). */
  async toggleLocalDictation(source: TriggerSourceKind = 'floating-mic'): Promise<void> {
    if (this.stopped) return
    if (this.state === 'idle') {
      if (this.startingUtterance) return
      this.startingUtterance = true
      try {
        await this.startUtterance(source)
      } finally {
        this.startingUtterance = false
      }
    } else if (this.state === 'recording' && this.recording !== undefined) {
      await this.finishUtterance()
    }
  }

  /** Cancel the current local or remote utterance. */
  async cancel(): Promise<void> {
    await this.cancelUtterance()
  }

  /** Confirm the previewed transcript. */
  async confirm(): Promise<void> {
    await this.handleTrigger({ source: 'remote-function', action: 'confirm' })
  }

  /** Surface a remote-action failure through the same channel as dictation errors. */
  reportError(message: string, code?: string): void {
    this.emit({ type: 'error', message, expiresMs: 5_000, ...(code === undefined ? {} : { code }) })
  }

  private async startUtterance(triggerSource: TriggerSourceKind = 'hold-key'): Promise<void> {
    if (!this.available) {
      await this.recheckAvailability().catch(() => false)
    }
    if (!this.available) {
      this.emit({
        type: 'error',
        code: 'insufficient-vram',
        message: this.availabilityError ?? 'speech-multi selected provider is unavailable',
        expiresMs: 5_000,
      })
      return
    }
    let status: Awaited<ReturnType<EngineClient['status']>>
    try {
      status = await this.client.status()
    } catch (error) {
      this.emit({ type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      return
    }
    const phase = typeof status.preparation === 'object' && status.preparation !== null
      ? (status.preparation as { phase?: unknown }).phase
      : undefined
    if (phase !== 'ready' && phase !== 'standby' && phase !== 'waking') {
      this.emit({
        type: 'error',
        code: 'not-prepared',
        message: `speech-multi provider ${this.descriptor.id} is not prepared (${String(phase ?? 'unknown')}); prepare it first`,
        expiresMs: 5_000,
      })
      return
    }
    try {
      this.recording = await startRecording({
        device: this.settings.microphone ?? undefined,
        tool: this.environment.DSH_SPEECH_IME_RECORDER,
        environment: this.environment,
      })
    } catch (error) {
      this.emit({ type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      return
    }
    this.state = 'recording'
    this.emit({ type: 'state', state: 'recording', triggerSource })
    if (this.settings.vadAutoStop) this.startSilenceWatcher(this.recording.path)
    const limit = this.settings.maxRecordingSeconds ?? this.visible.maxRecordingSeconds
    if (limit > 0) {
      this.recordingTimer = setTimeout(() => {
        this.recordingTimer = undefined
        void this.finishUtterance()
      }, limit * 1_000)
      this.recordingTimer.unref?.()
    }
  }

  private async finishUtterance(): Promise<void> {
    if (this.state !== 'recording' || this.recording === undefined) return
    if (this.recordingTimer !== undefined) {
      clearTimeout(this.recordingTimer)
      this.recordingTimer = undefined
    }
    if (this.autoStopTimer !== undefined) {
      clearInterval(this.autoStopTimer)
      this.autoStopTimer = undefined
    }
    const recording = this.recording
    this.recording = undefined
    this.state = 'transcribing'
    this.emit({ type: 'state', state: 'transcribing' })
    let audio: Uint8Array
    try {
      audio = await recording.stop()
    } catch (error) {
      this.state = 'idle'
      this.emit({ type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      this.emit({ type: 'state', state: 'idle', preserveError: true })
      return
    }
    if (this.stopped) return
    await this.transcribeAudio(audio)
  }

  private async transcribeAudio(audio: Uint8Array): Promise<void> {
    this.transcribeAbort = new AbortController()
    try {
      const hotwords = this.hotwordsFor(this.descriptor)
      const result = await this.client.transcribe({
        audio,
        language: this.settings.language,
        ...hotwords === undefined ? {} : { hotwords },
      }, this.transcribeAbort.signal)
      this.transcribeAbort = undefined
      if (this.stopped) return
      if (result.text.trim().length === 0) {
        this.state = 'idle'
        this.emit({ type: 'error', code: 'empty-transcript', message: '未识别到有效语音', expiresMs: 5_000 })
        this.emit({ type: 'state', state: 'idle', preserveError: true })
        return
      }
      if (this.settings.autoCommit) {
        this.state = 'idle'
        this.emit({ type: 'commit', text: result.text })
        this.emit({ type: 'state', state: 'idle' })
      } else {
        this.pendingText = result.text
        this.state = 'preview'
        this.emit({ type: 'state', state: 'preview', previewText: result.text })
        this.emit({ type: 'preview', text: result.text })
      }
    } catch (error) {
      this.transcribeAbort = undefined
      if (this.stopped) return
      this.state = 'idle'
      this.emit({ type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      this.emit({ type: 'state', state: 'idle', preserveError: true })
    }
  }

  private async cancelUtterance(): Promise<void> {
    if (this.recordingTimer !== undefined) {
      clearTimeout(this.recordingTimer)
      this.recordingTimer = undefined
    }
    if (this.autoStopTimer !== undefined) {
      clearInterval(this.autoStopTimer)
      this.autoStopTimer = undefined
    }
    if (this.recording !== undefined) {
      const recording = this.recording
      this.recording = undefined
      await recording.cancel().catch(() => undefined)
    }
    this.remoteEpisodeId = undefined
    if (this.transcribeAbort !== undefined) {
      this.transcribeAbort.abort(new Error('speech-multi IME cancelled'))
      this.transcribeAbort = undefined
    }
    this.pendingText = undefined
    this.state = 'idle'
    this.emit({ type: 'state', state: 'idle' })
  }

  /** Poll the growing WAV for a speech-then-silence tail and ask for the normal stop path. */
  private startSilenceWatcher(path: string): void {
    const detector = new SilenceAutoStop()
    this.autoStopOffset = 44
    this.autoStopTimer = setInterval(() => {
      void (async () => {
        let handle
        try {
          handle = await open(path, 'r')
          const info = await handle.stat()
          if (info.size <= this.autoStopOffset) return
          const buffer = Buffer.alloc(Math.min(4_096, info.size - this.autoStopOffset))
          const { bytesRead } = await handle.read(buffer, 0, buffer.length, this.autoStopOffset)
          this.autoStopOffset += bytesRead
          if (bytesRead > 0 && detector.push(buffer.subarray(0, bytesRead))) {
            if (this.autoStopTimer !== undefined) {
              clearInterval(this.autoStopTimer)
              this.autoStopTimer = undefined
            }
            await this.finishUtterance()
          }
        } catch {
          // The file may not exist yet for a few milliseconds; the next poll retries.
        } finally {
          await handle?.close().catch(() => undefined)
        }
      })()
    }, 200)
    this.autoStopTimer.unref?.()
  }

  /**
   * Start preparing the selected provider; progress arrives as prepare events.
   * @returns after the backend accepted the preparation request.
   */
  async prepare(providerId?: string): Promise<void> {
    if (providerId !== undefined && providerId !== this.descriptor.id) await this.select(providerId)
    if (!this.available) {
      await this.recheckAvailability().catch(() => false)
    }
    this.emit({ type: 'state', state: 'preparing', providerName: this.descriptor.displayName })
    try {
      await this.client.prepare()
    } catch (error) {
      this.emit({ type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      this.emit({ type: 'state', state: 'idle', preserveError: true })
    }
  }

  /** Cancel an active model preparation on the selected provider backend. */
  async cancelPrepare(): Promise<void> {
    try {
      await this.client.cancel()
    } catch (error) {
      this.emit({ type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      return
    }
    if (this.state === 'idle') this.emit({ type: 'state', state: 'idle' })
  }

  /** Persist a new floating microphone position (or null to restore the default bottom-right anchor). */
  async setFloatingMicPosition(position: FloatingMicPosition | null): Promise<void> {
    this.settings = { ...this.settings, floatingMicPosition: position }
    await this.writeSettings()
    this.emit({
      type: 'settings',
      settings: {
        hotkey: this.settings.hotkey,
        triggerMode: this.settings.triggerMode,
        autoCommit: this.settings.autoCommit,
        language: this.settings.language,
        floatingMicSize: this.settings.floatingMicSize,
        hudEnabled: this.settings.hudEnabled,
        floatingMicPosition: this.settings.floatingMicPosition,
      },
    })
  }

  /** Inspect preparation status across all visible providers for the unified settings page. */
  async providerStatuses(): Promise<readonly ImeProviderStatus[]> {
    const shared = await readSharedConfig(this.dataRoot)
    const config = withSuppliedRuntime(sharedToConfig(shared), this.environment)
    return await Promise.all(this.visible.all.map(async (resolved): Promise<ImeProviderStatus> => {
      const live = this.livePreparations.get(resolved.descriptor.id)
      const preparation = live ?? await inspectProviderLocal(resolved.descriptor, config, resolved)
      return {
        id: resolved.descriptor.id,
        name: resolved.descriptor.displayName,
        device: resolved.descriptor.device,
        runtime: resolved.descriptor.runtime,
        expectedMemoryBytes: resolved.descriptor.expectedMemoryBytes,
        requiredBytes: resolved.descriptor.requiredBytes,
        recommendedDiskBytes: resolved.descriptor.recommendedDiskBytes,
        preparation,
      }
    }))
  }

  /**
   * Re-read the IME settings file after the settings page changed it, select a newly chosen
   * provider, and publish the effective settings to connected frontends.
   */
  async reloadSettings(): Promise<void> {
    const incoming = await readImeSettings(this.environment)
    this.settings = incoming
    const wanted = incoming.providerId !== null && this.visible.byId.has(incoming.providerId)
      ? incoming.providerId
      : this.visible.defaultImeProviderId
    if (wanted === undefined) {
      this.emit({ type: 'error', message: 'speech-multi IME found no visible CPU provider to select', expiresMs: 5_000 })
    } else if (wanted !== this.descriptor.id) {
      try {
        await this.select(wanted, false)
      } catch (error) {
        this.emit({ type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      }
    }
    this.emit({
      type: 'settings',
      settings: {
        hotkey: incoming.hotkey,
        triggerMode: incoming.triggerMode,
        autoCommit: incoming.autoCommit,
        language: incoming.language,
        floatingMicSize: incoming.floatingMicSize,
        hudEnabled: incoming.hudEnabled,
        floatingMicPosition: incoming.floatingMicPosition,
      },
    })
  }

  /**
   * Authoritative status from the selected provider's backend (starts it if needed).
   * @returns status and availability facts.
   */
  async status(): Promise<unknown> {
    const status = await this.client.status()
    const local = await inspectProviderLocal(this.descriptor, sharedToConfig(await readSharedConfig(this.dataRoot)), this.resolved)
    return {
      providerId: this.descriptor.id,
      selected: this.descriptor.id,
      available: this.available,
      availabilityError: this.availabilityError,
      state: this.state,
      preparation: status.preparation,
      localPreparation: local,
      settings: this.settings,
      dataRoot: this.dataRoot,
    }
  }

  /** Local (disk-only) status without starting a backend. */
  async localStatus(): Promise<unknown> {
    const local = await inspectProviderLocal(this.descriptor, sharedToConfig(await readSharedConfig(this.dataRoot)), this.resolved)
    return {
      providerId: this.descriptor.id,
      available: this.available,
      availabilityError: this.availabilityError,
      preparation: local,
      settings: this.settings,
      dataRoot: this.dataRoot,
    }
  }

  /** Trigger hub convenience: subscribe a trigger hub to this session. */
  attach(hub: TriggerHub): () => void {
    return hub.subscribe((event) => {
      void this.handleTrigger(event)
    })
  }

  /** Release triggers, recording, transcription and the IME's selection hold. */
  async dispose(): Promise<void> {
    if (this.stopped) return
    this.stopped = true
    await this.cancelUtterance().catch(() => undefined)
    await releaseClientSelection(this.dataRoot, this.clientId, async (id) => {
      await this.unloadProvider(id)
    }).catch(() => undefined)
    for (const client of this.clients.values()) client.close()
    this.clients.clear()
  }
}
