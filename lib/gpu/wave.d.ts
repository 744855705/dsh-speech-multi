/**
 * A silent recording, and the warm-up that uses it.
 *
 * The OpenCL backend compiles its kernels the first time a model runs, which on a phone takes the
 * better part of a minute. Left alone that cost lands on the first dictation, where it reads as a
 * hang; running one token of silence during preparation moves it to a screen that already says it is
 * preparing.
 */
/**
 * Build a WAV holding silence.
 * @param seconds - length of the recording.
 * @returns a complete RIFF file, header included.
 */
export declare function silenceWave(seconds: number): Uint8Array;
