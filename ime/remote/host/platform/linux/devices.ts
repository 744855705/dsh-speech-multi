/**
 * The remotes this machine has seen.
 *
 * A remote reaches the host twice — once as a Bluetooth device carrying its
 * microphone, once as a raw report device carrying its keys — and the two are
 * joined by the address the firmware reports. That address is also what tells
 * two identical remotes apart: the product id is the same on every unit, so a
 * plugin bound to it would mix the keys of one into the speech of another.
 *
 * Discovery reads the kernel's own view rather than asking the user to type an
 * address, because the kernel already has it and typing a colon-separated
 * string is a worse interface than picking a row.
 */
import { readdirSync, readFileSync } from 'node:fs'
import { normalizeAddress } from '../../core/address.ts'
import { dedupeByAddress, pickRemote } from '../../core/discovery.ts'

/** The remote's ids, as sysfs prints them in `HID_ID`. */
export const HID_ID = '0005:000018D1:00009450'

/**
 * The ids the kernel prints when a Bluetooth HID registration carried no PnP id.
 *
 * Seen on a real remote: one HOGP re-registration reported
 * `0005:00000000:00000000` while the address and the name were still correct.
 * A device with all-zero vendor and product ids is therefore not another model;
 * it is this one, described badly by that registration.
 */
const PLACEHOLDER_ID = /^[0-9a-fA-F]{4}:0+:0+$/u

/** The model's name, as the firmware reports it. */
const MODEL_NAME = /chromecast/iu

/** Where sysfs publishes the raw report devices. */
const HIDRAW_ROOT = '/sys/class/hidraw'

/** One remote that is currently connected. */
export interface Discovered {
  /** Bluetooth address, upper-case with colons. */
  readonly address: string
  /** The name the device reports, for a person to recognise. */
  readonly name: string
  /** The sysfs node carrying its reports. */
  readonly path: string
}

/**
 * Read one hidraw device's identity.
 * @param entry - the directory name under the hidraw class.
 * @returns the identity, or null when it is not a remote.
 */
/**
 * Read one device's identity from its uevent text.
 *
 * Pure, because the interesting cases are exactly the ones a machine without the
 * remote cannot produce: a HID_UNIQ written without separators, in lower case,
 * with dashes, or a device whose ids are not this remote's.
 * @param entry - the hidraw directory name, which is also the node name.
 * @param text - the uevent file's contents.
 * @returns the device, or null when it is not this remote.
 */
export function identityFrom(entry: string, text: string): Discovered | null {
  const id = /^HID_ID=(.+)$/m.exec(text)?.[1]?.trim() ?? ''
  // The address the microphone side knows the remote by, and the only field that
  // differs between two units of the same model. sysfs writes it in whatever
  // style the kernel chose, so it is normalised here once rather than compared
  // literally everywhere else.
  const address = normalizeAddress(/^HID_UNIQ=(.+)$/m.exec(text)?.[1]?.trim() ?? '')
  if (address === null) return null
  const name = /^HID_NAME=(.+)$/m.exec(text)?.[1]?.trim() ?? ''
  // The normal path is the model's own ids. The fallback is a registration that
  // declared none at all: then the address has to parse *and* the name has to be
  // this model's. A device with different ids is never accepted however it is
  // named, which is what keeps another Bluetooth keyboard out of the list; and a
  // zero id with another name is refused, so a stranger cannot ride in on the
  // fallback either.
  const known = id === HID_ID || (PLACEHOLDER_ID.test(id) && MODEL_NAME.test(name))
  if (!known) return null
  return { address, name: name === '' ? 'Chromecast Remote' : name, path: `/dev/${entry}` }
}

/**
 * Read one hidraw entry's identity from the filesystem.
 * @param entry - the directory name under the hidraw class.
 * @returns the identity, or null when it is not a remote.
 */
function identityOf(entry: string): Discovered | null {
  let text: string
  try {
    text = readFileSync(`${HIDRAW_ROOT}/${entry}/device/uevent`, 'utf8')
  } catch {
    return null
  }
  return identityFrom(entry, text)
}

/**
 * Every remote currently connected.
 *
 * A remote that reconnects can be given a different node number, so the same
 * address may appear twice during a handover; the first is kept and the rest
 * ignored, because they are the same remote.
 * @returns the remotes, in the order the kernel lists them.
 */
export function discover(): Discovered[] {
  let entries: string[]
  try {
    entries = readdirSync(HIDRAW_ROOT)
  } catch {
    return []
  }
  const found: Discovered[] = []
  for (const entry of entries) {
    const device = identityOf(entry)
    if (device === null) continue
    found.push(device)
  }
  return dedupeByAddress(found)
}

/**
 * The node for one remote.
 * @param address - its Bluetooth address.
 * @returns the device path, or null when it is not connected.
 */
export function deviceAt(address: string): Discovered | null {
  // A caller that forgot the argument should see "not connected", not a crash
  // inside a method call: the message it would produce names the wrong problem.
  const wanted = normalizeAddress(address)
  if (wanted === null) return null
  return discover().find(device => device.address === wanted) ?? null
}

/**
 * Which remote to use when the user has not chosen one.
 *
 * One connected remote is unambiguous, so it is adopted without asking: making
 * the user open a settings page to select the only possibility would be a
 * question with one answer. Two or more is a real choice, and guessing would
 * silently drive the wrong device.
 * @param chosen - the address last selected, if any.
 * @returns the address to use, or null when a choice is needed.
 */
export function resolveAddress(chosen: string | null | undefined): string | null {
  return pickRemote(chosen, discover())
}
