/**
 * Local HTTP settings center for the DSH Voice Input Method (IME) and optional remote control.
 *
 * Served strictly on 127.0.0.1. Browsers authenticate via a single-use `?code=` exchange that sets
 * an `HttpOnly; SameSite=Strict` session cookie and redirects to `/` (stripping secrets from the
 * address bar and browser history), while programmatic callers and tests may also pass the
 * `x-dsh-settings-token` header or `?token=` query parameter.
 */
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http'
import { randomBytes, timingSafeEqual } from 'node:crypto'
import { existsSync } from 'node:fs'
import { chmod, readFile, unlink } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { dirname, join } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { HOTWORD_CONFIG_LIMIT } from '../../src/hotwords.ts'
import { clearPrepareLock, listPrepareLocks } from '../../src/engine/prepare-lock.ts'
import { writeJsonState } from '../../src/engine/state-file.ts'
import type { RemoteController } from '../remote/controller.ts'
import { parseChord } from '../remote/actions/chord.ts'
import { profilePath } from '../remote/host/platform/darwin/profile.ts'
import { darwinSystemHotkeyConflict, readDarwinSymbolicHotkeys } from './darwin-hotkey-conflict.ts'
import { platformHotkeySpec } from './hotkey-spec.ts'
import { listAudioInputDevices, type AudioInputDevice } from './recorder.ts'
import {
  FLOATING_MIC_SIZE_MAX,
  FLOATING_MIC_SIZE_MIN,
  imeConfigPath,
  type FloatingMicPosition,
  type ImeSettings,
} from './settings.ts'
import type { ImeProviderStatus } from './session.ts'
import { loadImeUiSpec } from './ui-spec.ts'

export const SETTINGS_WEB_APP = 'dsh-speech-ime-settings'
const MAX_BODY_BYTES = 1_000_000
const SESSION_COOKIE_NAME = 'dsh_settings_session'
const LAUNCH_CODE_TTL_MS = 60_000

/** Runtime record used by the page launcher to find a running server. */
export interface SettingsWebRuntime {
  readonly url: string
  readonly port: number
  readonly token: string
  readonly pid: number
  readonly startedAt: string
}

/** Basic IME settings and engine management hooks exposed by the settings center. */
export interface SettingsWebImeSettings {
  /** Path shown in the page; defaults to the effective IME config path. */
  readonly path?: string | undefined
  /** Shared engine data root, used for preparation lock inspection/clearing. */
  readonly dataRoot?: string | undefined
  read(): Promise<ImeSettings>
  providers(): readonly { readonly id: string; readonly name: string }[]
  /** Persist the merged settings, reload the live helper when one exists, and return the effective value. */
  save(settings: ImeSettings): Promise<ImeSettings>
  /** Detailed provider list including preparation state and memory footprint. */
  readonly providerStatuses?: (() => Promise<readonly ImeProviderStatus[]>) | undefined
  readonly selectedProviderId?: (() => string | undefined) | undefined
  readonly unavailableError?: (() => string | undefined) | undefined
  readonly prepare?: ((providerId?: string) => Promise<void>) | undefined
  readonly cancelPrepare?: (() => Promise<void>) | undefined
  readonly resetMicPosition?: (() => Promise<ImeSettings>) | undefined
  readonly microphones?: (() => Promise<readonly AudioInputDevice[]>) | undefined
  readonly diagnostics?: (() => Promise<unknown>) | undefined
}

function fieldError(field: string, message: string): never {
  throw new Error(`invalid IME setting ${field}: ${message}`)
}

function parseFloatingMicPosition(value: unknown): FloatingMicPosition | null {
  if (value === null) return null
  if (typeof value !== 'object' || Array.isArray(value)) {
    fieldError('floatingMicPosition', 'expected { x, y } or null')
  }
  const record = value as Record<string, unknown>
  if (typeof record.x !== 'number' || !Number.isFinite(record.x)
      || typeof record.y !== 'number' || !Number.isFinite(record.y)) {
    fieldError('floatingMicPosition', 'expected finite x and y numbers')
  }
  return { x: Math.round(record.x), y: Math.round(record.y) }
}

