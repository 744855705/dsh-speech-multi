/**
 * Local socket server that the fcitx5 addon talks to.
 *
 * The addon only records keys and commits text; it sends trigger actions here and receives state,
 * preview/commit and error events. All engine work stays in the IME helper and provider backends.
 */
import { connect, createServer, type Server, type Socket } from 'node:net'
import { chmod, mkdir, unlink } from 'node:fs/promises'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { acquireFileLock, LockHeldError, type FileLock } from '../../src/engine/file-lock.ts'
import { decodeMessages, encodeMessage } from '../../src/engine/protocol.ts'
import { listPrepareLocks } from '../../src/engine/prepare-lock.ts'
import type { ImeSession, ImeSessionEvent } from './session.ts'
import type { TriggerAction } from './triggers.ts'
import { darwinHotkeySpec, linuxHotkeySpec, windowsHotkeySpec } from './hotkey-spec.ts'

/** Whether something is already accepting connections on a socket path. */
async function socketAccepts(path: string): Promise<boolean> {
  return await new Promise<boolean>((resolve) => {
    let settled = false
    let timer: NodeJS.Timeout | undefined
    const socket = connect(path)
    const finish = (value: boolean): void => {
      if (settled) return
      settled = true
      if (timer !== undefined) clearTimeout(timer)
      socket.destroy()
      resolve(value)
    }
    timer = setTimeout(() => finish(false), 300)
    timer.unref?.()
    socket.once('connect', () => finish(true))
    socket.once('error', () => finish(false))
  })
}

/** Default control socket path for this user. */
export function imeServerSocketPath(environment: NodeJS.ProcessEnv = process.env): string {
  const override = environment.DSH_SPEECH_IME_SOCKET?.trim()
  if (override !== undefined && override.length > 0) return override
  if (process.platform === 'win32') return '\\\\.\\pipe\\dsh-speech-ime-control'
  const runtime = environment.XDG_RUNTIME_DIR?.trim()
  const directory = runtime === undefined || runtime.length === 0
    ? join(tmpdir(), `dsh-speech-ime-${typeof process.getuid === 'function' ? process.getuid() : 'user'}`)
    : join(runtime, 'dsh-speech-ime')
  return join(directory, 'control.sock')
}

/** Options for the IME control server. */
export interface ImeServerOptions {
  readonly session: ImeSession
  readonly socketPath?: string | undefined
  readonly onTrigger: (action: TriggerAction) => void
  readonly onShutdown?: (() => void | Promise<void>) | undefined
  readonly environment?: NodeJS.ProcessEnv | undefined
}

/** One IME control server. */
export class ImeServer {
  readonly socketPath: string
  private server: Server | undefined
  private lock: FileLock | undefined
  private ownsSocketPath = false
  private readonly sockets = new Set<Socket>()
  /** Write-only tray/keyboard control connections that must not receive event broadcasts. */
  private readonly silentSockets = new Set<Socket>()
  /** The TSF text-service connection most recently reporting a focused context. */
  private tsfOwner: Socket | undefined

  constructor(private readonly options: ImeServerOptions) {
    this.socketPath = options.socketPath ?? imeServerSocketPath(options.environment)
  }

