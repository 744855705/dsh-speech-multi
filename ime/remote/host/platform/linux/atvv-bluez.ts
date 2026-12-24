/**
 * BlueZ transport: the remote's microphone over D-Bus.
 *
 * The platform-specific part is one Python process and the conversation it owns
 * (`./bluez-driver.ts`). Everything around that process — spawning it, waiting for
 * `ready`, framing its output, the exit guard, the polite stop — is the same
 * lifecycle macOS uses, so it comes from `core/link/child-transport.ts`.
 *
 * Nothing here knows what an ATVV frame means: notifications are forwarded
 * untouched, and classification happens where it can be tested.
 */
import type { RemoteFrameSource, VoiceTransport } from '../backend.ts'
import { startChildTransport } from '../../core/link/child-transport.ts'
import { createFrameDedupe } from '../../core/link/frame-dedupe.ts'
import { ATVV } from '../../devices/atvv.ts'
import { BLUEZ_DRIVER } from './bluez-driver.ts'

/**
 * How long the helper may take before the attempt is called a failure.
 *
 * Generous enough for a cold D-Bus and a slow remote, short enough that a wedged
 * helper is retried instead of being waited on forever.
 */
const READY_TIMEOUT_MS = 15_000

/**
 * Open the remote's ATVV endpoints.
 * @param address - Bluetooth device address.
 * @param handlers - callbacks for control and audio frames.
 * @returns the session, or an error describing why it could not open.
 */
export async function openAtvv(
  address: string,
  { onFrame }: { onFrame: (data: Uint8Array, source?: RemoteFrameSource) => void },
): Promise<VoiceTransport> {
  // The identifiers are substituted in rather than written into the driver, so
  // the protocol has one definition in this repository instead of a copy inside
  // the Python string.
  const uuids = [ATVV.service, ATVV.transmit, ATVV.audio, ATVV.control]
    .map(uuid => `'${uuid}'`)
    .join(', ')
  const source = BLUEZ_DRIVER.replace('__UUIDS__', `(${uuids})`)

  // A notification the stack delivered twice is dropped per handle here, where
  // the rule is testable, rather than inside the driver.
  const dedupe = createFrameDedupe()
  const python = process.env.DSH_SPEECH_IME_PYTHON?.trim() || 'python3'
  const child = await startChildTransport({
    command: python,
    args: ['-c', source, address],
    label: 'the BlueZ driver',
    readyTimeoutMs: READY_TIMEOUT_MS,
    quitCommand: 'quit',
    onMessage: message => {
      if (message.event !== 'frame' || typeof message.data !== 'string') return
      if (!dedupe.accept(message.channel ?? '', message.data)) return
      const source: RemoteFrameSource | undefined = typeof message.address === 'string' && message.address.length > 0
        ? {
            address: message.address,
            ...(message.channel === undefined ? {} : { channel: message.channel }),
          }
        : undefined
      onFrame(new Uint8Array(Buffer.from(message.data, 'hex')), source)
    },
  })

  return {
    write(data: Uint8Array): boolean {
      return child.send(`write ${Buffer.from(data).toString('hex')}`)
    },
    ended: child.ended,
    close(): void {
      child.stop()
    },
  }
}
