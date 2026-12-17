/**
 * Trigger sources for the IME.
 *
 * A source emits `press`, `release`, `cancel` or `confirm`. The keyboard hotkey is the first
 * source. A remote control can later be another source (a device reader or a helper process)
 * without touching the recording, transcription or commit logic; only that source owns its
 * device. This module deliberately contains no device implementation.
 */

/** Actions a trigger source may emit. */
export type TriggerAction = 'press' | 'release' | 'cancel' | 'confirm'

/** One trigger event. */
export interface TriggerEvent {
  /** Source id, e.g. `keyboard` or a future `remote:<device>`. */
  readonly source: string
  readonly action: TriggerAction
}

/** A source that translates some input device into trigger events. */
export interface TriggerSource {
  readonly id: string
  /** Begin emitting; returns a disposer that releases the device. */
  start(emit: (event: TriggerEvent) => void): () => void
}

/** Routes events from all trigger sources to one consumer. */
export class TriggerHub {
  private readonly listeners = new Set<(event: TriggerEvent) => void>()
  private readonly disposers = new Map<string, () => void>()

  /**
   * Register a source and start it.
   * @param source - source to start.
   */
  add(source: TriggerSource): () => void {
    const dispose = source.start((event) => {
      this.emit(event)
    })
    this.disposers.set(source.id, dispose)
    return () => {
      dispose()
      this.disposers.delete(source.id)
    }
  }

  /** Route an event received out of band (for example over the addon socket). */
  emit(event: TriggerEvent): void {
    for (const listener of this.listeners) listener(event)
  }

  /** @param listener - event consumer. @returns its disposer. */
  subscribe(listener: (event: TriggerEvent) => void): () => void {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /** Release every source. */
  dispose(): void {
    for (const [id, dispose] of this.disposers) {
      dispose()
      this.disposers.delete(id)
    }
    this.listeners.clear()
  }
}

/**
 * A source fed by the fcitx5 addon's socket messages.
 * @param id - source id.
 * @returns a source whose `start` binds an external emitter.
 */
export class IpcTriggerSource implements TriggerSource {
  private emit: ((event: TriggerEvent) => void) | undefined

  constructor(readonly id: string = 'keyboard') {}

  start(emit: (event: TriggerEvent) => void): () => void {
    this.emit = emit
    return () => {
      this.emit = undefined
    }
  }

  /** Feed one action from the addon. */
  feed(action: TriggerAction): void {
    this.emit?.({ source: this.id, action })
  }
}