  /** Start listening and publish session events to connected addons. */
  async listen(): Promise<void> {
    if (process.platform === 'win32') {
      // The control named pipe is a Windows single-instance primitive: the OS rejects a
      // second exclusive listener and removes the pipe when this process exits or reboots.
      // No temp-file lock belongs here; a leftover lock from a previous boot must not gate startup.
      this.server = createServer((socket) => this.accept(socket))
      try {
        await new Promise<void>((resolve, reject) => {
          this.server?.once('error', reject)
          this.server?.listen(this.socketPath, () => {
            this.server?.off('error', reject)
            resolve()
          })
        })
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'EADDRINUSE') {
          throw new Error(`speech-multi IME control server is already running at ${this.socketPath}`)
        }
        throw error
      }
      return
    }
    const directory = this.socketPath.slice(0, Math.max(0, this.socketPath.lastIndexOf('/')))
    if (directory.length > 0) await mkdir(directory, { recursive: true, mode: 0o700 })
    if (process.platform === 'darwin') {
      // The listening socket is the single-instance mechanism here: the OS refuses a
      // second bind while the first listener exists. A path left behind by a dead
      // process is only removed after a connection attempt proves nobody answers.
      for (let attempt = 0; attempt < 2; attempt += 1) {
        const server = createServer((socket) => this.accept(socket))
        try {
          await new Promise<void>((resolve, reject) => {
            server.once('error', reject)
            server.listen(this.socketPath, () => {
              server.off('error', reject)
              resolve()
            })
          })
          this.server = server
          this.ownsSocketPath = true
          await chmod(this.socketPath, 0o600).catch(() => undefined)
          return
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code !== 'EADDRINUSE') throw error
        }
        if (await socketAccepts(this.socketPath)) {
          throw new Error(`speech-multi IME control server is already running at ${this.socketPath}`)
        }
        await unlink(this.socketPath).catch(() => undefined)
      }
      throw new Error(`speech-multi IME control server could not bind ${this.socketPath}`)
    }
    try {
      this.lock = await acquireFileLock(`${this.socketPath}.lock`, {
        purpose: 'dsh-speech-ime-control',
        waitMs: 0,
        stale: 'clear',
      })
    } catch (error) {
      if (error instanceof LockHeldError) throw new Error(`speech-multi IME control server is already running at ${this.socketPath}`)
      throw error
    }
    await unlink(this.socketPath).catch(() => undefined)
    const server = createServer((socket) => this.accept(socket))
    this.server = server
    await new Promise<void>((resolve, reject) => {
      server.once('error', reject)
      server.listen(this.socketPath, () => {
        server.off('error', reject)
        resolve()
      })
    })
    this.ownsSocketPath = true
    await chmod(this.socketPath, 0o600).catch(() => undefined)
  }

  /** Attach one accepted control connection. */
  private accept(socket: Socket): void {
    this.sockets.add(socket)
    socket.setEncoding('utf8')
    let buffer = ''
    socket.on('data', (chunk: string) => {
      buffer += chunk
      let decoded: { messages: unknown[]; rest: string }
      try {
        decoded = decodeMessages<unknown>(buffer)
      } catch {
        socket.destroy()
        return
      }
      buffer = decoded.rest
      for (const message of decoded.messages) void this.handle(socket, message)
    })
    const cleanup = (): void => {
      this.sockets.delete(socket)
      this.silentSockets.delete(socket)
      if (this.tsfOwner === socket) this.tsfOwner = undefined
    }
    socket.on('close', cleanup)
    socket.on('error', cleanup)
  }

  private send(socket: Socket, message: unknown): void {
    if (!socket.destroyed) socket.write(encodeMessage(message))
  }

  /** Send one session event to every connected addon. */
  broadcast(event: ImeSessionEvent): void {
    const message = this.withHotkeySpec(event)
    if (this.tsfOwner === undefined) {
      for (const socket of this.sockets) {
        if (!this.silentSockets.has(socket)) this.send(socket, message)
      }
      return
    }
    for (const socket of this.sockets) {
      if (this.silentSockets.has(socket)) continue
      if (socket === this.tsfOwner) this.send(socket, { ...message, tsfOwner: true })
      else this.send(socket, { ...message, owner: 'tsf' })
    }
  }

  /**
   * Add the parsed hotkey to a settings event so the native frontends do not have
   * to re-implement the chord grammar.
   *
   * The tray's global hook is the only hotkey source. When the TSF text service is
   * active in the focused application it claims the commit via a `tsf-focus` message;
   * the tray then skips SendInput so the text is inserted once, through TSF composition.
   */
  private withHotkeySpec(event: ImeSessionEvent): ImeSessionEvent {
    if (event.type !== 'settings') return event
    const current = this.options.session.currentSettings
    return {
      ...event,
      settings: {
        ...event.settings,
        hudEnabled: event.settings.hudEnabled ?? current.hudEnabled ?? true,
        floatingMicPosition: event.settings.floatingMicPosition !== undefined
          ? event.settings.floatingMicPosition
          : (current.floatingMicPosition ?? null),
        hotkeySpec: windowsHotkeySpec(event.settings.hotkey),
        darwinHotkeySpec: darwinHotkeySpec(event.settings.hotkey),
        linuxHotkeySpec: linuxHotkeySpec(event.settings.hotkey),
      },
    }
  }

  private async handle(socket: Socket, raw: unknown): Promise<void> {
    if (typeof raw !== 'object' || raw === null) return
    const message = raw as Record<string, unknown>
    if (message.type === 'writer') {
      this.silentSockets.add(socket)
      return
    }
    if (message.type === 'hello') {
      const settings = this.options.session.currentSettings
      this.send(socket, {
        type: 'hello',
        protocol: 1,
        providerId: this.options.session.provider.id,
        providerName: this.options.session.provider.displayName ?? this.options.session.provider.id,
        settings: {
          hotkey: settings.hotkey,
          triggerMode: settings.triggerMode,
          autoCommit: settings.autoCommit,
          language: settings.language,
          floatingMicSize: settings.floatingMicSize,
          hudEnabled: settings.hudEnabled ?? true,
          floatingMicPosition: settings.floatingMicPosition ?? null,
          hotkeySpec: windowsHotkeySpec(settings.hotkey),
          darwinHotkeySpec: darwinHotkeySpec(settings.hotkey),
          linuxHotkeySpec: linuxHotkeySpec(settings.hotkey),
        },
        providers: this.options.session.providerOptions,
        state: this.options.session.currentState,
        unavailable: this.options.session.unavailableError,
      })
      return
    }
    if (message.type === 'trigger' && typeof message.action === 'string') {
      const action = message.action
      if (action === 'press' || action === 'release' || action === 'cancel' || action === 'confirm') {
        this.options.onTrigger(action)
      }
      return
    }
    if (message.type === 'toggle-dictation') {
      try {
        if (this.options.session.currentState === 'preview') await this.options.session.confirm()
        else await this.options.session.toggleLocalDictation(message.source === 'remote' ? 'remote' : 'floating-mic')
      } catch (error) {
        this.send(socket, { type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      }
      return
    }
    if (message.type === 'tsf-focus') {
      if (message.focused === true) this.tsfOwner = socket
      else if (this.tsfOwner === socket) this.tsfOwner = undefined
      return
    }
    if (message.type === 'prepare') {
      const providerId = typeof message.providerId === 'string' ? message.providerId : undefined
      void this.options.session.prepare(providerId).catch((error: unknown) => {
        this.send(socket, { type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      })
      return
    }
    if (message.type === 'cancel-prepare') {
      void this.options.session.cancelPrepare?.().catch((error: unknown) => {
        this.send(socket, { type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      })
      return
    }
    if (message.type === 'set-mic-position') {
      const x = message.x
      const y = message.y
      if (typeof x === 'number' && Number.isFinite(x) && typeof y === 'number' && Number.isFinite(y)) {
        try {
          await this.options.session.setFloatingMicPosition?.({ x: Math.round(x), y: Math.round(y) })
        } catch (error) {
          this.send(socket, { type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
        }
      }
      return
    }
    if (message.type === 'reset-mic-position') {
      try {
        await this.options.session.setFloatingMicPosition?.(null)
      } catch (error) {
        this.send(socket, { type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      }
      return
    }
    if (message.type === 'shutdown') {
      this.send(socket, { type: 'shutdown', ok: true })
      void Promise.resolve(this.options.onShutdown?.()).catch(() => undefined)
      return
    }
    if (message.type === 'reload') {
      try {
        await this.options.session.reloadSettings()
      } catch (error) {
        this.send(socket, { type: 'error', message: error instanceof Error ? error.message : String(error), expiresMs: 5_000 })
      }
      return
    }
    if (message.type === 'locks') {
      try {
        const locks = (await listPrepareLocks(this.options.session.root)).map((lock) => ({
          name: lock.name,
          path: lock.path,
          owner: lock.owner === undefined ? undefined : {
            pid: lock.owner.pid,
            host: lock.owner.host,
            startedAt: lock.owner.startedAt,
            purpose: lock.owner.purpose,
          },
          stale: lock.stale,
          purpose: lock.purpose,
        }))
        this.send(socket, { type: 'locks', locks })
      } catch (error) {
        this.send(socket, { type: 'error', message: error instanceof Error ? error.message : String(error) })
      }
    }
  }

  /** Close the listening socket and release the single-instance lock. */
  async close(): Promise<void> {
    for (const socket of this.sockets) socket.destroy()
    this.sockets.clear()
    this.tsfOwner = undefined
    if (this.server !== undefined) {
      await new Promise<void>((resolve) => {
        this.server?.close(() => resolve())
      })
      this.server = undefined
    }
    if (process.platform !== 'win32' && (process.platform !== 'darwin' || this.ownsSocketPath)) {
      await unlink(this.socketPath).catch(() => undefined)
    }
    this.ownsSocketPath = false
    await this.lock?.release()
    this.lock = undefined
  }
}
