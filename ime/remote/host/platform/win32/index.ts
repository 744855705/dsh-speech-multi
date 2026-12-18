/**
 * The Windows backend.
 *
 * Same shape as every other platform: one create() returning a Backend. The
 * helper owns the OS calls (WinRT GATT, BthPort ETW, SetupAPI); the shared core
 * owns every protocol decision and every retry.
 */
import type { Backend, KeyTransport, Remote, VoiceTransport } from '../backend.ts'
import { probeAccess } from './access.ts'
import { AddressBindings } from './binding-store.ts'
import { discover, resolveAddress } from './devices.ts'
import { readWindowsFirmware } from './helper-process.ts'
import { openKeys } from './keys.ts'
import { openVoice } from './voice.ts'

export async function create(platform: string): Promise<Backend> {
  const bindings = new AddressBindings()
  return {
    platform,
    openVoice: (address, handlers): Promise<VoiceTransport> =>
      openVoice(address, handlers, bindings),
    openKeys: (address, handlers): Promise<KeyTransport> =>
      openKeys(address, handlers, { waitForBinding: address => bindings.wait(address) }),
    access: address => probeAccess(address),
    list: (): Promise<Remote[]> => discover(),
    choose: chosen => resolveAddress(chosen),
    firmware: address => readWindowsFirmware(address),
  }
}