/**
 * Validate a basic IME settings update. The page sends the complete form, but a
 * partial patch is accepted so the CLI and tests can change one field.
 * @param value - untrusted request body.
 * @param current - settings currently stored.
 * @param providers - visible provider ids, when the caller knows them.
 * @param platform - host platform for hotkey validation.
 * @returns a complete validated settings object.
 */
export function normalizeImeSettingsUpdate(
  value: unknown,
  current: ImeSettings,
  providers?: readonly { readonly id: string }[],
  platform: NodeJS.Platform = process.platform,
): ImeSettings {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    fieldError('settings', 'expected an object')
  }
  const record = value as Record<string, unknown>
  let providerId = current.providerId
  if ('providerId' in record) {
    if (record.providerId === null) providerId = null
    else if (typeof record.providerId === 'string') {
      const id = record.providerId.trim()
      providerId = id.length === 0 ? null : id
    } else fieldError('providerId', 'expected a string or null')
    if (providerId !== null && providers !== undefined && !providers.some(provider => provider.id === providerId)) {
      fieldError('providerId', `unknown provider ${providerId}`)
    }
  }
  let language = current.language
  if ('language' in record) {
    if (typeof record.language !== 'string' || record.language.trim().length === 0) fieldError('language', 'expected a non-empty string')
    language = record.language.trim()
  }
  let triggerMode = current.triggerMode
  if ('triggerMode' in record) {
    if (record.triggerMode !== 'hold' && record.triggerMode !== 'toggle') fieldError('triggerMode', 'expected hold or toggle')
    triggerMode = record.triggerMode
  }
  let hotkey = current.hotkey
  if ('hotkey' in record) {
    if (typeof record.hotkey !== 'string') fieldError('hotkey', 'expected a string')
    const trimmed = record.hotkey.trim()
    if (trimmed.length === 0 || trimmed.length > 120) fieldError('hotkey', 'expected 1–120 characters')
    if (parseChord(trimmed) === null) fieldError('hotkey', 'expected a shortcut such as Ctrl+Alt+Space')
    if (platformHotkeySpec(trimmed, platform) === null) {
      fieldError('hotkey', `expected a keyboard shortcut supported on ${platform} such as Ctrl+Alt+Space`)
    }
    hotkey = trimmed
  }
  let autoCommit = current.autoCommit
  if ('autoCommit' in record) {
    if (typeof record.autoCommit !== 'boolean') fieldError('autoCommit', 'expected a boolean')
    autoCommit = record.autoCommit
  }
  let floatingMicSize = current.floatingMicSize
  if ('floatingMicSize' in record) {
    const size = record.floatingMicSize
    if (typeof size !== 'number' || !Number.isFinite(size) || !Number.isInteger(size)
        || size < FLOATING_MIC_SIZE_MIN || size > FLOATING_MIC_SIZE_MAX) {
      fieldError('floatingMicSize', `expected an integer between ${FLOATING_MIC_SIZE_MIN} and ${FLOATING_MIC_SIZE_MAX}`)
    }
    floatingMicSize = size
  }
  let hudEnabled = current.hudEnabled
  if ('hudEnabled' in record) {
    if (typeof record.hudEnabled !== 'boolean') fieldError('hudEnabled', 'expected a boolean')
    hudEnabled = record.hudEnabled
  }
  let floatingMicPosition = current.floatingMicPosition
  if ('floatingMicPosition' in record) {
    floatingMicPosition = parseFloatingMicPosition(record.floatingMicPosition)
  }
  let hotwordsEnabled = current.hotwordsEnabled
  if ('hotwordsEnabled' in record) {
    if (typeof record.hotwordsEnabled !== 'boolean') fieldError('hotwordsEnabled', 'expected a boolean')
    hotwordsEnabled = record.hotwordsEnabled
  }
  let vadAutoStop = current.vadAutoStop
  if ('vadAutoStop' in record) {
    if (typeof record.vadAutoStop !== 'boolean') fieldError('vadAutoStop', 'expected a boolean')
    vadAutoStop = record.vadAutoStop
  }
  const stringList = (field: 'hotwords' | 'hotwordsModels', fallback: readonly string[]): readonly string[] => {
    if (!(field in record)) return fallback
    const raw = record[field]
    if (!Array.isArray(raw)) fieldError(field, 'expected an array of strings')
    const terms = raw.map((item) => {
      if (typeof item !== 'string') fieldError(field, 'expected only strings')
      return item.trim()
    }).filter(term => term.length > 0)
    if (terms.length > HOTWORD_CONFIG_LIMIT) fieldError(field, `too many entries (max ${HOTWORD_CONFIG_LIMIT})`)
    return terms
  }
  const hotwords = stringList('hotwords', current.hotwords)
  const hotwordsModels = stringList('hotwordsModels', current.hotwordsModels)
  let microphone = current.microphone
  if ('microphone' in record) {
    if (record.microphone === null) microphone = null
    else if (typeof record.microphone === 'string') {
      const name = record.microphone.trim()
      microphone = name.length === 0 ? null : name
    } else fieldError('microphone', 'expected a string or null')
  }
  let maxRecordingSeconds = current.maxRecordingSeconds
  if ('maxRecordingSeconds' in record) {
    if (record.maxRecordingSeconds === null) maxRecordingSeconds = null
    else if (typeof record.maxRecordingSeconds === 'number' && Number.isFinite(record.maxRecordingSeconds) && record.maxRecordingSeconds > 0) {
      maxRecordingSeconds = record.maxRecordingSeconds
    } else fieldError('maxRecordingSeconds', 'expected a positive number or null')
  }
  return {
    providerId,
    language,
    triggerMode,
    hotkey,
    autoCommit,
    floatingMicSize,
    hudEnabled,
    floatingMicPosition,
    hotwordsEnabled,
    hotwords,
    hotwordsModels,
    microphone,
    maxRecordingSeconds,
    vadAutoStop,
  }
}

