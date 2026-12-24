/**
 * IME-owned settings.
 *
 * These live outside the shared machine configuration because they are the input method's own
 * choices: provider, language, hotwords, trigger key/mode, microphone and commit behaviour. The
 * plugin never reads or writes this file.
 */
import { readFile, mkdir } from 'node:fs/promises'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'
import { writeJsonState } from '../../src/engine/state-file.ts'

/** How a trigger source starts and stops one recording. */
export type TriggerMode = 'hold' | 'toggle'

/** Allowed bounds for the cross-platform floating microphone button size, in logical pixels. */
export const FLOATING_MIC_SIZE_MIN = 20
export const FLOATING_MIC_SIZE_MAX = 64
export const FLOATING_MIC_SIZE_DEFAULT = 30

/** Saved floating microphone coordinates in logical screen pixels. */
export interface FloatingMicPosition {
  readonly x: number
  readonly y: number
}

/** Settings owned by the system input method. */
export interface ImeSettings {
  /** Explicit provider id, or null to use the visible catalog's default CPU provider. */
  readonly providerId: string | null
  readonly language: string
  readonly triggerMode: TriggerMode
  /** Key combination shown to the user; translated into platform keycodes by the helper. */
  readonly hotkey: string
  /** Automatically commit the transcript; false shows a preview and waits for confirmation. */
  readonly autoCommit: boolean
  /** Side length of the floating microphone button, in logical pixels. */
  readonly floatingMicSize: number
  /** Show the floating status HUD alongside the floating microphone on recording/recognition/error. */
  readonly hudEnabled: boolean
  /** Last user-dragged position of the floating microphone, or null to use the default bottom-right anchor. */
  readonly floatingMicPosition: FloatingMicPosition | null
  readonly hotwordsEnabled: boolean
  /** Extra terms appended to the built-in vocabulary; independent from the plugin list. */
  readonly hotwords: readonly string[]
  /** Families that receive the hotword list; matches the plugin's default. */
  readonly hotwordsModels: readonly string[]
  /** Audio input device id (PulseAudio/PipeWire source, WASAPI id, or CoreAudio UID), or null for default. */
  readonly microphone: string | null
  /** Longer recordings use the shared machine ceiling. */
  readonly maxRecordingSeconds: number | null
  /** Stop automatically after trailing silence. */
  readonly vadAutoStop: boolean
}

/** Default settings for a fresh IME install. */
export const DEFAULT_IME_SETTINGS: ImeSettings = {
  providerId: null,
  language: 'auto',
  triggerMode: 'hold',
  hotkey: 'Ctrl+Alt+Space',
  autoCommit: true,
  floatingMicSize: FLOATING_MIC_SIZE_DEFAULT,
  hudEnabled: true,
  floatingMicPosition: null,
  hotwordsEnabled: true,
  hotwords: [],
  hotwordsModels: ['funasr'],
  microphone: null,
  maxRecordingSeconds: null,
  vadAutoStop: false,
}

/** Directory holding the IME's own configuration. */
export function imeConfigDirectory(
  environment: NodeJS.ProcessEnv = process.env,
  home: string = homedir(),
  platform: NodeJS.Platform = process.platform,
): string {
  if (platform === 'win32') {
    const appData = environment.APPDATA?.trim()
    if (appData !== undefined && appData.length > 0) return join(appData, 'dsh-speech-ime')
    return join(home, 'AppData', 'Roaming', 'dsh-speech-ime')
  }
  if (platform === 'darwin') {
    const appSupport = environment.DSH_SPEECH_IME_APP_SUPPORT?.trim()
    if (appSupport !== undefined && appSupport.length > 0) return join(appSupport, 'dsh-speech-ime')
    const base = environment.XDG_CONFIG_HOME?.trim()
    return join(base === undefined || base.length === 0 ? join(home, 'Library', 'Application Support') : base, 'dsh-speech-ime')
  }
  const base = environment.XDG_CONFIG_HOME?.trim()
  return join(base === undefined || base.length === 0 ? join(home, '.config') : base, 'dsh-speech-ime')
}

/** Absolute path of the IME settings file. */
export function imeConfigPath(
  environment: NodeJS.ProcessEnv = process.env,
  home: string = homedir(),
  platform: NodeJS.Platform = process.platform,
): string {
  const override = environment.DSH_SPEECH_IME_CONFIG?.trim()
  return override !== undefined && override.length > 0
    ? override
    : join(imeConfigDirectory(environment, home, platform), 'config.json')
}

