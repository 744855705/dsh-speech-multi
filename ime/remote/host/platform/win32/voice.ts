/**
 * The remote's microphone over WinRT GATT.
 *
 * The helper forwards notification bytes and writes commands; everything about
 * ATVV framing and the voice state machine remains in the shared layers.
 */
import type { RemoteFrameSource, VoiceTransport } from '../backend.ts'
import { createFrameDedupe } from '../../core/link/frame-dedupe.ts'
import { startHelper } from './helper-process.ts'
import type { AddressBindings } from './binding-store.ts'

/**
 * Open the ATVV endpoints for one remote.
 * @param address - the selected remote's Bluetooth address.
 * @param handlers - receives every notification, audio and control alike.
 * @param bindings - shared store that lets the key path follow this GATT link.
 * @returns the open voice session.
 */
export async function openVoice(
  address: string,
  handlers: { onFrame: (data: Uint8Array, source?: RemoteFrameSource) => void },
  bindings?: AddressBindings,
): Promise<VoiceTransport> {
  let live = true
  const dedupe = createFrameDedupe()
  const generation = bindings?.begin(address)
  const helper = await startHelper(
    'voice',
    [address],
    message => {
      if (message.event === 'bound' && typeof message.handle === 'number') {
        if (bindings !== undefined && generation !== undefined)
          bindings.publish(address, message.handle, generation)
        return
      }
      if (message.event !== 'frame' || typeof message.data !== 'string') return
      if (!dedupe.accept(message.channel ?? '', message.data)) return
      handlers.onFrame(
        new Uint8Array(Buffer.from(message.data, 'hex')),
        message.channel === undefined
          ? { address, channel: 'win32-gatt' }
          : { address, channel: `win32-${message.channel}` },
      )
    },
    () => {
      live = false
      if (bindings !== undefined && generation !== undefined) bindings.forget(address, generation)
    },
  )
  return {
    write(data: Uint8Array): boolean {
      if (!live) return false
      return helper.send(`write ${Buffer.from(data).toString('hex')}`)
    },
    ended: helper.ended,
    close(): void {
      live = false
      if (bindings !== undefined && generation !== undefined) bindings.forget(address, generation)
      helper.stop()
    },
  }
}
