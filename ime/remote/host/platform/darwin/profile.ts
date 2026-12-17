/**
 * The configuration profile that makes the dropped reports visible.
 *
 * macOS redacts the Bluetooth log by default, and the reports this plugin needs
 * are only in that log for the batches whose short reports `BTLEServer` rejects.
 * The profile shipped here enables private data for `com.apple.bluetooth` alone,
 * and only while it is installed.
 *
 * The plugin never installs it. A profile that lowers a system privacy setting has
 * to be a decision the user makes in System Settings, so this module only says
 * whether the file is there and whether a matching profile is currently active.
 *
 * Two scopes are possible and they are not interchangeable: `profiles list`
 * reports the ones installed for the current user, while a profile accepted from
 * the Finder — which is how a profile is installed now that the command line path
 * is closed — applies to the whole machine and appears only in the system
 * inventory. Checking just the first read a correctly installed machine as
 * unconfigured, so both are consulted.
 *
 * Both commands are slow (`system_profiler` measures about 200 ms here) and both
 * used to be run synchronously on every settings-page open, which blocked the
 * event loop — and with it every key frame and audio packet the host was handling.
 * They are now started without blocking and their answers are reused for a short
 * while, so a page that refreshes does not re-pay the cost.
 */
import { execFile } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

/** The identifier the profile declares, for reporting and for removal. */
export const PROFILE_IDENTIFIER = 'io.github.dsh-g9n9n-remote.bluetooth-logging'

/**
 * How long an installed/not-installed answer stays usable.
 *
 * The user installs the profile from the settings page while the plugin is
 * running, so a long cache would keep saying "not installed" after it was. Thirty
 * seconds is short enough that the page's own "Check again" button always sees a
 * change, and long enough that opening the page twice costs one probe.
 */
export const PROFILE_TTL_MS = 30_000

/**
 * Where the shipped profile lives.
 * @returns the absolute path, whether or not it exists.
 */
export function profilePath(): string {
  // The profile ships beside this module in the IME payload; the packaging
  // builders copy the `profiles/` directory into the compiled output.
  return join(dirname(fileURLToPath(import.meta.url)), 'profiles', 'bluetooth-logging.mobileconfig')
}

/**
 * Whether the profile file ships with this build.
 * @returns the reason it cannot be offered, or null when it can.
 */
export function profileProblem(): string | null {
  return existsSync(profilePath()) ? null : 'the configuration profile is missing from this build'
}

/**
 * Read the shipped profile, for the settings page to serve or copy.
 * @returns the profile text, or null when the file is missing.
 */
export function readProfile(): string | null {
  try {
    return readFileSync(profilePath(), 'utf8')
  } catch {
    return null
  }
}

/** How long one system command may take; past this it is "could not tell". */
const COMMAND_TIMEOUT_MS = 10_000

/**
 * Run one system command without blocking the event loop.
 *
 * Some of these need no privileges and some report "nothing installed" as an
 * ordinary exit, so a failure here means "could not tell", which the callers
 * treat as "not installed".
 * @param file - the executable.
 * @param args - its arguments.
 * @returns stdout, or null when the command could not be run.
 */
function run(file: string, args: readonly string[]): Promise<string | null> {
  return new Promise(resolve => {
    execFile(
      file,
      [...args],
      { encoding: 'utf8', timeout: COMMAND_TIMEOUT_MS },
      (_error, stdout) => {
        // A command that ran and printed to stdout still counts: `profiles list`
        // exits non-zero when there is nothing installed, which is an answer, not a
        // failure. Silence is "could not tell", which the callers read as absent.
        resolve(typeof stdout === 'string' && stdout !== '' ? stdout : null)
      },
    )
  })
}

/** A cached answer and when it was taken. */
let installed: { value: boolean; at: number } | null = null

/**
 * Whether the Bluetooth logging profile is installed, at either scope.
 *
 * The private-data flag is what matters, so it is looked for in the system
 * inventory after the per-user list: one of the two is where an installed profile
 * shows up, and asking both is what makes the answer true on a machine set up the
 * way the settings page instructs.
 * @param options - `fresh` skips the cache, for a user who just installed it.
 * @returns whether logging is unlocked.
 */
export async function isProfileInstalled(options: { fresh?: boolean } = {}): Promise<boolean> {
  const now = Date.now()
  if (options.fresh !== true && installed !== null && now - installed.at < PROFILE_TTL_MS) {
    return installed.value
  }
  // The per-user list is consulted first because it is cheap and covers the
  // `-user` case; the inventory is the source of truth for a system-wide install.
  const userList = await run('profiles', ['list', '-type=configuration'])
  let value = userList !== null && mentionsBluetoothLogging(userList)
  if (!value) {
    const inventory = await run('system_profiler', ['SPManagedClientDataType'])
    value = inventory !== null && mentionsBluetoothLogging(inventory)
  }
  installed = { value, at: now }
  return value
}

/**
 * Forget the cached answer; used by tests and when the platform is re-probed.
 */
export function forgetProfileCache(): void {
  installed = null
}

/**
 * Whether one inventory listing describes the profile this plugin ships.
 *
 * Matched on the payload the profile actually carries rather than its display
 * name: a user may rename the profile, and a name match would then report a
 * correctly installed machine as unconfigured.
 * @param text - `profiles list` or `system_profiler` output.
 * @returns whether Bluetooth private logging is enabled by it.
 */
function mentionsBluetoothLogging(text: string): boolean {
  const bluetooth = text.indexOf('com.apple.bluetooth')
  if (bluetooth === -1) return false
  // The subsystem has to be paired with the flag; the subsystem alone appears in
  // unrelated Bluetooth configuration, and the flag alone appears nowhere useful.
  return text.includes('Enable-Private-Data') || /Enable-Private-Data\s*=\s*1/u.test(text)
}

/**
 * Where the profile is served from.
 *
 * The href matches the host route, so the file the page downloads is the file
 * this module checks for, byte for byte.
 */
export const PROFILE_HREF = '/g9n9n-remote/bluetooth-logging.mobileconfig'

/**
 * How the user installs the profile, and how they undo it.
 *
 * Spelled out because the file does nothing on its own: it has to be opened and
 * accepted in System Settings, and the removal path is in a different place
 * again. A profile that lowers a privacy setting should not be installed by a
 * guess about where the buttons are.
 */
export const PROFILE_HINT =
  'Double-click the downloaded file, then approve it in System Settings → General → Device Management. Remove it there at any time, or delete the item named “G9N9N Remote - Bluetooth Key Logging”.'
