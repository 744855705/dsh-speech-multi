/**
 * What one remote firmware does, as data.
 *
 * Everything the voice pipeline assumes about the firmware lives in this record:
 * how a control frame spells its opcodes and press numbers, how often audio
 * arrives, how long the stop frame takes, whether one press has a streaming
 * ceiling. The state machine reads it and branches on it in exactly one place —
 * whether a stop frame can be matched to a press by number.
 *
 * Supporting another firmware is therefore a new record or a JSON override
 * (`G9N9N_VOICE_PROFILE`), never a change to the logic. The reference values are
 * measured, not assumed: nine isolated captures on 2026-12-04, recorded in
 * `docs/voice-firmware-test.md`.
 */
import { REFERENCE_CONTROL_LAYOUT, type ControlLayout } from '../devices/atvv.ts'

export interface FirmwareProfile {
  /** A name for diagnostics, so a log line can say which firmware was assumed. */
  readonly id: string
  /** How control frames spell their opcodes and press numbers. */
  readonly control: ControlLayout
  /** Measured interval between audio notifications, in milliseconds. */
  readonly frameIntervalMs: number
  /** Measured delay between the release and its stop frame, in milliseconds. */
  readonly stopDelayMs: number
  /** Measured audio ceiling of one press, or null when none was observed. */
  readonly maxStreamMs: number | null
  /** Whether a press waits until the previous press's stop frame has been sent. */
  readonly queuesPressBehindStop: boolean
  /**
   * How often a streaming press is re-armed, in milliseconds; 0 disables it.
   *
   * A batch closes the press at a fixed ceiling and needs the host to re-arm it;
   * a batch that ignores the command pays nothing for being sent one. Which of
   * the two a remote is belongs to the firmware, not to the host.
   */
  readonly keepAliveMs: number
}

/** The firmware this plugin was built against. */
export const REFERENCE_FIRMWARE: FirmwareProfile = Object.freeze({
  id: 'g9n9n-reference',
  control: REFERENCE_CONTROL_LAYOUT,
  frameIntervalMs: 16,
  stopDelayMs: 1_000,
  maxStreamMs: 60_000,
  queuesPressBehindStop: true,
  keepAliveMs: 10_000,
})

/**
 * The batches this host has measured, by the firmware string the remote reports.
 *
 * Every number was read off a capture — `docs/voice-firmware-26.2.md` and
 * `docs/voice-firmware-26.5.md` hold the rounds — never inferred from another
 * batch. A firmware that is not listed runs on the reference profile, which is
 * exactly what the plugin did before it could tell batches apart.
 */
export const MEASURED_PROFILES: Readonly<Record<string, FirmwareProfile>> = Object.freeze({
  // 26.2/A0: 160-byte frames every 20 ms, release followed by `00 02` 13-14 ms
  // later, and its own stop frame at 60.0 s unless the host re-arms the press.
  '26.2': Object.freeze({
    id: 'g9n9n-26.2',
    control: REFERENCE_CONTROL_LAYOUT,
    frameIntervalMs: 20,
    stopDelayMs: 14,
    maxStreamMs: 60_000,
    queuesPressBehindStop: false,
    keepAliveMs: 10_000,
  }),
  // 26.5: 240-byte frames every 30 ms, stop within 0-24 ms, and no ceiling
  // observed; it ignores MIC_EXTEND, so the keepalive is harmless but idle.
  '26.5': Object.freeze({
    id: 'g9n9n-26.5',
    control: REFERENCE_CONTROL_LAYOUT,
    frameIntervalMs: 30,
    stopDelayMs: 24,
    maxStreamMs: null,
    queuesPressBehindStop: false,
    keepAliveMs: 10_000,
  }),
})

/**
 * The profile for the firmware a remote reports.
 * @param firmware - the firmware string, or null when the platform cannot say.
 * @returns the measured profile, or the reference one for an unmeasured batch.
 */
export function profileForFirmware(firmware: string | null | undefined): FirmwareProfile {
  if (typeof firmware !== 'string') return REFERENCE_FIRMWARE
  return MEASURED_PROFILES[firmware.trim()] ?? REFERENCE_FIRMWARE
}

/** What a profile read produced: the usable profile and anything it ignored. */
export interface ProfileResolution {
  readonly profile: FirmwareProfile
  /** Empty when the value was usable; otherwise what was wrong with it. */
  readonly problems: readonly string[]
}

/** Largest byte offset a control frame may use for a press number. */
const MAX_OFFSET = 12

/**
 * Read an integer inside a range.
 * @param value - the raw field.
 * @param min - lowest accepted value.
 * @param max - highest accepted value.
 * @param field - the dotted name, for the complaint.
 * @param problems - collects what was wrong, when anything was.
 * @returns the number, or undefined when the field is absent or unusable.
 */
function readInteger(
  value: unknown,
  min: number,
  max: number,
  field: string,
  problems: string[],
): number | undefined {
  if (value === undefined) return undefined
  if (typeof value !== 'number' || !Number.isInteger(value) || value < min || value > max) {
    problems.push(`${field} must be an integer between ${min} and ${max}`)
    return undefined
  }
  return value
}