/** Absolute path of the runtime record. */
export function settingsWebRuntimePath(
  environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): string {
  const override = environment.DSH_SPEECH_IME_SETTINGS_RUNTIME?.trim()
  if (override !== undefined && override.length > 0) return override
  if (platform === 'win32') {
    const base = environment.TEMP?.trim() || environment.TMP?.trim() || tmpdir()
    return join(base, 'dsh-speech-ime-settings-web.json')
  }
  const runtime = environment.XDG_RUNTIME_DIR?.trim()
  const directory = runtime === undefined || runtime.length === 0
    ? join(tmpdir(), `dsh-speech-ime-${typeof process.getuid === 'function' ? process.getuid() : 'user'}`)
    : join(runtime, 'dsh-speech-ime')
  return join(directory, 'settings-web.json')
}

/** Read the latest running server record, if one exists. */
export async function readSettingsWebRuntime(
  environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): Promise<SettingsWebRuntime | undefined> {
  try {
    const raw = JSON.parse(await readFile(settingsWebRuntimePath(environment, platform), 'utf8')) as Partial<SettingsWebRuntime>
    if (typeof raw.url !== 'string' || typeof raw.port !== 'number' || typeof raw.token !== 'string') return undefined
    return {
      url: raw.url,
      port: raw.port,
      token: raw.token,
      pid: typeof raw.pid === 'number' ? raw.pid : 0,
      startedAt: typeof raw.startedAt === 'string' ? raw.startedAt : '',
    }
  } catch {
    return undefined
  }
}

function webRoot(): string {
  let directory = dirname(fileURLToPath(import.meta.url))
  for (let depth = 0; depth < 10; depth += 1) {
    for (const candidate of [join(directory, 'settings-web'), join(directory, 'ime', 'settings-web')]) {
      if (existsSync(join(candidate, 'index.html'))) return candidate
    }
    const parent = dirname(directory)
    if (parent === directory) break
    directory = parent
  }
  throw new Error('the IME settings web assets are missing')
}

interface Asset {
  readonly body: Buffer
  readonly type: string
}

async function readAsset(path: string, type: string): Promise<Asset> {
  return { body: await readFile(path), type }
}

/** Options for a local settings server. */
export interface SettingsWebServerOptions {
  readonly environment?: NodeJS.ProcessEnv | undefined
  readonly controller: RemoteController
  /** Close an unused standalone page server after this many milliseconds. */
  readonly idleMs?: number | undefined
  readonly host?: string | undefined
  readonly platform?: NodeJS.Platform | undefined
  /** Basic IME settings and engine management hooks; omitted by standalone remote-only tests. */
  readonly imeSettings?: SettingsWebImeSettings | undefined
}

