/**
 * The remotes this Mac can see.
 *
 * A remote reaches this host twice — once as a Bluetooth device carrying its
 * microphone, once as a raw report device carrying its keys — and the two are
 * joined by the address the firmware reports. That address is also what tells
 * two identical remotes apart: every unit shares the model's vendor and product
 * ids, so a plugin bound to those alone would mix the keys of one into the
 * speech of another.
 *
 * Where the answer comes from is the platform's business, and this is where
 * macOS differs from Linux. Linux reads the kernel's hidraw class, which already
 * holds the identity and the node. macOS exposes no such file: a BLE HID device
 * belongs to `bluetoothd`, and the system's own view is the only one this
 * process can read without a native helper. `system_profiler` prints that view
 * as JSON and answers in a fraction of a second, so it is asked on demand.
 *
 * The system's report is parsed by a pure function so the matching itself can be
 * tested: a test that needed a paired remote would only ever run on one machine.
 *
 * The Bluetooth list is not always enough. A registration can carry no PnP
 * record at all (the 26.2/A0 batch does), and then the entry has an address and
 * nothing to match on. The same remote's HID node still reports the model ids,
 * its address and `kBTFirmwareRevisionKey`, so the missing PnP record is
 * answered from there: the ids prove the model, the firmware proves this host
 * has measured what the remote will do.
 *
 * The probe is asynchronous and its answer is reused for a few seconds. The
 * command measures about 200 ms here, and it used to run synchronously on every
 * settings-page open: that blocked the event loop, and with it every key frame
 * and audio packet the host was in the middle of handling.
 */
import { execFile } from 'node:child_process'
import { normalizeAddress } from '../../core/address.ts'
import { dedupeByAddress, pickRemote } from '../../core/discovery.ts'

/** The model's ids, as the system reports them. */
export const VENDOR_ID = '0x18d1'
export const PRODUCT_ID = '0x9450'

/** What a person sees when the firmware reports no name. */
export const FALLBACK_NAME = 'Chromecast Remote'

/** The model ids as the IO registry prints them — decimal numbers, not strings. */
const VENDOR_NUMBER = Number.parseInt(VENDOR_ID, 16)
const PRODUCT_NUMBER = Number.parseInt(PRODUCT_ID, 16)

/**
 * Firmwares this host has measured, by the name the HID node reports.
 *
 * Only used when a registration carried no PnP ids: an id-carrying entry is
 * still matched by its ids alone, whatever firmware it runs. Listing a firmware
 * here is a measurement, not a formality — the 26.2/A0 batch closes a press at
 * 60 s unless the host keeps it alive, and an unmeasured firmware must not
 * inherit those assumptions.
 */
export const KNOWN_FIRMWARES: readonly string[] = ['26.2']

/**
 * How long a discovery answer stays usable.
 *
 * Long enough that the settings page's several reads in one open cost one probe,
 * short enough that plugging a remote in is noticed without a restart. Discovery
 * is also the thing a user waits for when they press "Check again", which asks
 * for a fresh answer explicitly.
 */
export const DISCOVERY_TTL_MS = 5_000

/** One remote that is currently connected. */
export interface Discovered {
  /** Bluetooth address, upper-case with colons. */
  readonly address: string
  /** The name the device reports, for a person to recognise. */
  readonly name: string
  /** The device that carries its reports; on macOS the address is the handle. */
  readonly path: string
  /** The firmware the HID node reports, when discovery had to read it. */
  readonly firmware?: string
}

/**
 * Normalise an address printed by the system.
 * @param raw - the address as reported.
 * @returns the canonical upper-case colon form, or null when unusable.
 */
export function canonical(raw: unknown): string | null {
  // One implementation lives in core; this name is what the platform's callers
  // and tests already use.
  return normalizeAddress(typeof raw === 'string' ? raw : null)
}

/** One HID node, as the IO registry prints it. */
export interface HidNode {
  /** The Bluetooth address the node belongs to, canonical form. */
  readonly address: string
  /** `VendorID`, as a number. */
  readonly vendorId: number
  /** `ProductID`, as a number. */
  readonly productId: number
  /** `kBTFirmwareRevisionKey`, or null when the node does not carry one. */
  readonly firmware: string | null
}

/** One property line of the registry's text form: `"Key" = value`. */
const PROPERTY = /"([^"]+)"\s*=\s*(.+)$/u

/** The properties a node has to carry to be worth matching against. */
const WANTED = new Set(['VendorID', 'ProductID', 'DeviceAddress', 'kBTFirmwareRevisionKey'])

