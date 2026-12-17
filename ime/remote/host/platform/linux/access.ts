/**
 * Whether this account can read the remote's raw HID reports.
 *
 * Linux delivers them as a character device under /dev, owned by root and
 * readable only through a udev grant. The question therefore has one honest
 * answer: is the device present, and can this account open it?
 *
 * The device is looked up by its own identity rather than by a name a rule
 * chose, because a symlink is not a contract — another rule can claim the same
 * name, and one here did: `g9n9n` ended up pointing at the empty evdev node
 * rather than the report device, so the plugin read bytes it could not decode.
 * Identity comes from the firmware and cannot be taken by someone else.
 */
import { needs, READY, type AccessState } from '../backend.ts'
import { presenceOf } from '../../core/access-flow.ts'
import { discover } from './devices.ts'

/**
 * The rule that grants access.
 *
 * Two matches, for the two ways this remote is registered:
 *
 * - by its own vendor and product ids, which is the ordinary case;
 * - by name, for a registration that reported all-zero PnP ids. The device is
 *   still this model — discovery accepts it on address and name — but a rule
 *   matched on ids alone would leave its node root-only, and the fix that
 *   makes it discoverable would then fail at "present but unreadable".
 *
 * Both are tagged for the login session, so the account needs no group
 * membership. No `SYMLINK`: the plugin finds the device by identity, so a name
 * here would add a second thing that can go wrong.
 */
export const KEYS_RULE = [
  'SUBSYSTEM=="hidraw", ATTRS{id/vendor}=="18d1", ATTRS{id/product}=="9450",',
  '  TAG+="uaccess"',
  'SUBSYSTEM=="hidraw", ATTRS{name}=="Chromecast Remote", TAG+="uaccess"',
].join('\n')

/** The exact shell lines the settings page offers to copy. */
export const KEYS_COMMAND = [
  "sudo tee /etc/udev/rules.d/70-g9n9n-remote.rules >/dev/null <<'RULE'",
  KEYS_RULE,
  'RULE',
  'sudo udevadm control --reload-rules',
  'sudo udevadm trigger --subsystem-match=hidraw',
].join('\n')

/**
 * Ask about one remote, or about the situation when none is chosen yet.
 *
 * Presence, choice and permission have three different remedies, so they are
 * reported apart: no remote means pairing, several remotes means choosing, and
 * an unreadable one means the udev rule.
 * @param address - the chosen remote, when the page has one.
 * @returns the access state for this platform.
 */
export async function probeAccess(address?: string | null): Promise<AccessState> {
  const presence = presenceOf(discover(), address)
  if (presence.kind !== 'chosen') return presence.state
  const path = presence.remote.path
  const { access, constants } = await import('node:fs/promises')
  try {
    await access(path, constants.R_OK)
    return READY
  } catch {
    return needs(`${path} is present but this account cannot read it`, [
      { label: 'Run this once, then press “Check again”.', command: KEYS_COMMAND },
    ])
  }
}
