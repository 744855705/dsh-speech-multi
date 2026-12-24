/**
 * The macOS backend.
 *
 * Same shape as every other platform: one `create()` returning a `Backend`,
 * assembled from the transport modules and the permission probe. Nothing above
 * this directory knows that CoreBluetooth and IOHID are involved, and nothing
 * here knows what an ATVV frame or a consumer usage code is — the protocol lives
 * in `host/devices/`, which both platforms share byte for byte.
 *
 * Both transports run through one Swift helper (`helper/main.swift`), because
 * neither API is callable from Node. The helper forwards bytes; this layer owns
 * everything else.
 */
import type { Backend, KeyTransport, Remote, VoiceTransport } from '../backend.ts'
import { probeAccess } from './access.ts'
import { discover, firmwareAt, resolveAddress } from './devices.ts'
import { openKeys } from './keys.ts'
import { describe as describeMediaKeys } from './media-keys.ts'
import { openAtvv } from './voice.ts'
import { resolveRemotePeripheral } from './helper-process.ts'

/**
 * Build the backend.
 * @param platform - the platform name, echoed back for diagnostics.
 * @returns the backend the host drives.
 */
export async function create(platform: string): Promise<Backend> {
  return {
    platform,
    openVoice: async (address, handlers): Promise<VoiceTransport> => {
      // CoreBluetooth identifies a peripheral by a per-host UUID. Resolve the
      // selected address through the IOHID device before opening the link, and
      // make the helper bind that exact peripheral rather than another candidate.
      const peripheral = await resolveRemotePeripheral(address)
      return openAtvv(address, peripheral, handlers)
    },
    openKeys: (address, handlers): Promise<KeyTransport> => openKeys(address, handlers),
    access: (address, options) => probeAccess(address, options),
    mediaKeys: { describe: describeMediaKeys },
    // The firmware decides which profile the voice session assumes; the HID node
    // is the only place on this platform that reports it without a connection.
    firmware: (address): Promise<string | null> => firmwareAt(address),
    // Discovery asks the system, which takes a fraction of a second: it answers
    // through the contract's asynchronous half rather than blocking the host.
    list: (options): Promise<Remote[]> => discover(options),
    choose: (chosen): Promise<string | null> => resolveAddress(chosen),
  }
}