/**
 * Pick the HID nodes out of one `ioreg` dump.
 *
 * The registry prints a tree, one `+-o` entry per node, each followed by its
 * properties. Only the four properties matching needs are read, and only nodes
 * that carry an address are kept: a child node inherits the tree but not the
 * identity.
 * @param text - the registry's text output.
 * @returns every node that names a model, an address and a firmware.
 */
export function hidNodesFrom(text: unknown): HidNode[] {
  if (typeof text !== 'string' || text === '') return []
  const nodes: HidNode[] = []
  let properties: Record<string, string> = {}
  const flush = (): void => {
    const address = canonical(properties.DeviceAddress)
    const vendorId = Number.parseInt(properties.VendorID ?? '', 10)
    const productId = Number.parseInt(properties.ProductID ?? '', 10)
    if (address !== null && Number.isInteger(vendorId) && Number.isInteger(productId)) {
      const firmware = properties.kBTFirmwareRevisionKey
      nodes.push({
        address,
        vendorId,
        productId,
        firmware: firmware === undefined || firmware === '' ? null : firmware,
      })
    }
    properties = {}
  }
  for (const line of text.split('\n')) {
    if (line.includes('+-o ')) {
      flush()
      continue
    }
    const match = PROPERTY.exec(line)
    if (match === null || !WANTED.has(match[1] as string)) continue
    const raw = (match[2] as string).trim()
    properties[match[1] as string] =
      raw.startsWith('"') && raw.endsWith('"') ? raw.slice(1, -1) : raw
  }
  flush()
  return nodes
}

/**
 * Pick the remotes out of one `system_profiler` report.
 *
 * A remote that reconnects can be listed twice during a handover, so an address
 * is kept once: the two entries are the same remote.
 * An entry whose registration carried no PnP ids has nothing to match on by
 * itself; it is accepted only when the HID node at the same address names this
 * model and a firmware this host has measured.
 * @param report - the parsed JSON the system printed.
 * @param hid - the HID nodes, when discovery had to read them.
 * @returns every connected remote, in the order the system listed them.
 */
export function remotesFrom(report: unknown, hid: readonly HidNode[] = []): Discovered[] {
  const controllers = (report as { SPBluetoothDataType?: unknown } | null)?.SPBluetoothDataType
  if (!Array.isArray(controllers)) return []
  const nodes = new Map(hid.map(node => [node.address, node]))
  const found: Discovered[] = []
  for (const controller of controllers) {
    const connected = (controller as { device_connected?: unknown } | null)?.device_connected
    if (!Array.isArray(connected)) continue
    for (const entry of connected) {
      if (entry === null || typeof entry !== 'object') continue
      for (const [name, info] of Object.entries(entry as Record<string, unknown>)) {
        if (info === null || typeof info !== 'object') continue
        const device = info as Record<string, unknown>
        const address = canonical(device.device_address)
        if (address === null) continue
        // Identity, not the name: a name is something a user can change and
        // another device can share, so it is not a contract.
        const vendorId = String(device.device_vendorID ?? '').toLowerCase()
        const productId = String(device.device_productID ?? '').toLowerCase()
        if (vendorId === VENDOR_ID && productId === PRODUCT_ID) {
          // macOS hands out no hidraw-style node: the address is what every later
          // call is made with, so that is the handle the settings page reports.
          found.push({ address, name: name || FALLBACK_NAME, path: address })
          continue
        }
        // A registration that reported no PnP ids at all (the 26.2/A0 batch) is
        // not another model by default: it is a remote whose ids are missing, and
        // the HID node at the same address is what can still prove the model and
        // say which firmware has to be expected.
        if (vendorId !== '' || productId !== '') continue
        const node = nodes.get(address)
        if (
          node === undefined ||
          node.vendorId !== VENDOR_NUMBER ||
          node.productId !== PRODUCT_NUMBER
        )
          continue
        if (node.firmware === null || !KNOWN_FIRMWARES.includes(node.firmware)) continue
        found.push({ address, name: name || FALLBACK_NAME, path: address, firmware: node.firmware })
      }
    }
  }
  // A reconnect can list the same remote twice; the shared rule keeps it once.
  return dedupeByAddress(found)
}

/**
 * Ask the system which Bluetooth devices are connected, without blocking.
 * @param timeoutMs - how long the system may take to answer.
 * @returns the parsed report, or null when the system could not be asked.
 */
