/**
 * The system switch that decides whether a media key launches a player.
 *
 * Measured on macOS 15.8.3 with a remote reporting firmware 26.5: the play
 * event the OK key produces is delivered to `com.apple.rcd`, the user agent that
 * hands media keys to a player, and that agent starts Music when nothing is
 * playing. Disabling the agent is the only built-in way to stop it — `hidutil`'s
 * UserKeyMapping never sees Consumer-page usages, and a CGEventTap sees keyboard
 * keys but not this event. Both were measured, so neither is retried here.
 *
 * The effect is session-wide rather than per device: every media key from every
 * input device stops working, while volume and mute are handled elsewhere and
 * keep working. A machine whose device and system profile was never measured
 * therefore gets no switch at all, rather than a command whose effect there is
 * unknown.
 */
import { execFile } from 'node:child_process'
import type { MediaKeyState } from '../backend.ts'
import { PRODUCT_ID, VENDOR_ID } from './devices.ts'

/** The firmware the switch was measured against. */
export const MEASURED_FIRMWARE = '26.5'

/** The macOS release the switch was measured on. */
export const MEASURED_MACOS = '15.8.3'

/** What turns the media-key agent off, as the user runs it. */
export const DISABLE_COMMAND =
  'launchctl disable gui/$(id -u)/com.apple.rcd && launchctl bootout gui/$(id -u)/com.apple.rcd'

/** What turns the media-key agent back on, as the user runs it. */
export const RESTORE_COMMAND =
  'launchctl enable gui/$(id -u)/com.apple.rcd && launchctl bootstrap gui/$(id -u) /System/Library/LaunchAgents/com.apple.rcd.plist'

/**
 * Whether one device and one system release are the measured pair.
 *
 * Firmware alone is not enough: the same revision ships on more than one batch,
 * and a batch macOS drops never reaches the media-key agent at all.
 * @param profile - the firmware the remote reports and the macOS version.
 * @returns true only for the pair this switch was checked against.
 */
export function measured(profile: {
  readonly firmware: string | null
  readonly macOS: string | null
}): boolean {
  return profile.firmware === MEASURED_FIRMWARE && profile.macOS === MEASURED_MACOS
}

/**
 * Whether launchd's override list has the media-key agent disabled.
 * @param overrides - what `launchctl print-disabled` printed.
 * @returns true when the agent is disabled.
 */
export function rcdDisabled(overrides: string): boolean {
  return /"com\.apple\.rcd"\s*=>\s*disabled/u.test(overrides)
}

/**
 * Run one command and hand back its stdout.
 * @param file - the executable.
 * @param args - its arguments.
 * @param timeoutMs - how long it may take.
 * @returns stdout, or null when the command did not answer.
 */
function run(file: string, args: readonly string[], timeoutMs: number): Promise<string | null> {
  return new Promise(resolve => {
    execFile(file, args, { encoding: 'utf8', timeout: timeoutMs }, (error, stdout) => {
      resolve(error === null ? stdout : null)
    })
  })
}

/**
 * Pick the remote's firmware revision out of one system report.
 * @param report - the parsed JSON `system_profiler` printed.
 * @returns the revision, or null when this model is not connected.
 */
export function firmwareFrom(report: unknown): string | null {
  const controllers = (report as { SPBluetoothDataType?: unknown } | null)?.SPBluetoothDataType
  if (!Array.isArray(controllers)) return null
  for (const controller of controllers) {
    const connected = (controller as { device_connected?: unknown } | null)?.device_connected
    if (!Array.isArray(connected)) continue
    for (const entry of connected) {
      if (entry === null || typeof entry !== 'object') continue
      for (const info of Object.values(entry as Record<string, unknown>)) {
        if (info === null || typeof info !== 'object') continue
        const device = info as Record<string, unknown>
        if (String(device.device_vendorID ?? '').toLowerCase() !== VENDOR_ID) continue
        if (String(device.device_productID ?? '').toLowerCase() !== PRODUCT_ID) continue
        const firmware = device.device_firmwareVersion
        return typeof firmware === 'string' ? firmware : null
      }
    }
  }
  return null
}

/**
 * The firmware of the connected remote, as the system reports it.
 * @returns the revision, or null when the system could not say.
 */
async function readFirmware(): Promise<string | null> {
  const text = await run('system_profiler', ['SPBluetoothDataType', '-json'], 10_000)
  if (text === null) return null
  try {
    return firmwareFrom(JSON.parse(text))
  } catch {
    return null
  }
}

/**
 * The macOS release this process runs on.
 * @returns the version, or null when the system could not say.
 */
async function readMacOS(): Promise<string | null> {
  const text = await run('sw_vers', ['-productVersion'], 5_000)
  return text === null ? null : text.trim()
}

/**
 * Read the switch this machine offers.
 *
 * Null is an answer, not a failure: it means this device and this system are not
 * the pair the command was measured on, so the settings page must not render it.
 * @returns the state and the command that changes it, or null when unmeasured.
 */
export async function describe(): Promise<{ state: MediaKeyState; command: string } | null> {
  const [firmware, macOS] = await Promise.all([readFirmware(), readMacOS()])
  if (!measured({ firmware, macOS })) return null
  const uid = process.getuid?.() ?? 0
  const overrides = await run('launchctl', ['print-disabled', `gui/${uid}`], 5_000)
  // An unreadable state is not "on": offering the wrong direction would run the
  // command that changes nothing and tell the user it did.
  if (overrides === null) return null
  const state: MediaKeyState = rcdDisabled(overrides) ? 'off' : 'on'
  return { state, command: state === 'on' ? DISABLE_COMMAND : RESTORE_COMMAND }
}
