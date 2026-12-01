/**
 * A silent recording, and the warm-up that uses it.
 *
 * The OpenCL backend compiles its kernels the first time a model runs, which on a phone takes the
 * better part of a minute. Left alone that cost lands on the first dictation, where it reads as a
 * hang; running one token of silence during preparation moves it to a screen that already says it is
 * preparing.
 */
/** Samples per second the recognizers expect. */
const SAMPLE_RATE = 16_000;
/** Bytes per sample of the 16-bit mono form below. */
const SAMPLE_BYTES = 2;
/**
 * Build a WAV holding silence.
 * @param seconds - length of the recording.
 * @returns a complete RIFF file, header included.
 */
export function silenceWave(seconds) {
    const samples = Math.max(1, Math.round(seconds * SAMPLE_RATE));
    const dataBytes = samples * SAMPLE_BYTES;
    const buffer = Buffer.alloc(44 + dataBytes);
    buffer.write('RIFF', 0, 'ascii');
    buffer.writeUInt32LE(36 + dataBytes, 4);
    buffer.write('WAVE', 8, 'ascii');
    buffer.write('fmt ', 12, 'ascii');
    buffer.writeUInt32LE(16, 16);
    // 1 is PCM, which every decoder accepts without negotiating anything.
    buffer.writeUInt16LE(1, 20);
    buffer.writeUInt16LE(1, 22);
    buffer.writeUInt32LE(SAMPLE_RATE, 24);
    buffer.writeUInt32LE(SAMPLE_RATE * SAMPLE_BYTES, 28);
    buffer.writeUInt16LE(SAMPLE_BYTES, 32);
    buffer.writeUInt16LE(16, 34);
    buffer.write('data', 36, 'ascii');
    buffer.writeUInt32LE(dataBytes, 40);
    // The sample bytes are already zero: silence needs no loop.
    return new Uint8Array(buffer);
}
//# sourceMappingURL=wave.js.map