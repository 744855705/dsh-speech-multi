/**
 * IME-owned remote-control settings.
 *
 * This file is deliberately separate from the shared speech-engine config and
 * from the DSH profile: the remote belongs to the input method, not to a browser
 * page. Every key defaults to not-taken-over and no device is selected until the
 * user chooses one.
 */
import { readFile, mkdir } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { writeJsonState } from '../../src/engine/state-file.ts'
import { imeConfigDirectory } from '../helper/settings.ts'
import { normalizeAddress } from './host/core/address.ts'
import { KEYS, type RemoteKey } from './host/devices/g9n9n.ts'
import { parseChord } from './actions/chord.ts'

export const REMOTE_SCHEMA_VERSION = 1

/** Commands the remote can ask the input method to perform. */
export const REMOTE_IME_COMMANDS = [
  'toggle-dictation',
  'cancel-dictation',
  'confirm-dictation',
  'prepare-provider',
  'open-settings',
] as const

export type RemoteImeCommand = (typeof REMOTE_IME_COMMANDS)[number]

export const REMOTE_MEDIA_ACTIONS = [
  'play-pause',
  'next',
  'previous',
  'volume-up',
  'volume-down',
  'mute',
] as const

export type RemoteMediaAction = (typeof REMOTE_MEDIA_ACTIONS)[number]

/** What one taken-over key does. */
export type RemoteAction =
  | { readonly kind: 'shortcut'; readonly chord: string }
  | { readonly kind: 'launch'; readonly target: string }
  | { readonly kind: 'ime'; readonly command: RemoteImeCommand }
  | { readonly kind: 'command'; readonly command: string }
  | { readonly kind: 'media'; readonly media: RemoteMediaAction }

/** One HID key's policy. Missing keys mean not taken over. */
export interface RemoteKeyBinding {
  readonly takeover: boolean
  readonly action?: RemoteAction
}

/** The whole remote settings document. */
export interface RemoteSettings {
  readonly schemaVersion: 1
  readonly enabled: boolean
  /** Explicit Bluetooth address; null until the user chooses one. */
  readonly address: string | null
  readonly keys: Partial<Record<RemoteKey, RemoteKeyBinding>>
}

export class RemoteSettingsError extends Error {
  constructor(message: string, options?: { cause?: unknown }) {
    super(message, options)
    this.name = 'RemoteSettingsError'
  }
}

/** Absolute path of the IME remote settings file. */
export function remoteConfigPath(
  environment: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): string {
  const override = environment.DSH_SPEECH_IME_REMOTE_CONFIG?.trim()
  if (override !== undefined && override.length > 0) return override
  const directory = platform === process.platform
    ? imeConfigDirectory(environment)
    : imeConfigDirectory(environment, undefined, platform)
  return join(directory, 'remote.json')
}

/** Fresh settings with all keys left to the system. */
export function defaultRemoteSettings(): RemoteSettings {
  return { schemaVersion: REMOTE_SCHEMA_VERSION, enabled: false, address: null, keys: {} }
}

function normalizeAction(value: unknown): RemoteAction | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return null
  const record = value as Record<string, unknown>
  switch (record.kind) {
    case 'shortcut':
      if (typeof record.chord !== 'string') return null
      return parseChord(record.chord) === null ? null : { kind: 'shortcut', chord: record.chord.trim() }
    case 'launch':
      if (typeof record.target !== 'string' || record.target.trim() === '') return null
      return { kind: 'launch', target: record.target.trim() }
    case 'ime':
      if (typeof record.command !== 'string' || !(REMOTE_IME_COMMANDS as readonly string[]).includes(record.command)) return null
      return { kind: 'ime', command: record.command as RemoteImeCommand }
    case 'command':
      if (typeof record.command !== 'string' || record.command.trim() === '') return null
      return { kind: 'command', command: record.command.trim() }
    case 'media':
      if (typeof record.media !== 'string' || !(REMOTE_MEDIA_ACTIONS as readonly string[]).includes(record.media)) return null
      return { kind: 'media', media: record.media as RemoteMediaAction }
    default:
      return null
  }
}

