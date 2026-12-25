import { withDeadline } from "../deadline.js";
import { decodeWave } from "../runtime/wav.js";
import { checkTranscript, sanitize, trimShortTrailingMarks } from "../health.js";
import { mergeHotwords } from "../hotwords.js";
import { quietestCut, planBlocks } from "../chunking.js";
import { detectSpeech } from "../vad.js";
import { existsSync } from 'node:fs';
import { LLAMA_SOURCE_ARCHIVE, ensureLlamaBinary, findRuntimeSync, resolveRuntime } from "./build.js";
import { installedGpuFiles, resolveGpuFiles } from "./files.js";
import { transcribeWithLlama } from "./run.js";
import { LlamaServer } from "./server.js";
import { activeGpu, persistResidentServers, releaseAll, reserveGpu, touchGpu } from "./registry.js";
import { hostProfile } from "./host.js";
import { detectGpu } from "./backend.js";
import { totalmem } from 'node:os';
import { recordFailure } from "./failures.js";
import { unsupportedReason } from "./spec.js";
import { InsufficientVramError, releaseVram, reserveVram, vramReservationOf } from "../engine/gpu-ledger.js";
/**
 * Turn the two concurrent jobs into one preparation state.
 *
 * The page has a single progress line, so the download owns it whenever bytes are moving; the build
 * only takes over once nothing is left to download. Publishing the build first would mark the model
 * step complete before the model had been fetched, which reads as "loaded" while the download has
 * not started.
 * @param download - the transfer in flight, if any.
 * @param buildStartedAt - when the build began, for the spinner.
 * @returns the state to publish.
 */
export function progressState(download, buildStartedAt) {
    if (download !== undefined) {
        return {
            phase: 'downloading',
            resource: download.resource,
            completedBytes: download.completedBytes,
            ...download.totalBytes === undefined ? {} : { totalBytes: download.totalBytes },
            step: 'model',
        };
    }
    return { phase: 'loading', startedAt: buildStartedAt, step: 'load' };
}
/** Longest recording a GPU provider accepts when the tier sets no ceiling. */
const LONGEST_RECORDING_SECONDS = 300;
/**
 * Longest recording sent in one Cohere transcription request.
 *
 * llama.cpp's Cohere audio preprocessor cuts at 35 s with a 5 s search window, and the
 * encoder-decoder server rejects any request that turns into more than one media chunk. Keeping
 * each request at or below 30 s leaves the preprocessor a single chunk; longer recordings are
 * sliced by the provider and their transcripts joined in order.
 */
const COHERE_CHUNK_SECONDS = 30;
/** Shortest window kept when packing Cohere speech regions. */
const COHERE_MIN_CHUNK_SECONDS = 10;
/** Preparation steps shown while the runtime is built and the model fetched. */
const STEP_KINDS = ['check', 'model', 'verify', 'load'];
/**
 * Split an over-long Cohere recording into single-media-chunk windows.
 * @param samples - mono samples.
 * @param sampleRate - samples per second.
 * @returns ascending, non-overlapping spans covering the recording.
 */
function cohereChunks(samples, sampleRate) {
    const total = samples.length;
    if (total === 0)
        return [];
    const cap = Math.floor(COHERE_CHUNK_SECONDS * sampleRate);
    if (total <= cap)
        return [{ start: 0, end: total }];
    return planBlocks({
        totalSamples: total,
        sampleRate,
        segments: detectSpeech(samples, sampleRate),
        policy: { blockSeconds: COHERE_CHUNK_SECONDS, minBlockSeconds: COHERE_MIN_CHUNK_SECONDS, hardCapSeconds: COHERE_CHUNK_SECONDS },
        findCut: (from, to) => quietestCut(samples, from, to),
    });
}
/**
 * Encode mono samples as a 16 kHz PCM16 WAV for one segmented request.
 * @param samples - samples in [-1, 1].
 * @param sampleRate - samples per second.
 * @returns a complete RIFF/WAVE file.
 */
