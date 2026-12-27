/**
 * Client for one provider backend.
 *
 * The client never starts a worker or a model server itself. It connects to the provider's local
 * socket, starting the native `dsh-speech-engine serve` backend only when no live instance owns
 * the run lock, and speaks the JSON protocol. Closing a client never stops the backend: another
 * plugin, the IME or an idle period decides when the provider may release its resources.
 */
import { spawn, type ChildProcess, type SpawnOptions } from 'node:child_process'
import { connect as connectSocket, type Socket } from 'node:net'
import { mkdir, open, readFile } from 'node:fs/promises'
import { hostname } from 'node:os'
import { resolveEngineBinary } from './binary.ts'
import {
  decodeMessages,
  encodeMessage,
  engineEndpoint,
  ENGINE_PROTOCOL_VERSION,
  type EngineClientRole,
  type EngineEndpoint,
  type EngineEvent,
  type EngineRequest,
  type EngineRequestPayload,
  type EngineResponse,
  type HelloResult,
  type StatusResult,
  type TranscribeResult,
} from './protocol.ts'

/** Error raised by a backend or by the client's transport. */
export class EngineClientError extends Error {
  constructor(message: string, readonly code?: string | undefined) {
    super(message)
    this.name = 'EngineClientError'
  }
}

/** Options for one provider client. */
export interface EngineClientOptions {
  readonly dataRoot: string
  readonly providerId: string
  readonly role?: EngineClientRole | undefined
  readonly clientId?: string | undefined
  /** Engine binary override; defaults to the bundled native binary. */
  readonly binaryPath?: string | undefined
  /** Extra environment for the spawned backend. */
  readonly env?: Readonly<Record<string, string | undefined>> | undefined
  /** How long to wait for a backend to accept connections. */
  readonly startTimeoutMs?: number | undefined
  readonly platform?: NodeJS.Platform | undefined
}

interface Pending {
  resolve(value: unknown): void
  reject(error: Error): void
}

interface Connection {
  readonly socket: Socket
  buffer: string
  pending: Map<number, Pending>
  authenticated: boolean
  closed: boolean
}

interface LockRecord {
  readonly pid: number
  readonly host?: string | undefined
  readonly token: string
  readonly address: string
}

const MAX_LOG_TAIL_BYTES = 16 * 1024

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/**
 * Spawn options for the shared backend process. The backend must outlive the DSH client that
 * started it, so detach it from this process tree, ignore its stdio and hide the Windows console.
 */
export function buildBackendSpawnOptions(env?: Readonly<Record<string, string | undefined>>): SpawnOptions {
  return {
    detached: true,
    stdio: 'ignore',
    windowsHide: true,
    env: { ...process.env, ...env },
  }
}

const CONNECT_TIMEOUT_MS = 1_500
const CONNECT_MAX_ATTEMPTS = 4
const CONNECT_RETRY_DELAY_MS = 50

function connectOnce(address: string, timeoutMs: number): Promise<Socket> {
  return new Promise<Socket>((resolve, reject) => {
    const candidate = connectSocket(address)
    const timer = setTimeout(() => {
      candidate.destroy()
      reject(new Error('connect timeout'))
    }, timeoutMs)
    candidate.once('connect', () => {
      clearTimeout(timer)
      resolve(candidate)
    })
    candidate.once('error', (error) => {
      clearTimeout(timer)
      reject(error)
    })
  })
}

/** Connect to a backend endpoint, retrying transient Windows named-pipe busy errors. */
async function connectEndpoint(address: string): Promise<Socket> {
  for (let attempt = 1; ; attempt += 1) {
    try {
      return await connectOnce(address, CONNECT_TIMEOUT_MS)
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      // Windows named pipes report EBUSY/EAGAIN briefly while the owner finishes setup or
      // another client is mid-handshake; retry a few times before treating the endpoint dead.
      if (attempt >= CONNECT_MAX_ATTEMPTS || (code !== 'EBUSY' && code !== 'EAGAIN')) throw error
      await sleep(CONNECT_RETRY_DELAY_MS)
    }
  }
}

