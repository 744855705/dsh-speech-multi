/**
 * What macOS wants before the remote can be used.
 *
 * The answer depends on the batch, and the batch is discovered the same way the
 * user would: by whether the keys arrive. So this probe reports, in order:
 *
 *   1. the helper has to be built;
 *   2. the remote has to be paired and awake;
 *   3. Input Monitoring has to be granted for the key path;
 *   4. for the batches macOS rejects, the shipped logging profile has to be
 *      installed, or the keys will never arrive however many permissions are
 *      granted.
 *
 * Step 4 is a real step, not a verdict: the profile ships with the plugin and the
 * settings page offers it. Only the user can install it, because it lowers a
 * system privacy setting.
 */
import { needs, READY, type AccessState } from '../backend.ts'
import { presenceOf } from '../../core/access-flow.ts'
import { discover } from './devices.ts'
import { helperProblem, readInputMonitoring } from './helper-process.ts'
import { isProfileInstalled, PROFILE_HINT, PROFILE_HREF, profileProblem } from './profile.ts'

/** The switch that grants the key path, in the place a person goes for it. */
const INPUT_MONITORING =
  'Grant “Input Monitoring” to DSH Speech IME (and its g9n9n-helper when shown) in System Settings → Privacy & Security, then restart the input method.'

/**
 * Report the state of this platform.
 * @param address - the chosen remote, when one has been chosen.
 * @param options - \`fresh\` re-runs the probing commands instead of reusing them.
 * @returns the state the settings page shows.
 */
export async function probeAccess(
  address?: string | null,
  options: { readonly fresh?: boolean } = {},
): Promise<AccessState> {
  const missing = helperProblem()
  if (missing !== null) {
    // The user can fix this one themselves, so it is a step rather than a verdict.
    return needs(missing, [{ label: 'Run node ime/scripts/build-darwin-helper.mjs inside the IME bundle, or rebuild the macOS package.' }])
  }

  const fresh = options.fresh === true
  const presence = presenceOf(await discover({ fresh }), address)
  if (presence.kind !== 'chosen') return presence.state

  // The remote is reachable, so the microphone side works. The keys are a
  // separate grant, and the system is the only thing that knows whether it was
  // given: asking beats guessing in both directions.
  const monitoring = await readInputMonitoring()
  if (monitoring !== 'granted') {
    return needs(
      monitoring === 'denied'
        ? 'the remote is connected, but this process may not read its keys'
        : 'the remote is connected; Input Monitoring has not been decided yet',
      [{ label: INPUT_MONITORING }],
    )
  }

  // Some batches send reports macOS rejects outright. On those the profile is the
  // only way through, and saying "ready" without it would be a promise the page
  // cannot keep.
  if (profileProblem() === null && !(await isProfileInstalled({ fresh }))) {
    return needs(
      'the remote is connected, but this batch sends key reports macOS drops; installing the logging profile is what lets them through',
      [
        {
          label: 'Install the key compatibility profile, then press “Check again”.',
          file: {
            href: PROFILE_HREF,
            name: 'g9n9n-remote-bluetooth-logging.mobileconfig',
            hint: PROFILE_HINT,
          },
        },
      ],
    )
  }

  return READY
}