/** Running settings server. */
export interface SettingsWebServer {
  readonly url: string
  readonly port: number
  readonly token: string
  readonly closed: Promise<void>
  /** Issue a single-use browser launch URL (`/?code=...`) that exchanges for an HttpOnly cookie. */
  createLaunchUrl(): string
  close(): Promise<void>
}

function json(res: ServerResponse, status: number, value: unknown): void {
  const body = JSON.stringify(value)
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'cache-control': 'no-store',
    'x-content-type-options': 'nosniff',
  })
  res.end(body)
}

function safeEqual(given: string | null, expected: string): boolean {
  if (given === null) return false
  const left = Buffer.from(given)
  const right = Buffer.from(expected)
  return left.length === right.length && timingSafeEqual(left, right)
}

function cookieValue(req: IncomingMessage, name: string): string | null {
  const header = req.headers.cookie
  if (typeof header !== 'string' || header.length === 0) return null
  for (const part of header.split(';')) {
    const eq = part.indexOf('=')
    if (eq <= 0) continue
    if (part.slice(0, eq).trim() === name) return part.slice(eq + 1).trim()
  }
  return null
}

function tokenOf(req: IncomingMessage, url: URL): string | null {
  const header = req.headers['x-dsh-settings-token']
  if (typeof header === 'string' && header.length > 0) return header
  const query = url.searchParams.get('token')
  if (query !== null && query.length > 0) return query
  return cookieValue(req, SESSION_COOKIE_NAME)
}

function authorized(req: IncomingMessage, url: URL, token: string): boolean {
  return safeEqual(tokenOf(req, url), token)
}

function sessionCookieHeader(token: string): string {
  return `${SESSION_COOKIE_NAME}=${token}; HttpOnly; SameSite=Strict; Path=/`
}

async function readBody(req: IncomingMessage): Promise<string> {
  let total = 0
  const chunks: Buffer[] = []
  for await (const chunk of req) {
    const buffer = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    total += buffer.length
    if (total > MAX_BODY_BYTES) throw new Error('request body is too large')
    chunks.push(buffer)
  }
  return Buffer.concat(chunks).toString('utf8')
}