function normalizeBinding(value: unknown, strict: boolean, key: string): RemoteKeyBinding | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    if (strict) throw new RemoteSettingsError(`remote key ${key} must be an object`)
    return null
  }
  const record = value as Record<string, unknown>
  if (typeof record.takeover !== 'boolean') {
    if (strict) throw new RemoteSettingsError(`remote key ${key}.takeover must be a boolean`)
    return null
  }
  const actionRaw = record.action
  let action: RemoteAction | undefined
  if (actionRaw !== undefined) {
    const parsed = normalizeAction(actionRaw)
    if (parsed === null) {
      if (strict) throw new RemoteSettingsError(`remote key ${key}.action is invalid`)
      return null
    }
    action = parsed
  }
  if (record.takeover && action === undefined) {
    if (strict) throw new RemoteSettingsError(`remote key ${key} is taken over without an action`)
    return null
  }
  if (!record.takeover && action === undefined) return null
  return action === undefined ? { takeover: record.takeover } : { takeover: record.takeover, action }
}

/**
 * Normalize a settings document.
 * @param value - parsed JSON or an API body.
 * @param strict - reject malformed input instead of falling back to defaults.
 * @returns normalized settings.
 */
export function normalizeRemoteSettings(value: unknown, strict = false): RemoteSettings {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    if (strict) throw new RemoteSettingsError('remote settings must be an object')
    return defaultRemoteSettings()
  }
  const record = value as Record<string, unknown>
  if (record.schemaVersion !== undefined && record.schemaVersion !== REMOTE_SCHEMA_VERSION) {
    if (strict) throw new RemoteSettingsError(`unsupported remote settings schemaVersion: ${String(record.schemaVersion)}`)
    return defaultRemoteSettings()
  }
  if (strict && typeof record.enabled !== 'boolean') {
    throw new RemoteSettingsError('remote settings.enabled must be a boolean')
  }
  const enabled = record.enabled === true
  if (record.address !== undefined && record.address !== null && typeof record.address !== 'string') {
    if (strict) throw new RemoteSettingsError('remote settings.address must be a string or null')
  }
  const rawAddress = typeof record.address === 'string' ? record.address : null
  const address = normalizeAddress(rawAddress)
  if (strict && rawAddress !== null && address === null) {
    throw new RemoteSettingsError(`invalid remote address: ${rawAddress}`)
  }
  const keys: Partial<Record<RemoteKey, RemoteKeyBinding>> = {}
  if (record.keys !== undefined) {
    if (typeof record.keys !== 'object' || record.keys === null || Array.isArray(record.keys)) {
      if (strict) throw new RemoteSettingsError('remote settings.keys must be an object')
    } else {
      for (const [key, rawBinding] of Object.entries(record.keys as Record<string, unknown>)) {
        if (!(KEYS as readonly string[]).includes(key)) {
          if (strict) throw new RemoteSettingsError(`unknown remote key: ${key}`)
          continue
        }
        const binding = normalizeBinding(rawBinding, strict, key)
        if (binding !== null) keys[key as RemoteKey] = binding
      }
    }
  }
  return { schemaVersion: REMOTE_SCHEMA_VERSION, enabled, address, keys }
}

/** Strictly validate settings received from the settings page. */
export function validateRemoteSettings(value: unknown): RemoteSettings {
  return normalizeRemoteSettings(value, true)
}

/**
 * Read the remote settings. Missing files use the disabled defaults; malformed
 * fields are ignored so a hand-edited file cannot break the IME's hotkey path.
 */
export async function readRemoteSettings(environment: NodeJS.ProcessEnv = process.env): Promise<RemoteSettings> {
  const path = remoteConfigPath(environment)
  let raw: string
  try {
    raw = await readFile(path, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return defaultRemoteSettings()
    throw error
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch (error) {
    throw new RemoteSettingsError(`remote settings are not valid JSON: ${path}`, { cause: error })
  }
  return normalizeRemoteSettings(parsed)
}

/** Persist settings atomically. */
export async function writeRemoteSettings(
  settings: RemoteSettings,
  environment: NodeJS.ProcessEnv = process.env,
): Promise<void> {
  const path = remoteConfigPath(environment)
  await mkdir(dirname(path), { recursive: true })
  await writeJsonState(path, {
    schemaVersion: REMOTE_SCHEMA_VERSION,
    enabled: settings.enabled,
    address: settings.address,
    keys: settings.keys,
  })
}

/** Whether a key is taken over in a settings document. */
export function isTakenOver(settings: RemoteSettings, key: RemoteKey): boolean {
  return settings.keys[key]?.takeover === true
}