function readReport(timeoutMs: number): Promise<unknown> {
  return new Promise(resolve => {
    execFile(
      'system_profiler',
      ['SPBluetoothDataType', '-json'],
      { encoding: 'utf8', timeout: timeoutMs },
      (_error, stdout) => {
        try {
          resolve(JSON.parse(stdout))
        } catch {
          // "Nothing found" is the honest answer when the system will not say;
          // a probe that failed must not paint its own output over the plugin log.
          resolve(null)
        }
      },
    )
  })
}

/** How long the system may take to answer a discovery probe. */
const DISCOVERY_TIMEOUT_MS = 10_000

/**
 * Ask the IO registry which HID nodes exist, without blocking.
 *
 * Only asked when the Bluetooth list holds an entry with no PnP record: `ioreg`
 * walks every node on the machine and costs more than the Bluetooth probe that
 * answers the question on its own for every other remote.
 * @param timeoutMs - how long the registry may take to answer.
 * @returns the nodes that name a model, an address and a firmware.
 */
function readHidNodes(timeoutMs: number): Promise<HidNode[]> {
  return new Promise(resolve => {
    execFile(
      'ioreg',
      ['-r', '-c', 'IOHIDDevice', '-l', '-w', '0'],
      { encoding: 'utf8', timeout: timeoutMs, maxBuffer: 8 * 1024 * 1024 },
      (_error, stdout) => {
        resolve(hidNodesFrom(stdout))
      },
    )
  })
}

/**
 * Whether any connected entry arrived without PnP ids.
 *
 * This is the only case a HID node can answer, so it is the only case worth the
 * second probe.
 * @param report - the parsed JSON the system printed.
 * @returns true when the Bluetooth list alone cannot decide.
 */
function needsHid(report: unknown): boolean {
  const controllers = (report as { SPBluetoothDataType?: unknown } | null)?.SPBluetoothDataType
  if (!Array.isArray(controllers)) return false
  for (const controller of controllers) {
    const connected = (controller as { device_connected?: unknown } | null)?.device_connected
    if (!Array.isArray(connected)) continue
    for (const entry of connected) {
      if (entry === null || typeof entry !== 'object') continue
      for (const info of Object.values(entry as Record<string, unknown>)) {
        if (info === null || typeof info !== 'object') continue
        const device = info as Record<string, unknown>
        if (device.device_vendorID === undefined && device.device_productID === undefined)
          return true
      }
    }
  }
  return false
}

/** A cached discovery answer and when it was taken. */
let cached: { value: Discovered[]; at: number } | null = null

/**
 * Every remote currently connected.
 * @param options - `fresh` skips the cache, for a user who just pressed "Check again".
 * @returns the remotes, in the order the system lists them.
 */
export async function discover(options: { fresh?: boolean } = {}): Promise<Discovered[]> {
  const now = Date.now()
  if (options.fresh !== true && cached !== null && now - cached.at < DISCOVERY_TTL_MS) {
    return cached.value
  }
  const report = await readReport(DISCOVERY_TIMEOUT_MS)
  const value = remotesFrom(
    report,
    needsHid(report) ? await readHidNodes(DISCOVERY_TIMEOUT_MS) : [],
  )
  cached = { value, at: now }
  return value
}

/**
 * Forget the cached answer; used by tests and when a choice has to be re-checked.
 */
export function forgetDiscoveryCache(): void {
  cached = null
}

/**
 * The firmware the HID node for one address reports.
 *
 * Asked once per connection, not on every settings-page read: the profile it
 * selects is what the voice state machine then assumes for the whole session.
 * @param address - the remote's Bluetooth address.
 * @returns the firmware string, or null when the system cannot say.
 */
export async function firmwareAt(address: string): Promise<string | null> {
  const wanted = canonical(address)
  if (wanted === null) return null
  const nodes = await readHidNodes(DISCOVERY_TIMEOUT_MS)
  return nodes.find(node => node.address === wanted)?.firmware ?? null
}

/**
 * Which remote to use when the user has not chosen one.
 *
 * One connected remote is unambiguous, so it is adopted without asking: making
 * the user open a settings page to select the only possibility would be a
 * question with one answer. Two or more is a real choice, and guessing would
 * silently drive the wrong device.
 * @param chosen - the address last selected, if any.
 * @param available - the remotes on hand; defaults to asking the system.
 * @returns the address to use, or null when a choice is needed.
 */
export async function resolveAddress(
  chosen: string | null | undefined,
  available?: readonly Discovered[],
): Promise<string | null> {
  const remotes = available ?? (await discover())
  return pickRemote(chosen, remotes)
}
