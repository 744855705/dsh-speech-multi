import type { GpuFilePaths } from './files.ts';
import { type GpuInferenceProtocol } from './spec.ts';
/** Everything one transcription needs. */
export interface LlamaRequest {
    /** Path to `llama-mtmd-cli` inside the built tree. */
    readonly binary: string;
    /** Model and audio tower, already resolved on disk. */
    readonly files: GpuFilePaths;
    /** WAV bytes as received from the Host. */
    readonly audio: Uint8Array;
    /** Decoded length, which selects the context size. */
    readonly audioSeconds: number;
    /** CPU threads; the audio tower runs on the CPU while the text model runs on the GPU. */
    readonly threads: number;
    /** Cancels the process. */
    readonly signal: AbortSignal;
    /** Library path the runtime needs; the caller knows the platform. */
    readonly environment?: Record<string, string> | undefined;
    /** Force the processor backend; the default offloads every layer to the GPU. */
    readonly cpu?: boolean | undefined;
    /** Wire protocol the model is driven over; omitted keeps the Qwen3 batch path. */
    readonly protocol?: GpuInferenceProtocol | undefined;
    /** Requested language, or `auto` for detection. */
    readonly language?: string | undefined;
}
/** One transcription result. */
export interface LlamaResult {
    readonly text: string;
    /** Wall time spent inside the runtime, in seconds. */
    readonly inferenceSeconds: number;
}
/**
 * Strip the runtime's own framing from stdout.
 *
 * The model answers with a language tag in front of the transcript — `language Chinese<asr_text>`
 * — which is part of the model's output format rather than the audio, so it never reaches the user.
 * {@link sanitize} also removes the marker tokens and the decoder's other control strings.
 * @param stdout - everything the process wrote to standard output.
 * @returns the transcript.
 */
export declare function parseTranscript(stdout: string): string;
/**
 * Arguments for one batch transcription.
 *
 * On the processor every layer stays off the device, and the audio tower must be pinned there too:
 * its offload default follows the selected device, so without the flag a CPU run would still claim
 * GPU memory and fail where the card is full.
 * @param files - model and audio tower.
 * @param audioPath - WAV file to transcribe.
 * @param audioSeconds - recording length, which selects the context size.
 * @param threads - CPU threads.
 * @param cpu - true to run entirely on the processor.
 * @param protocol - wire protocol the model is driven over.
 * @param language - requested language, or `auto` for detection.
 * @returns the arguments after the program name.
 */
export declare function transcribeArguments(files: GpuFilePaths, audioPath: string, audioSeconds: number, threads: number, cpu?: boolean, protocol?: GpuInferenceProtocol, language?: string | undefined): string[];
/**
 * Transcribe one recording.
 * @param request - binary, model files, audio and cancellation.
 * @returns the transcript and how long the runtime took.
 * @throws when the process exits non-zero, or when cancellation fired.
 */
export declare function transcribeWithLlama(request: LlamaRequest): Promise<LlamaResult>;
