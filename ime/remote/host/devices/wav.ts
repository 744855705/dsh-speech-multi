/**
 * Canonical WAV, the only audio container the speech service accepts.
 *
 * 16-bit mono PCM, written by hand: the buffer is short and the header is
 * fixed, so a dependency here would only add a way to emit something the
 * host rejects.
 */

/** Bytes in a 16-bit mono frame. */
const BYTES_PER_SAMPLE = 2

/**
 * Encode samples as a canonical WAV file.
 * @param samples - signed 16-bit PCM.
 * @param sampleRate - frames per second.
 * @returns the complete file.
 */
export function encodeWav(samples: Int16Array, sampleRate: number): Uint8Array {
  const dataBytes = samples.length * BYTES_PER_SAMPLE
  const buffer = new ArrayBuffer(44 + dataBytes)
  const view = new DataView(buffer)
  const ascii = (offset: number, text: string): void => {
    for (let index = 0; index < text.length; index += 1)
      view.setUint8(offset + index, text.charCodeAt(index))
  }
  ascii(0, 'RIFF')
  view.setUint32(4, 36 + dataBytes, true)
  ascii(8, 'WAVE')
  ascii(12, 'fmt ')
  view.setUint32(16, 16, true)
  view.setUint16(20, 1, true)
  view.setUint16(22, 1, true)
  view.setUint32(24, sampleRate, true)
  view.setUint32(28, sampleRate * BYTES_PER_SAMPLE, true)
  view.setUint16(32, BYTES_PER_SAMPLE, true)
  view.setUint16(34, 16, true)
  ascii(36, 'data')
  view.setUint32(40, dataBytes, true)
  for (let index = 0; index < samples.length; index += 1) {
    view.setInt16(44 + index * BYTES_PER_SAMPLE, samples[index] ?? 0, true)
  }
  return new Uint8Array(buffer)
}

/**
 * Read a canonical WAV back.
 * @param file - the encoded file.
 * @returns the samples and rate, or null when the bytes are not one of ours.
 */
export function decodeWav(file: Uint8Array): { samples: Int16Array; sampleRate: number } | null {
  if (file.length < 44) return null
  const view = new DataView(file.buffer, file.byteOffset, file.byteLength)
  const tag = (offset: number): string => String.fromCharCode(...file.subarray(offset, offset + 4))
  if (tag(0) !== 'RIFF' || tag(8) !== 'WAVE' || tag(36) !== 'data') return null
  const sampleRate = view.getUint32(24, true)
  const dataBytes = view.getUint32(40, true)
  const count = Math.floor(dataBytes / BYTES_PER_SAMPLE)
  const samples = new Int16Array(count)
  for (let index = 0; index < count; index += 1)
    samples[index] = view.getInt16(44 + index * BYTES_PER_SAMPLE, true)
  return { samples, sampleRate }
}