function boolean(value: unknown, fallback: boolean): boolean {
  return typeof value === 'boolean' ? value : fallback
}

function floatingMicPosition(value: unknown): FloatingMicPosition | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return null
  const record = value as Record<string, unknown>
  if (typeof record.x !== 'number' || !Number.isFinite(record.x)) return null
  if (typeof record.y !== 'number' || !Number.isFinite(record.y)) return null
  return { x: Math.round(record.x), y: Math.round(record.y) }
}

/**
 * Read the IME settings, merging missing fields over defaults.
 * @param environment - process environment used to locate the file.
 * @returns effective settings.
 */
export async function readImeSettings(environment: NodeJS.ProcessEnv = process.env): Promise<ImeSettings> {
  let raw: string
  try {
    raw = await readFile(imeConfigPath(environment), 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return { ...DEFAULT_IME_SETTINGS }
    throw error
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch (error) {
    throw new Error(`speech-multi IME settings are not valid JSON: ${imeConfigPath(environment)}`, { cause: error })
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
    throw new Error(`speech-multi IME settings must be a JSON object: ${imeConfigPath(environment)}`)
  }
  const record = parsed as Record<string, unknown>
  const providerId = typeof record.providerId === 'string' && record.providerId.length > 0 ? record.providerId : null
  const triggerMode: TriggerMode = record.triggerMode === 'toggle' ? 'toggle' : 'hold'
  const hotwords = Array.isArray(record.hotwords) ? record.hotwords.filter((term): term is string => typeof term === 'string' && term.length > 0) : []
  const hotwordsModels = Array.isArray(record.hotwordsModels)
    ? record.hotwordsModels.filter((name): name is string => typeof name === 'string' && name.length > 0)
    : DEFAULT_IME_SETTINGS.hotwordsModels
  return {
    providerId,
    language: typeof record.language === 'string' && record.language.length > 0 ? record.language : DEFAULT_IME_SETTINGS.language,
    triggerMode,
    hotkey: typeof record.hotkey === 'string' && record.hotkey.length > 0 ? record.hotkey : DEFAULT_IME_SETTINGS.hotkey,
    autoCommit: boolean(record.autoCommit, DEFAULT_IME_SETTINGS.autoCommit),
    floatingMicSize: typeof record.floatingMicSize === 'number' && Number.isFinite(record.floatingMicSize)
      ? Math.min(FLOATING_MIC_SIZE_MAX, Math.max(FLOATING_MIC_SIZE_MIN, Math.round(record.floatingMicSize)))
      : DEFAULT_IME_SETTINGS.floatingMicSize,
    hudEnabled: boolean(record.hudEnabled, DEFAULT_IME_SETTINGS.hudEnabled),
    floatingMicPosition: floatingMicPosition(record.floatingMicPosition),
    hotwordsEnabled: boolean(record.hotwordsEnabled, DEFAULT_IME_SETTINGS.hotwordsEnabled),
    hotwords,
    hotwordsModels,
    microphone: typeof record.microphone === 'string' && record.microphone.length > 0 ? record.microphone : null,
    maxRecordingSeconds: typeof record.maxRecordingSeconds === 'number' && Number.isFinite(record.maxRecordingSeconds) && record.maxRecordingSeconds > 0
      ? record.maxRecordingSeconds
      : null,
    vadAutoStop: boolean(record.vadAutoStop, DEFAULT_IME_SETTINGS.vadAutoStop),
  }
}

/**
 * Write the IME settings atomically.
 * @param settings - settings to store.
 * @param environment - process environment used to locate the file.
 */
export async function writeImeSettings(settings: ImeSettings, environment: NodeJS.ProcessEnv = process.env): Promise<void> {
  await mkdir(dirname(imeConfigPath(environment)), { recursive: true })
  await writeJsonState(imeConfigPath(environment), {
    schemaVersion: 1,
    ...settings,
  })
}

/** Merge the built-in vocabulary with the IME's own additions. */
export function imeHotwords(settings: ImeSettings): readonly string[] {
  if (!settings.hotwordsEnabled) return []
  return [...settings.hotwords]
}