/**
 * Read a byte offset, which may legitimately be absent (`null`).
 * @param value - the raw field.
 * @param field - the dotted name, for the complaint.
 * @param problems - collects what was wrong, when anything was.
 * @returns the offset, `null` for a frame that carries none, or undefined when absent.
 */
function readOffset(value: unknown, field: string, problems: string[]): number | null | undefined {
  if (value === undefined) return undefined
  if (value === null) return null
  if (typeof value !== 'number' || !Number.isInteger(value) || value < 0 || value > MAX_OFFSET) {
    problems.push(`${field} must be an integer between 0 and ${MAX_OFFSET}, or null`)
    return undefined
  }
  return value
}

/**
 * Read a control layout, merging what was given over the reference.
 * @param value - the raw `control` field.
 * @param problems - collects what was wrong, when anything was.
 * @returns the layout to use.
 */
function readControl(value: unknown, problems: string[]): ControlLayout {
  if (value === undefined) return REFERENCE_CONTROL_LAYOUT
  if (value === null || typeof value !== 'object') {
    problems.push('control must be an object')
    return REFERENCE_CONTROL_LAYOUT
  }
  const raw = value as Record<string, unknown>
  return {
    startOpcode:
      readInteger(raw.startOpcode, 0, 0xff, 'control.startOpcode', problems) ??
      REFERENCE_CONTROL_LAYOUT.startOpcode,
    stopOpcode:
      readInteger(raw.stopOpcode, 0, 0xff, 'control.stopOpcode', problems) ??
      REFERENCE_CONTROL_LAYOUT.stopOpcode,
    startEpisodeOffset:
      readOffset(raw.startEpisodeOffset, 'control.startEpisodeOffset', problems) ??
      REFERENCE_CONTROL_LAYOUT.startEpisodeOffset,
    stopEpisodeOffset:
      readOffset(raw.stopEpisodeOffset, 'control.stopEpisodeOffset', problems) ??
      REFERENCE_CONTROL_LAYOUT.stopEpisodeOffset,
  }
}

/**
 * Turn a parsed profile value into a usable one.
 *
 * A bad value never makes the microphone unusable: every field falls back to the
 * reference value and the complaint is returned so the caller can say so. That
 * direction matters — a typo in an override must not silence the remote.
 * @param value - whatever was parsed from the configuration.
 * @returns the profile to use, and what was ignored.
 */
export function readFirmwareProfile(value: unknown): ProfileResolution {
  if (value === null || typeof value !== 'object') {
    return {
      profile: REFERENCE_FIRMWARE,
      problems: ['the voice profile is not an object; using the reference firmware'],
    }
  }
  const raw = value as Record<string, unknown>
  const problems: string[] = []
  const maxStream = raw.maxStreamMs
  let maxStreamMs = REFERENCE_FIRMWARE.maxStreamMs
  if (maxStream === null) {
    maxStreamMs = null
  } else if (maxStream !== undefined) {
    const read = readInteger(maxStream, 100, 3_600_000, 'maxStreamMs', problems)
    maxStreamMs = read ?? REFERENCE_FIRMWARE.maxStreamMs
  }
  const id =
    typeof raw.id === 'string' && raw.id.trim() !== '' ? raw.id.trim() : REFERENCE_FIRMWARE.id
  const queues = raw.queuesPressBehindStop
  if (queues !== undefined && typeof queues !== 'boolean')
    problems.push('queuesPressBehindStop must be a boolean')
  return {
    profile: {
      id,
      control: readControl(raw.control, problems),
      frameIntervalMs:
        readInteger(raw.frameIntervalMs, 4, 200, 'frameIntervalMs', problems) ??
        REFERENCE_FIRMWARE.frameIntervalMs,
      stopDelayMs:
        readInteger(raw.stopDelayMs, 0, 60_000, 'stopDelayMs', problems) ??
        REFERENCE_FIRMWARE.stopDelayMs,
      maxStreamMs,
      queuesPressBehindStop:
        typeof queues === 'boolean' ? queues : REFERENCE_FIRMWARE.queuesPressBehindStop,
      keepAliveMs:
        readInteger(raw.keepAliveMs, 0, 600_000, 'keepAliveMs', problems) ??
        REFERENCE_FIRMWARE.keepAliveMs,
    },
    problems,
  }
}

/**
 * Read the profile an operator configured.
 *
 * The value is JSON so a new firmware can be described without touching code:
 * `G9N9N_VOICE_PROFILE='{"control":{"stopEpisodeOffset":1}}'`.
 * @param raw - the environment value, or undefined when none was set.
 * @returns the profile to use, and what was ignored.
 */
export function resolveFirmwareProfile(raw: string | undefined): ProfileResolution {
  if (raw === undefined || raw.trim() === '') return { profile: REFERENCE_FIRMWARE, problems: [] }
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch (error) {
    return {
      profile: REFERENCE_FIRMWARE,
      problems: [
        `G9N9N_VOICE_PROFILE is not valid JSON (${error instanceof Error ? error.message : String(error)}); using the reference firmware`,
      ],
    }
  }
  return readFirmwareProfile(parsed)
}
