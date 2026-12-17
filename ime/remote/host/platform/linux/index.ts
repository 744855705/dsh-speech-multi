/**
 * The Linux backend.
 *
 * Two transports and one permission probe, assembled into the shape the host
 * expects. Nothing outside this directory is aware of BlueZ, hidraw or udev.
 */
import type { Backend, Remote } from '../backend.ts'
import { openAtvv } from './atvv-bluez.ts'
import { openReports } from './hidraw.ts'
import { probeAccess } from './access.ts'
import { discover, resolveAddress } from './devices.ts'

/**
 * Build the backend.
 * @param platform - the platform name, echoed back for diagnostics.
 * @returns the backend the host drives.
 */
export async function create(platform: string): Promise<Backend> {
  return {
    platform,
    openVoice: (address, handlers) => openAtvv(address, handlers),
    openKeys: (address, handlers) => openReports(address, handlers),
    access: address => probeAccess(address),
    list: (): Remote[] => discover(),
    choose: chosen => resolveAddress(chosen),
  }
}
