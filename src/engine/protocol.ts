/** Wire types for the provider backend's local IPC. */
import { createHash } from 'node:crypto'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

/** Protocol revision; a client refuses a backend that speaks another one. */
export const ENGINE_PROTOCOL_VERSION = 1

/** Maximum Unix domain socket path bytes before falling back to a short temp path (macOS sun_path is 104). */
const MAX_UNIX_SOCKET_BYTES = 96

function unixSocketAddress(runDirectory: string, hash: string): string {
  const preferred = join(runDirectory, `${hash}.sock`)
  if (Buffer.byteLength(preferred) <= MAX_UNIX_SOCKET_BYTES) return preferred
  const uid = typeof process.getuid === 'function' ? String(process.getuid()) : 'user'
  const shortName = `${hash.slice(0, 16)}.sock`
  const fromTmp = join(tmpdir(), `dsh-e-${uid}`, shortName)
  if (Buffer.byteLength(fromTmp) <= MAX_UNIX_SOCKET_BYTES) return fromTmp
  return join('/tmp', `dsh-e-${uid}`, shortName)
}

/** Client role reported in the handshake. */
export type EngineClientRole = 'plugin' | 'ime' | 'test'

/** Derive the socket address and lock/token paths for one provider backend. */
export interface EngineEndpoint {
  readonly dataRoot: string
  readonly providerId: string
  readonly hash: string
  readonly runDirectory: string
  readonly address: string
  readonly lockPath: string
  readonly logPath: string
}

/**
 * Resolve the stable endpoint of one (dataRoot, providerId) backend.
 * @param dataRoot - shared data directory.
 * @param providerId - provider id.
 * @param platform - host platform.
 * @returns socket/pipe address and metadata paths.
 */
export function engineEndpoint(dataRoot: string, providerId: string, platform: NodeJS.Platform = process.platform): EngineEndpoint {
  const hash = createHash('sha256').update(`${dataRoot}\0${providerId}`).digest('hex').slice(0, 24)
  const runDirectory = join(dataRoot, 'run')
  return {
    dataRoot,
    providerId,
    hash,
    runDirectory,
    address: platform === 'win32' ? `\\\\.\\pipe\\dsh-speech-${hash}` : unixSocketAddress(runDirectory, hash),
    lockPath: join(runDirectory, `${hash}.lock`),
    logPath: join(dataRoot, 'logs', `engine-${providerId.replace(/[^A-Za-z0-9._-]/gu, '_')}.log`),
  }
}

/** A request before the client assigns its id. */
export type EngineRequestPayload =
  | { readonly type: 'status' }
  | { readonly type: 'prepare' }
  | { readonly type: 'cancel' }
  | { readonly type: 'abort'; readonly target: number }
  | { readonly type: 'unload' }
  | { readonly type: 'subscribe' }
  | { readonly type: 'shutdown' }
  | { readonly type: 'transcribe'; readonly audio: string; readonly language: string; readonly hotwords?: readonly string[] | undefined }

/** A request after id assignment. */
export type EngineRequest =
  | { readonly type: 'hello'; readonly id: number; readonly token: string; readonly protocol: number; readonly clientId?: string | undefined; readonly role?: EngineClientRole | undefined }
  | (EngineRequestPayload & { readonly id: number })

/** Successful or failed response to one request. */
export type EngineResponse =
  | { readonly type: 'response'; readonly id: number; readonly ok: true; readonly result?: unknown }
  | { readonly type: 'response'; readonly id: number; readonly ok: false; readonly error: { readonly message: string; readonly code?: string | undefined } }

/** Server-pushed event. */
export type EngineEvent = { readonly type: 'event'; readonly event: 'state'; readonly data: unknown }

/** Handshake result. */
export interface HelloResult {
  readonly protocol: number
  readonly providerId: string
  readonly engineVersion: string
  readonly capabilities: readonly string[]
}

/** Result of a transcription request. */
export interface TranscribeResult {
  readonly text: string
  readonly audioSeconds: number
  readonly inferenceSeconds: number
}

/** Result of a status request. */
export interface StatusResult {
  readonly providerId: string
  readonly preparation: unknown
  readonly busy: boolean
  readonly preparing: boolean
}

/** Encode one line-delimited message. */
export function encodeMessage(message: unknown): string {
  return `${JSON.stringify(message)}\n`
}

/**
 * Extract complete newline-delimited messages from a growing buffer.
 * @param buffer - accumulated text.
 * @returns parsed messages and the unconsumed remainder.
 */
export function decodeMessages<T>(buffer: string): { readonly messages: T[]; readonly rest: string } {
  const messages: T[] = []
  let start = 0
  for (;;) {
    const end = buffer.indexOf('\n', start)
    if (end < 0) break
    const line = buffer.slice(start, end).trim()
    start = end + 1
    if (line.length === 0) continue
    messages.push(JSON.parse(line) as T)
  }
  return { messages, rest: buffer.slice(start) }
}
