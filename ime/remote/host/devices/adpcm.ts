/**
 * IMA-ADPCM, the codec the remote streams.
 *
 * The remote encodes high nibble first, and the decoder state crosses BLE
 * frame boundaries: a frame that starts a new stream must reset, one that
 * continues must carry the predictor forward or the audio turns to noise.
 */

/** Step sizes indexed by the running step index. */
const STEP_TABLE = [
  7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73,
  80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494,
  544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499,
  2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487,
  12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
]

/** Step-index deltas indexed by the low three bits of a nibble. */
const INDEX_TABLE = [-1, -1, -1, -1, 2, 4, 6, 8]

/** Running decoder state. */
export class AdpcmDecoder {
  private predictor = 0
  private stepIndex = 0

  /**
   * Reset the state, as the remote's sync frame asks.
   * @param predictor - initial sample value.
   * @param stepIndex - initial step index.
   */
  reset(predictor = 0, stepIndex = 0): void {
    this.predictor = Math.max(-32_768, Math.min(32_767, predictor))
    this.stepIndex = Math.max(0, Math.min(88, stepIndex))
  }

  /**
   * Decode one frame of nibbles.
   * @param data - encoded bytes, high nibble first.
   * @returns the decoded samples.
   */
  decode(data: Uint8Array): Int16Array {
    const out = new Int16Array(data.length * 2)
    let at = 0
    for (const byte of data) {
      out[at++] = this.nibble(byte >> 4)
      out[at++] = this.nibble(byte & 0x0f)
    }
    return out
  }

  /**
   * Decode one nibble against the running state.
   * @param nibble - four-bit code.
   * @returns the reconstructed sample.
   */
  private nibble(nibble: number): number {
    const step = STEP_TABLE[this.stepIndex] ?? 0
    let difference = step >> 3
    if ((nibble & 1) !== 0) difference += step >> 2
    if ((nibble & 2) !== 0) difference += step >> 1
    if ((nibble & 4) !== 0) difference += step
    this.predictor += (nibble & 8) !== 0 ? -difference : difference
    this.predictor = Math.max(-32_768, Math.min(32_767, this.predictor))
    this.stepIndex = Math.max(0, Math.min(88, this.stepIndex + (INDEX_TABLE[nibble & 7] ?? 0)))
    return this.predictor
  }
}

/**
 * Collect encoded bytes into whatever chunks the decoder can consume.
 *
 * The negotiated frame size is not the notification size: this remote announces
 * 247-byte frames and then sends 128 bytes per notification, so slicing on the
 * announced value would cut through a sample pair and produce noise. The
 * encoder is a continuous nibble stream, so any even-sized chunk decodes
 * correctly; the announced size is used only as an upper bound, never as an
 * alignment requirement.
 */
export class FrameAccumulator {
  private pending: number[] = []

  /**
   * Feed one notification.
   * @param data - encoded bytes.
   * @param frameSize - announced bytes per frame; only bounds one chunk.
   * @returns the chunks that can be decoded now.
   */
  append(data: Uint8Array, frameSize: number): Uint8Array[] {
    if (frameSize < 1 || frameSize > 512) return []
    for (const byte of data) this.pending.push(byte)
    const chunks: Uint8Array[] = []
    // Whole notifications are the natural unit; draining only what arrived keeps
    // the stream continuous instead of splitting it on an unrelated boundary.
    while (this.pending.length >= 2) {
      const take = Math.min(this.pending.length - (this.pending.length % 2), frameSize * 2)
      if (take < 2) break
      chunks.push(Uint8Array.from(this.pending.splice(0, take)))
    }
    return chunks
  }

  /** Drop any partial frame, as the start of a new stream requires. */
  reset(): void {
    this.pending = []
  }

  /** @returns how many bytes are waiting for the rest of their frame. */
  get pendingBytes(): number {
    return this.pending.length
  }
}
