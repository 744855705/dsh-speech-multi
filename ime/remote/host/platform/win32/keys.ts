/**
 * The remote's keys: direct HID for the ordinary batches, BthPort ETW for the
 * 26.2/A0 batch whose eight-byte report Windows drops before user-mode HID.
 *
 * The helper picks the path from the firmware string. HID reports come from the
 * selected device node; the ETW path accepts only the malformed eight-byte
 * index snapshot that no other batch sends. Both feed the same shared decoder.
 */
import type { KeyTransport, RemoteFrameSource } from '../backend.ts'
import { readWindowsFirmware, startHelper } from './helper-process.ts'

/** The reads a test replaces; production uses the helper and the shared bindings. */
export interface KeyDeps {
  readonly firmware?: (address: string) => Promise<string | null>
  readonly waitForBinding?: (address: string) => Promise<number | null>
}

/**
 * Turn one raw ATT notification into the report shape the shared decoder reads.
 *
 * The 26.2/A0 batch sends `index,0,0,0,0,0,0,0` without a report id. A two-byte
 * index report and a report carrying `01 index 00` also occur on G9N9N units.
 * Prefixing the report id makes each of those a report-1 body that `keysOf`
 * already decodes; anything else is passed through untouched.
 * @param data - the notification payload from ETW.
 * @returns a report the shared decoder understands.
 */
export function reportForDecoder(data: Uint8Array): Uint8Array {
  if (data.length === 8 && data[0] !== undefined) {
    let onlyFirst = true
    for (let index = 1; index < data.length; index += 1) {
      if (data[index] !== 0) onlyFirst = false
    }
    if (onlyFirst) return Uint8Array.from([0x01, data[0] ?? 0, 0x00])
  }
  if (data.length === 1) return Uint8Array.from([0x01, data[0] ?? 0, 0x00])
  if (data.length === 2) return Uint8Array.from([0x01, data[0] ?? 0, data[1] ?? 0])
  return data
}

/**
 * Open the ETW key stream for one remote.
 * @param address - the selected remote's Bluetooth address.
 * @param handlers - receives each report, tagged with the address that produced
 *   it and the path that ended up carrying the keys.
 * @param deps - firmware and address-binding sources, replaceable in tests.
 * @returns the open key session.
 */
export async function openKeys(
  address: string,
  handlers: {
    onReport: (data: Uint8Array, source?: RemoteFrameSource) => void
    onPath?: (path: 'hid' | 'log' | 'etw') => void
    onSilent?: (reason: string) => void
  },
  deps: KeyDeps = {},
): Promise<KeyTransport> {
  const firmware = await (deps.firmware ?? readWindowsFirmware)(address)
  if (firmware === null) {
    throw new Error('the remote’s firmware could not be read; wake the remote and retry')
  }
  let args: string[]
  if (firmware.startsWith('26.2')) {
    const handle = await (deps.waitForBinding ?? (async () => null))(address)
    if (handle === null) {
      throw new Error(
        'Windows could not match the selected 26.2 remote’s Bluetooth link; wake the remote and retry',
      )
    }
    args = [address, 'etw', String(handle)]
  } else {
    args = [address, 'hid']
  }
  let announced = false
  const helper = await startHelper('keys', args, message => {
    if (message.event !== 'report' || typeof message.data !== 'string') return
    try {
      const raw = Uint8Array.from(Buffer.from(message.data, 'hex'))
      const hid = message.channel === 'hid'
      if (!announced) {
        announced = true
        handlers.onPath?.(hid ? 'hid' : 'etw')
      }
      handlers.onReport(reportForDecoder(raw), {
        address,
        channel: hid ? 'win32-hid' : 'win32-etw',
      })
    } catch {
      /* malformed hex is ignored rather than inventing a key */
    }
  })
  return {
    path: `win32:${address}`,
    ended: helper.ended,
    close(): void {
      helper.stop()
    },
  }
}