function encodeWave(samples, sampleRate) {
    const dataBytes = samples.length * 2;
    const buffer = Buffer.alloc(44 + dataBytes);
    buffer.write('RIFF', 0, 'ascii');
    buffer.writeUInt32LE(36 + dataBytes, 4);
    buffer.write('WAVE', 8, 'ascii');
    buffer.write('fmt ', 12, 'ascii');
    buffer.writeUInt32LE(16, 16);
    buffer.writeUInt16LE(1, 20);
    buffer.writeUInt16LE(1, 22);
    buffer.writeUInt32LE(sampleRate, 24);
    buffer.writeUInt32LE(sampleRate * 2, 28);
    buffer.writeUInt16LE(2, 32);
    buffer.writeUInt16LE(16, 34);
    buffer.write('data', 36, 'ascii');
    buffer.writeUInt32LE(dataBytes, 40);
    for (let index = 0; index < samples.length; index += 1) {
        const sample = Math.max(-1, Math.min(1, samples[index] ?? 0));
        buffer.writeInt16LE(Math.round(sample * 32767), 44 + index * 2);
    }
    return new Uint8Array(buffer);
}
/**
 * Join chunk transcripts, keeping a word separator only where two Latin words meet.
 * @param parts - non-empty transcript fragments in recording order.
 * @returns the combined transcript.
 */
