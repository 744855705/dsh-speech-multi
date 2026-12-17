/**
 * Optional trailing-silence auto-stop for the IME.
 *
 * The recorder appends PCM to its WAV while recording. This small detector looks at complete
 * 20 ms frames of that growing stream and asks the session to stop once speech has been heard and
 * a quiet tail follows. It is deliberately conservative: silence before any speech never stops,
 * and an absolute floor keeps a silent room from ending a recording immediately.
 */

/** Detector tuning. */
export interface AutoStopOptions {
  /** Recording rate; the recorder always negotiates 16 kHz. */
  readonly sampleRate?: number | undefined
  /** Quiet time required after speech. */
  readonly minSilenceSeconds?: number | undefined
  /** RMS below this is treated as silence (PCM16 normalized to [-1, 1]). */
  readonly threshold?: number | undefined
}

/** Frame-by-frame silence detector. */
export class SilenceAutoStop {
  private readonly frameBytes: number
  private readonly frameSeconds: number
  private readonly minSilenceFrames: number
  private readonly threshold: number
  private readonly pending: number[] = []
  private speechSeen = false
  private silenceFrames = 0

  constructor(options: AutoStopOptions = {}) {
    const sampleRate = options.sampleRate ?? 16_000
    this.frameSeconds = 0.02
    this.frameBytes = Math.round(sampleRate * this.frameSeconds) * 2
    this.minSilenceFrames = Math.max(1, Math.round((options.minSilenceSeconds ?? 1.2) / this.frameSeconds))
    this.threshold = options.threshold ?? 0.004
  }

  /**
   * Feed PCM16 little-endian mono bytes; partial frames are buffered.
   * @param pcm - newly appended bytes.
   * @returns true when speech was followed by enough silence to stop.
   */
  push(pcm: Uint8Array): boolean {
    for (const byte of pcm) this.pending.push(byte)
    while (this.pending.length >= this.frameBytes) {
      let sum = 0
      for (let index = 0; index < this.frameBytes; index += 2) {
        const low = this.pending[index] ?? 0
        const high = this.pending[index + 1] ?? 0
        const value = ((high << 8) | low) << 16 >> 16
        const normalized = value / 32_768
        sum += normalized * normalized
      }
      this.pending.splice(0, this.frameBytes)
      const rms = Math.sqrt(sum / (this.frameBytes / 2))
      if (rms >= this.threshold) {
        this.speechSeen = true
        this.silenceFrames = 0
      } else if (this.speechSeen) {
        this.silenceFrames += 1
        if (this.silenceFrames >= this.minSilenceFrames) return true
      }
    }
    return false
  }

  /** Whether at least one voiced frame was seen. */
  get heardSpeech(): boolean {
    return this.speechSeen
  }
}