async function readLocksPayload(dataRoot: string | undefined): Promise<readonly unknown[]> {
  if (dataRoot === undefined) return []
  const locks = await listPrepareLocks(dataRoot).catch(() => [])
  return locks.map((lock) => ({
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
}

/**
 * Start serving the unified IME and remote settings center.
 * @param options - controller, IME settings hooks, and loopback/port policy.
 * @returns the server handle; the process may stay alive while it is listening.
 */
export async function startSettingsWebServer(options: SettingsWebServerOptions): Promise<SettingsWebServer> {
  const environment = options.environment ?? process.env
  const platform = options.platform ?? process.platform
  const root = webRoot()
  const assets: Readonly<Record<string, Asset>> = {
    '/': await readAsset(join(root, 'index.html'), 'text/html; charset=utf-8'),
    '/index.html': await readAsset(join(root, 'index.html'), 'text/html; charset=utf-8'),
    '/app.js': await readAsset(join(root, 'app.js'), 'text/javascript; charset=utf-8'),
    '/style.css': await readAsset(join(root, 'style.css'), 'text/css; charset=utf-8'),
  }
  const token = randomBytes(24).toString('hex')
  const launchCodes = new Map<string, number>()
  let lastActivity = Date.now()
  let server: Server
  let port = 0
  let closing: Promise<void> | undefined

  const issueLaunchCode = (): string => {
    const now = Date.now()
    for (const [code, expiresAt] of launchCodes) {
      if (expiresAt <= now) launchCodes.delete(code)
    }
    const code = randomBytes(18).toString('hex')
    launchCodes.set(code, now + LAUNCH_CODE_TTL_MS)
    return code
  }

  const consumeLaunchCode = (code: string | null): boolean => {
    if (code === null || code.length === 0) return false
    const expiresAt = launchCodes.get(code)
    if (expiresAt === undefined) return false
    launchCodes.delete(code)
    return expiresAt > Date.now()
  }

  const close = async (): Promise<void> => {
    if (closing !== undefined) return await closing
    closing = (async () => {
      if (idleTimer !== undefined) clearInterval(idleTimer)
      await new Promise<void>((resolve) => {
        server.close(() => {
          resolve()
        })
      })
      const runtime = await readSettingsWebRuntime(environment, platform)
      if (runtime?.token === token) {
        await unlink(settingsWebRuntimePath(environment, platform)).catch(() => undefined)
      }
    })()
    return await closing
  }

  const buildImeView = async (): Promise<unknown> => {
    const ime = options.imeSettings
    if (ime === undefined) return null
    const settings = await ime.read()
    const [detailedProviders, microphones, locks, diagnostics] = await Promise.all([
      ime.providerStatuses?.().catch(() => undefined),
      ime.microphones !== undefined
        ? ime.microphones().catch(() => [])
        : listAudioInputDevices(environment, platform).catch(() => []),
      readLocksPayload(ime.dataRoot),
      ime.diagnostics?.().catch(() => undefined),
    ])
    return {
      settings,
      providers: detailedProviders ?? ime.providers(),
      selectedProviderId: ime.selectedProviderId?.() ?? settings.providerId,
      unavailableError: ime.unavailableError?.() ?? null,
      microphones,
      locks,
      diagnostics: diagnostics ?? null,
      uiSpec: loadImeUiSpec(),
      path: ime.path ?? imeConfigPath(environment, undefined, platform),
      platform,
      hotkeyConflict: platform === 'darwin'
        ? darwinSystemHotkeyConflict(settings.hotkey, readDarwinSymbolicHotkeys(environment))
        : null,
    }
  }

  const handle = async (req: IncomingMessage, res: ServerResponse): Promise<void> => {
    lastActivity = Date.now()
    const url = new URL(req.url ?? '/', 'http://127.0.0.1')
    if (req.method === 'GET' && url.pathname === '/api/ping') {
      json(res, 200, { ok: true, app: SETTINGS_WEB_APP })
      return
    }
    if (req.method === 'POST' && url.pathname === '/api/launch-code') {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      const code = issueLaunchCode()
      json(res, 200, { code, url: `http://127.0.0.1:${port}/?code=${code}` })
      return
    }
    const asset = req.method === 'GET' ? assets[url.pathname] : undefined
    if (asset !== undefined) {
      if (url.pathname === '/' || url.pathname === '/index.html') {
        const launchCode = url.searchParams.get('code')
        if (launchCode !== null) {
          if (!consumeLaunchCode(launchCode)) {
            res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' })
            res.end('Launch link expired. Re-open settings from the IME menu.\n')
            return
          }
          res.writeHead(302, {
            location: '/',
            'set-cookie': sessionCookieHeader(token),
            'cache-control': 'no-store',
          })
          res.end()
          return
        }
        if (!authorized(req, url, token)) {
          res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' })
          res.end('Open this page through the IME settings launcher.\n')
          return
        }
        res.writeHead(200, {
          'content-type': asset.type,
          'cache-control': 'no-store',
          'x-content-type-options': 'nosniff',
          'set-cookie': sessionCookieHeader(token),
        })
        res.end(asset.body)
        return
      }
      res.writeHead(200, {
        'content-type': asset.type,
        'cache-control': 'no-store',
        'x-content-type-options': 'nosniff',
      })
      res.end(asset.body)
      return
    }
    if (url.pathname === '/g9n9n-remote/bluetooth-logging.mobileconfig'
        && (req.method === 'GET' || req.method === 'HEAD')) {
      if (platform !== 'darwin') {
        res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' })
        res.end('this configuration profile is only available on macOS')
        return
      }
      if (!authorized(req, url, token)) {
        res.writeHead(401, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' })
        res.end('missing settings authorization')
        return
      }
      try {
        const body = await readFile(profilePath())
        res.writeHead(200, {
          'content-type': 'application/x-apple-aspen-config',
          'content-disposition': 'attachment; filename="g9n9n-remote-bluetooth-logging.mobileconfig"',
          'cache-control': 'no-store',
        })
        res.end(req.method === 'HEAD' ? undefined : body)
      } catch {
        res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' })
        res.end('this build does not ship the configuration profile')
      }
      return
    }
    if (url.pathname === '/api/state' && req.method === 'GET') {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      json(res, 200, await options.controller.describe())
      return
    }
    if (url.pathname === '/api/remote' && req.method === 'POST') {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      try {
        const raw = await readBody(req)
        const parsed: unknown = JSON.parse(raw)
        const value = typeof parsed === 'object' && parsed !== null && 'settings' in parsed
          ? (parsed as { settings: unknown }).settings
          : parsed
        json(res, 200, await options.controller.updateSettings(value))
      } catch (error) {
        json(res, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    if (url.pathname === '/api/refresh' && req.method === 'POST') {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      json(res, 200, await options.controller.describe({ fresh: true }))
      return
    }
    if (url.pathname === '/api/ime-settings' && options.imeSettings !== undefined) {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      if (req.method === 'GET') {
        json(res, 200, await buildImeView())
        return
      }
      if (req.method === 'POST') {
        try {
          const raw = await readBody(req)
          const parsed: unknown = JSON.parse(raw)
          const value = typeof parsed === 'object' && parsed !== null && 'settings' in parsed
            ? (parsed as { settings: unknown }).settings
            : parsed
          const current = await options.imeSettings.read()
          const next = normalizeImeSettingsUpdate(value, current, options.imeSettings.providers(), platform)
          await options.imeSettings.save(next)
          json(res, 200, await buildImeView())
        } catch (error) {
          json(res, 400, { error: error instanceof Error ? error.message : String(error) })
        }
        return
      }
    }
    if (url.pathname === '/api/prepare' && req.method === 'POST' && options.imeSettings !== undefined) {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      if (options.imeSettings.prepare === undefined) {
        json(res, 501, { error: 'model preparation is unavailable in this mode' })
        return
      }
      try {
        const raw = await readBody(req)
        const parsed = raw.trim().length > 0 ? JSON.parse(raw) as Record<string, unknown> : {}
        const providerId = typeof parsed.providerId === 'string' && parsed.providerId.trim().length > 0
          ? parsed.providerId.trim()
          : undefined
        await options.imeSettings.prepare(providerId)
        json(res, 200, { ok: true, ime: await buildImeView() })
      } catch (error) {
        json(res, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    if (url.pathname === '/api/cancel-prepare' && req.method === 'POST' && options.imeSettings !== undefined) {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      if (options.imeSettings.cancelPrepare === undefined) {
        json(res, 501, { error: 'preparation cancellation is unavailable in this mode' })
        return
      }
      try {
        await options.imeSettings.cancelPrepare()
        json(res, 200, { ok: true, ime: await buildImeView() })
      } catch (error) {
        json(res, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    if (url.pathname === '/api/reset-mic-position' && req.method === 'POST' && options.imeSettings !== undefined) {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      try {
        if (options.imeSettings.resetMicPosition !== undefined) {
          await options.imeSettings.resetMicPosition()
        } else {
          const current = await options.imeSettings.read()
          await options.imeSettings.save({ ...current, floatingMicPosition: null })
        }
        json(res, 200, await buildImeView())
      } catch (error) {
        json(res, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    if (url.pathname === '/api/locks' && req.method === 'GET' && options.imeSettings !== undefined) {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      json(res, 200, { locks: await readLocksPayload(options.imeSettings.dataRoot) })
      return
    }
    if (url.pathname === '/api/locks/clear' && req.method === 'POST' && options.imeSettings !== undefined) {
      if (!authorized(req, url, token)) {
        json(res, 401, { error: 'missing settings token' })
        return
      }
      const dataRoot = options.imeSettings.dataRoot
      if (dataRoot === undefined) {
        json(res, 501, { error: 'data root is unavailable' })
        return
      }
      try {
        const raw = await readBody(req)
        const parsed = JSON.parse(raw) as Record<string, unknown>
        const name = typeof parsed.name === 'string' ? parsed.name.trim() : ''
        const confirmName = typeof parsed.confirmName === 'string' ? parsed.confirmName.trim() : ''
        if (name.length === 0 || parsed.confirmed !== true || confirmName !== name) {
          json(res, 400, { error: 'clearing a preparation lock requires double confirmation with matching lock name' })
          return
        }
        const removed = await clearPrepareLock(dataRoot, name)
        json(res, 200, { ok: true, removed, locks: await readLocksPayload(dataRoot) })
      } catch (error) {
        json(res, 400, { error: error instanceof Error ? error.message : String(error) })
      }
      return
    }
    json(res, 404, { error: 'not found' })
  }

  server = createServer((req, res) => {
    void handle(req, res).catch((error: unknown) => {
      if (!res.headersSent) json(res, 500, { error: error instanceof Error ? error.message : String(error) })
      else res.end()
    })
  })
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, options.host ?? '127.0.0.1', () => {
      server.off('error', reject)
      resolve()
    })
  })
  const address = server.address()
  if (address === null || typeof address === 'string') throw new Error('the settings server did not bind a loopback port')
  port = address.port
  const url = `http://127.0.0.1:${port}/?token=${token}`
  const record: SettingsWebRuntime = { url, port, token, pid: process.pid, startedAt: new Date().toISOString() }
  await writeJsonState(settingsWebRuntimePath(environment, platform), record)
  await chmod(settingsWebRuntimePath(environment, platform), 0o600).catch(() => undefined)
  let idleTimer: NodeJS.Timeout | undefined
  if (options.idleMs !== undefined && options.idleMs > 0) {
    idleTimer = setInterval(() => {
      if (Date.now() - lastActivity > options.idleMs!) void close()
    }, Math.min(30_000, Math.max(1_000, Math.floor(options.idleMs / 3))))
    idleTimer.unref?.()
  }
  let resolveClosed: () => void
  const closed = new Promise<void>((resolve) => {
    resolveClosed = resolve
  })
  server.once('close', () => resolveClosed())
  return {
    url,
    port,
    token,
    closed,
    createLaunchUrl: () => `http://127.0.0.1:${port}/?code=${issueLaunchCode()}`,
    close: async () => {
      await close()
    },
  }
}

/**
 * Ask a running settings server for a single-use `?code=` launch URL so the long-lived
 * token never appears in the browser address bar, history, or Windows command line.
 */
export async function launchUrlForRuntime(runtime: SettingsWebRuntime): Promise<string> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), 1_500)
  timer.unref?.()
  try {
    const response = await fetch(`http://127.0.0.1:${runtime.port}/api/launch-code`, {
      method: 'POST',
      headers: { 'x-dsh-settings-token': runtime.token },
      signal: controller.signal,
    })
    if (response.ok) {
      const body = (await response.json()) as { url?: unknown }
      if (typeof body.url === 'string' && body.url.length > 0) return body.url
    }
  } catch {
    // Fall back to the recorded URL if talking to an older server process.
  } finally {
    clearTimeout(timer)
  }
  return runtime.url
}

/** Launch the page in the platform's browser safely (no cmd.exe metacharacter parsing on Windows). */
export async function openInBrowser(
  url: string,
  environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): Promise<void> {
  let command: string
  let args: string[]
  if (platform === 'win32') {
    const literal = url.replace(/'/gu, "''")
    const encoded = Buffer.from(`Start-Process -FilePath '${literal}'`, 'utf16le').toString('base64')
    command = 'powershell.exe'
    args = ['-NoProfile', '-NonInteractive', '-WindowStyle', 'Hidden', '-EncodedCommand', encoded]
  } else if (platform === 'darwin') {
    command = 'open'
    args = [url]
  } else {
    command = 'xdg-open'
    args = [url]
  }
  await new Promise<void>((resolve, reject) => {
    const child = spawn(command, args, {
      detached: true,
      stdio: 'ignore',
      windowsHide: platform === 'win32',
      env: environment,
    })
    child.once('error', reject)
    child.once('spawn', () => {
      child.unref()
      resolve()
    })
  })
}

/** Ask a recorded server whether it is ours and still alive. */
export async function pingSettingsWeb(runtime: SettingsWebRuntime): Promise<boolean> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), 1_000)
  timer.unref?.()
  try {
    const response = await fetch(`http://127.0.0.1:${runtime.port}/api/ping`, { signal: controller.signal })
    if (!response.ok) return false
    const body = (await response.json()) as { app?: unknown }
    return body.app === SETTINGS_WEB_APP
  } catch {
    return false
  } finally {
    clearTimeout(timer)
  }
}
