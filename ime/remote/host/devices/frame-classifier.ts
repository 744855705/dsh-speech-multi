/**
 * Telling audio frames from control frames.
 *
 * The remote sends both over the same GATT object, and an ADPCM payload may
 * begin with any byte value — including the opcode a control frame would use.
 * Length is the only reliable discriminator: the negotiated audio frame is
 * hundreds of bytes, while every control frame the protocol defines fits in
 * fourteen. The frame size therefore has to be known before the first audio
 * frame arrives, which is exactly what the capability reply provides.
 */

/** Longest control frame this protocol defines, in bytes. */
export const MAX_CONTROL_BYTES = 14

/** Which stream a notification belongs to. */
export type FrameKind = 'control' | 'audio' | 'unknown'

/**
 * Classify one notification.
 * @param data - the notification body.
 * @param frameSize - negotiated audio frame size, or null before the reply.
 * @returns which stream it belongs to.
 */
export function classifyFrame(data: Uint8Array, frameSize: number | null): FrameKind {
  if (data.length === 0) return 'unknown'
  // Before the capability reply there is no audio to confuse anything with:
  // the only frame expected is short, and treating a long one as audio is the
  // safe reading because the decoder will drop it until a size is known.
  const limit = frameSize === null ? MAX_CONTROL_BYTES : Math.min(frameSize, MAX_CONTROL_BYTES)
  return data.length <= limit ? 'control' : 'audio'
}