/** Read the run lock written by the backend; malformed or missing files mean no owner. */
async function readLock(path: string): Promise<LockRecord | undefined> {
  let text: string
  try {
    text = await readFile(path, 'utf8')
  } catch {
    return undefined
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  } catch {
    return undefined
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return undefined
  const record = parsed as Record<string, unknown>
  if (typeof record.pid !== 'number' || !Number.isInteger(record.pid) || record.pid <= 0) return undefined
  if (typeof record.token !== 'string' || record.token.length === 0) return undefined
  if (typeof record.address !== 'string' || record.address.length === 0) return undefined
  return {
    pid: record.pid,
    host: typeof record.host === 'string' ? record.host : undefined,
    token: record.token,
    address: record.address,
  }
}

function normalizeHost(host: string): string {
  const trimmed = host.trim().toLowerCase().replace(/\.+$/u, '')
  return trimmed.endsWith('.local') ? trimmed.slice(0, -'.local'.length) : trimmed
}

function lockOwnerAlive(lock: LockRecord): boolean {
  if (lock.host !== undefined && normalizeHost(lock.host) !== normalizeHost(hostname())) return false
  try {
    process.kill(lock.pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM'
  }
}

/** Last bytes of the backend log, used to explain a startup timeout. */
async function logTail(path: string): Promise<string> {
  let handle
  try {
    handle = await open(path, 'r')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ENOENT') return ''
    return ''
  }
  try {
    const info = await handle.stat()
    const length = Math.min(info.size, MAX_LOG_TAIL_BYTES)
    const buffer = Buffer.alloc(length)
    await handle.read(buffer, 0, length, info.size - length)
    return buffer.toString('utf8')
  } finally {
    await handle.close()
  }
}

/** One client connection to a provider backend. */
export class EngineClient {
  private readonly endpoint: EngineEndpoint
  private connection: Connection | undefined
  private connecting: Promise<void> | undefined
  private closed = false
  private nextId = 1
  private readonly listeners = new Set<(event: EngineEvent) => void>()
  private lastEvent: EngineEvent | undefined
  private readonly binary: string
  private readonly env: Readonly<Record<string, string | undefined>> | undefined
  private readonly role: EngineClientRole
  private readonly clientId: string

  constructor(private readonly options: EngineClientOptions) {
    this.endpoint = engineEndpoint(options.dataRoot, options.providerId, options.platform)
    this.env = options.env
    this.binary = options.binaryPath ?? resolveEngineBinary({
      env: { ...process.env, ...options.env },
      platform: options.platform,
    })
    this.role = options.role ?? 'plugin'
    this.clientId = options.clientId ?? `${this.role}:${process.pid}:${Math.random().toString(36).slice(2, 10)}`
  }

  /** Provider id this client talks to. */
  get providerId(): string {
    return this.options.providerId
  }

  /** Register a state event listener. A recent event is replayed immediately. */
  onEvent(listener: (event: EngineEvent) => void): () => void {
    this.listeners.add(listener)
    if (this.lastEvent !== undefined) listener(this.lastEvent)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /**
   * Ensure a live, authenticated connection, starting a backend if necessary.
   * @returns after the hello and subscription handshake succeeded.
   */
  async connect(): Promise<void> {
    if (this.closed) throw new EngineClientError('speech-multi client is closed')
    if (this.connection !== undefined && !this.connection.closed && this.connection.authenticated) return
    if (this.connecting !== undefined) {
      await this.connecting
      if (this.closed) throw new EngineClientError('speech-multi client is closed')
      if (this.connection === undefined || this.connection.closed || !this.connection.authenticated) {
        throw new EngineClientError('speech-multi backend connection is unavailable')
      }
      return
    }
    this.connecting = this.open().finally(() => {
      this.connecting = undefined
    })
    await this.connecting
    if (this.closed) throw new EngineClientError('speech-multi client is closed')
  }

  private async open(): Promise<void> {
    await mkdir(this.endpoint.runDirectory, { recursive: true })
    if (await this.connectExisting()) return
    if (this.closed) throw new EngineClientError('speech-multi client is closed')
    const timeout = this.options.startTimeoutMs ?? 20_000
    const deadline = Date.now() + timeout
    let child: ChildProcess | undefined
    let spawnFailed = false
    let exitHandled = false
    let spawnBackoff = 250
    let nextSpawnAt = 0
    const spawnBackend = (): void => {
      spawnFailed = false
      exitHandled = false
      const backend = spawn(this.binary, ['serve', '--data-root', this.options.dataRoot, '--provider', this.options.providerId], buildBackendSpawnOptions(this.env))
      backend.once('error', () => {
        spawnFailed = true
      })
      backend.unref()
      child = backend
    }
    for (;;) {
      if (this.closed) throw new EngineClientError('speech-multi client is closed')
      if (await this.connectExisting()) return
      if (this.closed) throw new EngineClientError('speech-multi client is closed')
      const now = Date.now()
      const exited = child === undefined || spawnFailed || child.exitCode !== null || child.signalCode !== null
      // A freshly spawned backend that exits cleanly lost the OS lock race to a live owner and
      // wrote its diagnostics to the log. Try to join that owner at once, then back off instead of
      // respawning every tick while the owner's socket is not reachable yet.
      if (child !== undefined && !exitHandled && exited) {
        exitHandled = true
        if (!spawnFailed && child.exitCode === 0 && await this.connectExisting()) return
        spawnBackoff = Math.min(spawnBackoff * 2, 1_000)
        nextSpawnAt = now + spawnBackoff
      }
      if (exited && now >= nextSpawnAt) {
        const lock = await readLock(this.endpoint.lockPath)
        const liveOwner = lock !== undefined && lockOwnerAlive(lock)
        if (!liveOwner) {
          spawnBackend()
          nextSpawnAt = Date.now() + spawnBackoff
        }
      }
      if (Date.now() >= deadline) {
        const tail = await logTail(this.endpoint.logPath)
        throw new EngineClientError(`speech-multi could not start backend for ${this.options.providerId}: ${tail.trim().split('\n').slice(-4).join(' | ') || 'no readiness output'}`)
      }
      await sleep(50)
    }
  }

  private async connectExisting(): Promise<boolean> {
    if (this.closed) return false
    const lock = await readLock(this.endpoint.lockPath)
    if (lock === undefined) return false
    // Host names drift across macOS mDNS `.local` suffixes and case changes, so try the
    // advertised endpoint whenever a lock record exists: the token handshake and local
    // socket/pipe permissions protect the connection. Only a failed connect marks it stale.
    let socket: Socket
    try {
      socket = await connectEndpoint(lock.address)
    } catch {
      return false
    }
    try {
      await this.establish(socket, lock.token)
      if (this.closed) {
        socket.destroy()
        return false
      }
      return true
    } catch (error) {
      socket.destroy()
      // A protocol or authentication mismatch is a real failure, not a missing backend.
      if (error instanceof EngineClientError && (error.code === 'protocol-mismatch' || error.code === 'unauthorized')) throw error
      return false
    }
  }

  private async establish(socket: Socket, token: string): Promise<void> {
    const connection: Connection = {
      socket,
      buffer: '',
      pending: new Map(),
      authenticated: false,
      closed: false,
    }
    socket.setEncoding('utf8')
    socket.on('data', (chunk: string) => {
      connection.buffer += chunk
      let decoded: { messages: unknown[]; rest: string }
      try {
        decoded = decodeMessages<unknown>(connection.buffer)
      } catch {
        this.drop(connection, new EngineClientError('speech-multi backend sent invalid JSON'))
        return
      }
      connection.buffer = decoded.rest
      for (const message of decoded.messages) {
        if (typeof message !== 'object' || message === null) continue
        const record = message as { type?: unknown; id?: unknown }
        if (record.type === 'response' && typeof record.id === 'number') {
          const response = message as EngineResponse
          const pending = connection.pending.get(response.id)
          if (pending === undefined) continue
          connection.pending.delete(response.id)
          if (response.ok) pending.resolve(response.result)
          else pending.reject(new EngineClientError(response.error.message, response.error.code))
        } else if (record.type === 'event') {
          const event = message as EngineEvent
          this.lastEvent = event
          for (const listener of this.listeners) listener(event)
        }
      }
    })
    const close = (): void => {
      this.drop(connection, new EngineClientError('speech-multi backend connection closed'))
    }
    socket.on('close', close)
    socket.on('error', close)
    this.connection = connection
    try {
      await this.requestOn<HelloResult>(connection, {
        type: 'hello',
        token,
        protocol: ENGINE_PROTOCOL_VERSION,
        clientId: this.clientId,
        role: this.role,
      })
      connection.authenticated = true
      await this.requestOn(connection, { type: 'subscribe' })
    } catch (error) {
      this.drop(connection, error instanceof Error ? error : new EngineClientError(errorMessage(error)))
      throw error
    }
  }

  private drop(connection: Connection, error: Error): void {
    if (connection.closed) return
    connection.closed = true
    for (const pending of connection.pending.values()) pending.reject(error)
    connection.pending.clear()
    if (this.connection === connection) this.connection = undefined
    connection.socket.destroy()
  }

  private requestOn<T>(connection: Connection, request: EngineRequestPayload | {
    readonly type: 'hello'
    readonly token: string
    readonly protocol: number
    readonly clientId?: string | undefined
    readonly role?: EngineClientRole | undefined
  }, signal?: AbortSignal): Promise<T> {
    if (connection.closed) return Promise.reject(new EngineClientError('speech-multi backend connection is closed'))
    if (signal?.aborted === true) return Promise.reject(new EngineClientError('speech-multi request cancelled'))
    const id = this.nextId
    this.nextId += 1
    const message: EngineRequest = { ...request, id } as EngineRequest
    return new Promise<T>((resolve, reject) => {
      const onAbort = (): void => {
        this.drop(connection, new EngineClientError('speech-multi request cancelled'))
      }
      if (signal !== undefined) signal.addEventListener('abort', onAbort, { once: true })
      const cleanup = (): void => {
        signal?.removeEventListener('abort', onAbort)
      }
      connection.pending.set(id, {
        resolve: (value: unknown) => {
          cleanup()
          resolve(value as T)
        },
        reject: (error: Error) => {
          cleanup()
          reject(error)
        },
      })
      connection.socket.write(encodeMessage(message))
    })
  }

  private async request<T>(payload: EngineRequestPayload, signal?: AbortSignal): Promise<T> {
    if (this.closed) throw new EngineClientError('speech-multi client is closed')
    await this.connect()
    const connection = this.connection
    if (connection === undefined) throw new EngineClientError('speech-multi backend connection is unavailable')
    return await this.requestOn<T>(connection, payload, signal)
  }

  async status(): Promise<StatusResult> {
    return await this.request<StatusResult>({ type: 'status' })
  }

  async prepare(): Promise<void> {
    await this.request({ type: 'prepare' })
  }

  async cancel(): Promise<void> {
    await this.request({ type: 'cancel' })
  }

  async transcribe(input: { readonly audio: Uint8Array; readonly language: string; readonly hotwords?: readonly string[] | undefined },
    signal?: AbortSignal): Promise<TranscribeResult> {
    return await this.request<TranscribeResult>({
      type: 'transcribe',
      audio: Buffer.from(input.audio).toString('base64'),
      language: input.language,
      ...input.hotwords === undefined ? {} : { hotwords: [...input.hotwords] },
    }, signal)
  }

  /**
   * Ask an already-running backend to release its resident model via a short connection.
   * Never starts a backend: an absent one has nothing to unload.
   */
  async unloadExisting(): Promise<boolean> {
    if (this.closed) return false
    const hadConnection = this.connection !== undefined && !this.connection.closed
    let connection = this.connection
    if (!hadConnection) {
      if (!(await this.connectExisting())) return false
      connection = this.connection
    }
    if (connection === undefined || connection.closed) return false
    try {
      await this.requestOn(connection, { type: 'unload' })
      return true
    } finally {
      if (!hadConnection) this.disconnect()
    }
  }

  /**
   * Drop the active socket without permanently closing this client.
   * Allows an unused provider backend to observe zero connected clients and idle-exit, while
   * keeping this client able to reconnect automatically if the user selects it again later.
   */
  disconnect(): void {
    const connection = this.connection
    if (connection === undefined) return
    this.connection = undefined
    connection.closed = true
    for (const pending of connection.pending.values()) pending.reject(new EngineClientError('speech-multi client disconnected'))
    connection.pending.clear()
    connection.socket.destroy()
  }

  /** Ask the backend to shut down; used by tests and maintenance, not by normal client unload. */
  async shutdown(): Promise<void> {
    if (this.closed) return
    let connection = this.connection
    if (connection === undefined || connection.closed) {
      if (!(await this.connectExisting())) return
      connection = this.connection
    }
    if (connection === undefined || connection.closed) {
      this.close()
      return
    }
    await this.requestOn(connection, { type: 'shutdown' })
    this.close()
  }

  /** Close the local connection only; the backend keeps serving other clients. */
  close(): void {
    this.closed = true
    const connection = this.connection
    if (connection === undefined) return
    this.connection = undefined
    connection.closed = true
    for (const pending of connection.pending.values()) pending.reject(new EngineClientError('speech-multi client closed'))
    connection.pending.clear()
    connection.socket.destroy()
  }
}