function joinChunks(parts) {
    let text = '';
    for (const part of parts) {
        const piece = part.trim();
        if (piece.length === 0)
            continue;
        if (text.length > 0 && /[A-Za-z0-9]$/u.test(text) && /^[A-Za-z0-9]/u.test(piece))
            text += ' ';
        text += piece;
    }
    return text;
}
/** Info the settings page renders for one GPU model. */
export function gpuProviderInfo(spec, capabilities) {
    const reason = unsupportedReason(spec, capabilities);
    return {
        id: spec.id,
        // A device that cannot run the quantised kernels is named as such rather than hidden: the
        // choice stays with the user, who may prefer a slower correct answer to no answer.
        name: reason === undefined ? spec.label : `${spec.label} — ${reason}`,
        location: 'host-local',
        languages: [...spec.languages],
        setupEstimate: {
            recommendedDiskBytes: spec.recommendedDiskBytes,
            expectedMemoryBytes: spec.expectedMemoryBytes,
            minimumMinutes: 5,
            maximumMinutes: 40,
        },
    };
}
/** One GPU-backed recognizer. */
export class GpuProvider {
    ctx;
    config;
    spec;
    manifest;
    state;
    listeners = new Set();
    binary;
    files;
    /** Download in flight, so the page can show bytes while the build runs beside it. */
    download;
    /**
     * The device this provider runs on.
     *
     * On a host that has to compile its runtime first, the GPU cannot be identified until that
     * runtime exists — the only thing that can enumerate the device is the runtime itself. The
     * provider is therefore registered with a placeholder and this is replaced during preparation.
     */
    device;
    devicePending;
    /** When the current build phase started, for the spinning indicator. */
    buildStartedAt = Date.now();
    running;
    tail = Promise.resolve();
    pending = 0;
    lifetime = new AbortController();
    maxRecordingSeconds;
    constructor(ctx, config, spec, device, manifest, maxRecordingSeconds) {
        this.ctx = ctx;
        this.config = config;
        this.spec = spec;
        this.manifest = manifest;
        this.device = device;
        this.devicePending = device.vramBytes <= 0;
        this.maxRecordingSeconds = maxRecordingSeconds ?? config.maxRecordingSeconds ?? LONGEST_RECORDING_SECONDS;
        this.state = { phase: 'unprepared', steps: STEP_KINDS.map((kind) => ({ kind, status: 'pending' })) };
    }
    /** @returns the current Host-owned preparation state. */
    snapshot() {
        return this.state;
    }
    /** @param listener - invalidation callback. @returns its disposer. */
    subscribe(listener) {
        this.listeners.add(listener);
        return () => {
            this.listeners.delete(listener);
        };
    }
    /**
     * Report whether everything the provider needs is already on disk.
     *
     * Nothing is downloaded or compiled here: a provider that needs work stays `unprepared` until the
     * user asks for it, exactly like the CPU providers.
     */
    inspect() {
        if (this.running !== undefined)
            return;
        // The generator decides where the executables land, so every layout a build can produce is
        // checked rather than one assumed path.
        const binary = this.config.gpuBinary ?? findRuntimeSync(this.config, this.device.backend, 'server');
        const files = installedGpuFiles(this.config, this.spec);
        const ready = binary !== undefined && existsSync(binary) && files !== undefined;
        if (ready) {
            this.binary = binary;
            this.files = files;
        }
        this.publish(ready
            ? { phase: 'standby', steps: (this.state.steps ?? []).map(({ kind }) => ({ kind, status: 'complete' })) }
            : { phase: 'unprepared', steps: (this.state.steps ?? []).map(({ kind }) => ({ kind, status: kind === 'check' ? 'complete' : 'pending' })) });
    }
    /**
     * Build the runtime and fetch the model.
     * @param _options - task-local download selection; a GPU model has a single fixed source.
     */
    prepare(_options) {
        if (this.running !== undefined)
            return;
        const abort = new AbortController();
        const task = this.install(abort.signal).finally(() => {
            this.running = undefined;
        });
        this.running = { abort, task };
    }
    /** Cancel preparation and wait for the runtime to settle. */
    async cancel() {
        this.running?.abort.abort();
        await this.running?.task.catch(() => { });
        this.running = undefined;
        if (this.state.phase === 'downloading' || this.state.phase === 'loading') {
            this.publish({ phase: 'cancelled' });
        }
    }
    /**
     * Transcribe one recording on the GPU.
     * @param input - WAV bytes and language hint.
     * @param signal - caller cancellation.
     * @returns the transcript.
     * @throws when the provider is not prepared, or the runtime rejects the audio.
     */
    async transcribe(input, signal, options) {
        const binary = this.binary;
        const files = this.files;
        if (binary === undefined || files === undefined) {
            throw new Error(`speech-multi provider ${this.spec.id} is not prepared`);
        }
        const combined = AbortSignal.any([signal, this.lifetime.signal]);
        combined.throwIfAborted();
        if (this.pending >= this.config.maxPending)
            throw new Error(`speech-multi queue for ${this.spec.id} is full`);
        this.pending += 1;
        const job = this.tail.then(async () => {
            combined.throwIfAborted();
            return await this.execute(files, input, combined, options);
        });
        this.tail = job.then(() => undefined, () => undefined).finally(() => {
            this.pending -= 1;
        });
        return await job;
    }
    async execute(files, input, signal, options) {
        const wave = decodeWave(input.audio);
        const ceiling = this.config.maxRecordingSeconds ?? this.maxRecordingSeconds;
        if (wave.seconds > ceiling) {
            throw new Error(`speech-multi accepts at most ${ceiling}s; got ${wave.seconds.toFixed(1)}s`);
        }
        const built = this.config.gpuBinary ?? await resolveRuntime(this.config, this.device.backend, 'server');
        if (built === undefined)
            throw new Error(`speech-multi could not find a built runtime for ${this.spec.id}`);
        // Cohere's transcription endpoint takes no system prompt, so a hotword list never reaches it.
        const requestedHotwords = !this.spec.supportsHotwords
            ? []
            : options?.hotwords ?? (this.config.hotwordsEnabled ? mergeHotwords(this.config.hotwords) : []);
        const call = withDeadline(signal, this.config.inferenceTimeoutMs);
        const blocks = this.spec.protocol === 'openai-transcription'
            ? cohereChunks(wave.samples, wave.sampleRate)
            : [{ start: 0, end: wave.samples.length }];
        const started = Date.now();
        const parts = [];
        let inferenceSeconds = 0;
        for (const block of blocks) {
            call.throwIfAborted();
            const segment = blocks.length === 1
                ? input
                : { ...input, audio: encodeWave(wave.samples.subarray(block.start, block.end), wave.sampleRate) };
            const seconds = (block.end - block.start) / wave.sampleRate;
            const result = await this.run(built, files, segment, seconds, call, requestedHotwords);
            inferenceSeconds += result.inferenceSeconds;
            if (result.text.length > 0)
                parts.push(result.text);
        }
        const text = blocks.length === 1 ? (parts[0] ?? '') : joinChunks(parts);
        const verdict = checkTranscript({
            text,
            audioSeconds: wave.seconds,
            speechSeconds: wave.seconds,
        });
        if (!verdict.ok) {
            this.ctx.logger.warn(`speech-multi gpu ${this.spec.id} rejected a transcript (${verdict.check}): ${verdict.detail}`);
            if (verdict.check === 'marker' || verdict.check === 'repetition') {
                throw new Error(`speech-multi rejected the ${this.spec.id} transcript (${verdict.check}): ${verdict.detail}`);
            }
        }
        // The same short-utterance rule the CPU providers apply: a fragment of a few characters reads
        // better without the sentence mark the model appended.
        return {
            text: trimShortTrailingMarks(text),
            audioSeconds: wave.seconds,
            inferenceSeconds: blocks.length === 1 ? inferenceSeconds : (Date.now() - started) / 1000,
        };
    }
    /**
     * Transcribe through the resident server, falling back to the CPU batch CLI.
     *
     * The server keeps the weights loaded, so consecutive recordings pay only for the decode. If the
     * GPU path fails — no room on the device, a runtime that rejects the flags, a server that cannot
     * serve — the same batch CLI runs the model on the processor instead of failing the invitation.
     * A failed GPU attempt is not fatal as long as the processor path can still answer.
     * @param binary - runtime binary.
     * @param files - model and audio tower.
     * @param input - recording.
     * @param audioSeconds - decoded length.
     * @param signal - caller cancellation.
     * @returns the transcript and how long it took.
     */
    async run(binary, files, input, audioSeconds, signal, hotwords) {
        const started = Date.now();
        try {
            // One environment for the whole request: the server and the batch fallback spawn the same
            // bionic runtime, and a wrong loader path fails both the same way.
            const profile = hostProfile(this.config);
            const environment = profile.libraryEnvironment(binary);
            const limitedHotwords = this.spec.supportsHotwords ? profile.hotwordLimit(hotwords) : [];
            if (this.devicePending && this.device.vramBytes <= 0) {
                await this.resolveDevice(binary);
            }
            const existingReservation = await vramReservationOf(this.config.dataRoot, this.spec.id);
            const alreadyReserved = activeGpu(this.config.dataRoot) === this.spec.id && existingReservation?.pid === process.pid;
            const reservation = alreadyReserved
                ? undefined
                : await reserveVram(this.config.dataRoot, {
                    providerId: this.spec.id,
                    bytes: this.spec.requiredBytes,
                    capacityBytes: this.device.vramBytes,
                });
            const lease = await reserveGpu(this.config.dataRoot, this.spec.id, () => new LlamaServer({
                binary,
                files,
                threads: this.config.threads,
                protocol: this.spec.protocol,
                environment,
                tuning: profile.serverTuning(),
                hotwords: limitedHotwords,
                onStopped: async () => {
                    await releaseVram(this.config.dataRoot, this.spec.id);
                },
                onLog: (line) => this.ctx.logger.debug?.(`speech-multi ${this.spec.id}: ${line}`),
            }), this.config.idleTimeoutMs, this.config.keepAliveSeconds).catch(async (error) => {
                await reservation?.release();
                throw error;
            });
            try {
                if (!lease.server.running)
                    await lease.server.start(signal);
                await persistResidentServers(this.config.dataRoot);
                touchGpu(this.config.dataRoot, this.config.idleTimeoutMs);
                // The completion endpoint returns the model's own framing, including the language tag, so
                // the transcript is cleaned here exactly as the batch path cleans its stdout.
                const text = sanitize(await lease.server.transcribe(input.audio, signal, 2048, limitedHotwords, input.language));
                return { text, inferenceSeconds: (Date.now() - started) / 1000 };
            }
            finally {
                lease.release();
            }
        }
        catch (error) {
            if (signal.aborted)
                throw error;
            if (error instanceof InsufficientVramError)
                throw error;
            // A device that lost its context answers every later request the same way; stopping the server
            // lets the next attempt start clean instead of repeating the failure.
            await releaseAll(this.config.dataRoot).catch(() => undefined);
            this.ctx.logger.warn(`speech-multi ${this.spec.id} GPU transcription failed, falling back to CPU: ${String(error)}`);
            // The batch path reads the same configuration the server did, but runs with every layer on the
            // processor: no device memory is claimed, so a card held by another process cannot fail it.
            const batch = await resolveRuntime(this.config, this.device.backend, 'batch');
            if (batch === undefined) {
                throw new Error(`speech-multi has no batch runtime for ${this.device.backend}; set gpuBinary or gpuRuntimeDir`);
            }
            const batchProfile = hostProfile(this.config);
            try {
                return await transcribeWithLlama({
                    binary: batch,
                    files,
                    audio: input.audio,
                    audioSeconds,
                    threads: this.config.threads,
                    environment: batchProfile.libraryEnvironment(batch),
                    cpu: true,
                    protocol: this.spec.protocol,
                    language: input.language,
                    signal,
                });
            }
            catch (cpuError) {
                if (signal.aborted)
                    throw cpuError;
                throw new Error(`speech-multi ${this.spec.id} GPU transcription failed (${String(error)}) and the CPU fallback also failed: ${String(cpuError)}`, { cause: cpuError });
            }
        }
    }
    /**
     * Re-check the disk when the shared runtime becomes available.
     *
     * Called through {@link onRuntimeAvailable}: the runtime is shared by every GPU model, so the
     * provider that prepared first also finished the work for the others.
     */
    refresh() {
        if (this.running !== undefined)
            return;
        if (this.state.phase === 'ready')
            return;
        this.inspect();
    }
    /**
     * Run the whole preparation task.
     * @param signal - cancellation.
     */
    /**
     * Build the runtime and fetch the model, both at once.
     *
     * The two jobs touch different files and neither needs the other, so running them in sequence
     * would add the download to the end of a build that already takes minutes. Whatever has byte
     * progress is what the page shows; when only the build is left it reports a spinning step instead
     * of a download sitting at zero.
     * @param signal - cancellation.
     */
    async install(signal) {
        try {
            this.publish({ phase: 'loading', startedAt: Date.now(), step: 'check' });
            const build = ensureLlamaBinary({
                config: this.config,
                manifest: this.manifest,
                backend: this.device.backend,
                deviceName: this.device.name,
                signal,
                onStep: (step) => {
                    if (step === 'download')
                        this.download = { resource: LLAMA_SOURCE_ARCHIVE, completedBytes: 0 };
                    else if (step === 'extract' || step === 'compile' || step === 'done')
                        this.download = undefined;
                    this.report();
                },
                onDownload: (progress) => {
                    this.download = {
                        resource: LLAMA_SOURCE_ARCHIVE,
                        completedBytes: progress.completedBytes,
                        ...progress.totalBytes === undefined ? {} : { totalBytes: progress.totalBytes },
                    };
                    this.report();
                },
                onNotice: (message) => this.ctx.logger.warn(message),
            });
            const files = resolveGpuFiles({
                spec: this.spec,
                config: this.config,
                manifest: this.manifest,
                signal,
                onProgress: (progress) => {
                    this.download = { resource: this.spec.archive, completedBytes: progress.completedBytes, ...progress.totalBytes === undefined ? {} : { totalBytes: progress.totalBytes } };
                    this.report();
                },
                onNotice: (message) => this.ctx.logger.warn(message),
            });
            const [binary, paths] = await Promise.all([build, files]);
            this.binary = binary;
            this.files = paths;
            this.download = undefined;
            if (this.devicePending)
                await this.resolveDevice(binary);
            else
                await this.confirmCapacity();
            this.publish({ phase: 'ready' });
            this.ctx.logger.info(`speech-multi gpu ${this.spec.id} ready on ${this.device.backend} (${this.device.name})`);
        }
        catch (error) {
            if (signal.aborted) {
                // Say so: a silent cancel looks identical to a hang when the report is read afterwards.
                this.ctx.logger.info(`speech-multi gpu ${this.spec.id} preparation cancelled`);
                this.publish({ phase: 'cancelled' });
                return;
            }
            const message = String(error);
            this.publish({ phase: 'failed', message });
            this.ctx.logger.warn(`speech-multi gpu ${this.spec.id} preparation failed: ${message}`);
            // The UI line is gone as soon as the panel closes, which turns a definite failure into an
            // unexplained one. Keep the last reason on disk beside the models.
            await recordFailure(this.config.dataRoot, this.spec.id, message);
        }
    }
    /**
     * Identify the device now that the runtime exists.
     *
     * The runtime is the only thing that can enumerate the GPU on a host that compiles it, so the
     * provider was registered before its device was known. A device too small for this model is a
     * failure worth naming: the model stays installed and simply cannot run.
     * @param binary - the runtime that was just built.
     * @throws when no device answers, or the one found has no room for this model.
     */
    async resolveDevice(binary) {
        const profile = hostProfile(this.config);
        const detected = detectGpu(this.device.backend, profile, this.config.gpuDeviceClass, totalmem(), binary);
        if (detected === undefined) {
            throw new Error(`speech-multi could not find an ${this.device.backend} device: the runtime enumerated none`);
        }
        this.device = this.config.gpuVramOverrideBytes === undefined
            ? detected
            : { ...detected, vramBytes: this.config.gpuVramOverrideBytes };
        this.ctx.logger.info(`speech-multi gpu ${this.spec.id} resolved ${this.device.name} via ${this.device.backend}, ${(this.device.vramBytes / 1e9).toFixed(1)} GB`);
        await this.confirmCapacity();
    }
    /**
     * Refuse a model the device has no room for.
     * @throws when the resolved device is smaller than this model needs.
     */
    async confirmCapacity() {
        if (this.device.vramBytes > 0 && this.spec.requiredBytes > this.device.vramBytes) {
            throw new Error(`speech-multi needs ${(this.spec.requiredBytes / 1e9).toFixed(1)} GB for ${this.spec.label}, but ${this.device.name} offers ${(this.device.vramBytes / 1e9).toFixed(1)} GB`);
        }
    }
    /** Report whichever job has something to say right now. */
    report() {
        this.publish(progressState(this.download, this.buildStartedAt));
    }
    /**
     * Replace the published state and wake listeners.
     * @param state - the new state; omitted steps are derived from the previous ones.
     */
    publish(state) {
        const previous = this.state;
        const steps = state.steps ?? (previous.steps ?? []).map((item) => {
            if (state.phase === 'ready')
                return { ...item, status: 'complete' };
            if (state.step === item.kind) {
                return item.status === 'running' ? item : { kind: item.kind, status: 'running', startedAt: Date.now() };
            }
            if (item.status !== 'running')
                return item;
            if (state.phase === 'cancelled')
                return { ...item, status: 'cancelled' };
            if (state.phase === 'failed')
                return { ...item, status: 'failed' };
            return state.step === undefined ? item : { ...item, status: 'complete' };
        });
        this.state = { ...state, ...steps === undefined ? {} : { steps } };
        for (const listener of this.listeners)
            listener();
    }
    /** Stop the resident GPU server and clear its VRAM reservation. */
    async unload() {
        await releaseAll(this.config.dataRoot);
        await releaseVram(this.config.dataRoot, this.spec.id);
        this.inspect();
    }
    /** Abort in-flight preparation/transcriptions and release resident GPU resources. */
    async dispose() {
        this.listeners.clear();
        this.lifetime.abort(new Error('speech-multi provider disposed'));
        this.running?.abort.abort();
        await this.running?.task.catch(() => undefined);
        await this.tail;
        await releaseAll(this.config.dataRoot).catch(() => undefined);
        await releaseVram(this.config.dataRoot, this.spec.id).catch(() => undefined);
    }
}
//# sourceMappingURL=provider.js.map