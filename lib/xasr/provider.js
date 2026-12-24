/**
 * One X-ASR provider, backed by a resident CrispASR HTTP server.
 *
 * The CPU variant keeps its own server and releases it after the idle timeout; the GPU variants
 * use the shared GPU residency registry so switching and idle release follow the same rules as
 * the other GPU providers. Model and runtime acquisition is owned by the shared CrispASR
 * environment preparation; this provider only inspects the local files and reports the state.
 */
import { existsSync } from 'node:fs';
import { withDeadline } from "../deadline.js";
import { checkTranscript, sanitize, trimShortTrailingMarks } from "../health.js";
import { decodeWave } from "../runtime/wav.js";
import { activeGpu, persistResidentServers, releaseAll, reserveGpu, touchGpu } from "../gpu/registry.js";
import { CrispServer, runtimeEnvironment } from "../mimo/server.js";
import { XASR_LANGUAGES, xasrLanguage, xasrPaths } from "./spec.js";
import { xasrServerArguments } from "./server.js";
import { InsufficientVramError, releaseVram, reserveVram, vramReservationOf } from "../engine/gpu-ledger.js";
import { detectGpu } from "../gpu/backend.js";
import { hostProfile } from "../gpu/host.js";
/** Info the settings page renders for one X-ASR variant. */
export function xasrProviderInfo(spec) {
    return {
        id: spec.id,
        name: spec.displayName,
        location: 'host-local',
        languages: [...XASR_LANGUAGES],
    };
}
/** One recognizer provider. */
export class XasrProvider {
    ctx;
    config;
    spec;
    maxRecordingSeconds;
    state = { phase: 'unprepared' };
    listeners = new Set();
    lifetime = new AbortController();
    tail = Promise.resolve();
    pending = 0;
    idle;
    /** Resident server for the CPU variant; GPU servers live in the shared GPU registry. */
    cpuServer;
    constructor(ctx, config, spec, maxRecordingSeconds) {
        this.ctx = ctx;
        this.config = config;
        this.spec = spec;
        this.maxRecordingSeconds = maxRecordingSeconds;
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
    publish(state) {
        this.state = state;
        for (const listener of this.listeners)
            listener();
    }
    /** Local files this provider needs. */
    missing() {
        const paths = xasrPaths(this.config, this.spec);
        return [paths.binary, paths.model].filter((path) => !existsSync(path));
    }
    /** Inspect local files without downloading or starting a process. */
    inspect() {
        const missing = this.missing();
        this.publish(missing.length === 0 ? { phase: 'ready' } : { phase: 'unprepared' });
    }
    /**
     * Start or join preparation. The shared CrispASR environment preparation owns acquisition, so
     * this only reports whether the local files are present.
     */
    prepare(options = {}) {
        if (options.downloadSource !== undefined) {
            throw new Error('speech-multi X-ASR runtime source is fixed; no download-source choice applies');
        }
        const missing = this.missing();
        if (missing.length === 0) {
            this.inspect();
            return;
        }
        this.publish({
            phase: 'failed',
            message: `speech-multi ${this.spec.id} is missing local files: ${missing.join(', ')}`,
        });
    }
    /** There is no acquisition task this provider owns; cancellation leaves the local state alone. */
    async cancel() { }
    /** Re-inspect when the shared runtime becomes available. */
    refresh() {
        if (this.state.phase !== 'ready')
            this.inspect();
    }
    /**
     * Decode one recording.
     * @param input - WAV bytes and language hint.
     * @param signal - caller cancellation.
     * @returns the transcript and measured durations.
     */
    async transcribe(input, signal, _options) {
        const missing = this.missing();
        if (missing.length > 0) {
            this.inspect();
            throw new Error(`prepare ${this.spec.id} before recording: missing ${missing.join(', ')}`);
        }
        if (this.state.phase !== 'ready')
            this.inspect();
        const combined = AbortSignal.any([signal, this.lifetime.signal]);
        combined.throwIfAborted();
        if (this.pending >= this.config.maxPending)
            throw new Error(`speech-multi queue for ${this.spec.id} is full`);
        combined.throwIfAborted();
        if (this.idle !== undefined) {
            clearTimeout(this.idle);
            this.idle = undefined;
        }
        this.pending += 1;
        const job = this.tail.then(async () => {
            combined.throwIfAborted();
            return await this.execute(input, combined);
        });
        this.tail = job.then(() => undefined, () => undefined).finally(() => {
            this.pending -= 1;
            if (this.spec.device === 'cpu')
                this.armIdle();
        });
        return await job;
    }
    async execute(input, signal) {
        const wave = decodeWave(input.audio);
        if (wave.seconds > this.maxRecordingSeconds) {
            throw new Error(`speech-multi accepts at most ${this.maxRecordingSeconds}s on this device tier; got ${wave.seconds.toFixed(1)}s`);
        }
        const paths = xasrPaths(this.config, this.spec);
        const started = Date.now();
        const call = withDeadline(signal, this.config.inferenceTimeoutMs);
        try {
            const raw = this.spec.device === 'cpu'
                ? await this.runCpu(paths, input, call)
                : await this.runGpu(paths, input, call);
            call.throwIfAborted();
            const text = trimShortTrailingMarks(sanitize(raw));
            const verdict = checkTranscript({ text, audioSeconds: wave.seconds, speechSeconds: wave.seconds });
            if (!verdict.ok) {
                this.ctx.logger.warn(`speech-multi xasr ${this.spec.id} rejected a transcript (${verdict.check}): ${verdict.detail}`);
                if (verdict.check === 'marker' || verdict.check === 'repetition') {
                    throw new Error(`speech-multi rejected the ${this.spec.id} transcript (${verdict.check}): ${verdict.detail}`);
                }
            }
            return { text, audioSeconds: wave.seconds, inferenceSeconds: (Date.now() - started) / 1000 };
        }
        catch (error) {
            if (!signal.aborted && !(error instanceof InsufficientVramError)) {
                // A failed server may be left holding its model; stop it so the next attempt starts clean.
                if (this.spec.device === 'cpu')
                    await this.stopCpuServer().catch(() => undefined);
                else
                    await releaseAll(this.config.dataRoot).catch(() => undefined);
            }
            throw error;
        }
    }
    createServer(paths, gpu = this.spec.device === 'gpu', onStopped) {
        return new CrispServer({
            binary: paths.binary,
            threads: this.config.threads,
            environment: runtimeEnvironment(paths.binary, this.config),
            ...gpu ? {
                ...onStopped === undefined ? {} : { onStopped },
            } : {},
            onLog: (line) => this.ctx.logger.debug?.(`speech-multi ${this.spec.id}: ${line}`),
            arguments: (port) => xasrServerArguments(paths, port, this.config.threads, this.spec.device),
            // X-ASR is a streaming decoder, so the whole permitted recording goes through as one slice;
            // the server's default 30-second fallback slicing would only add seams and lose context.
            chunkSeconds: this.maxRecordingSeconds,
            chunkOverlap: 0,
        });
    }
    async runCpu(paths, input, call) {
        const server = this.cpuServer ??= this.createServer(paths);
        if (!server.running)
            await server.start(call);
        return await server.transcribe(input.audio, call, xasrLanguage(input.language));
    }
    async runGpu(paths, input, call) {
        const profile = hostProfile(this.config);
        const detected = detectGpu(this.config.gpuBackend, profile, this.config.gpuDeviceClass);
        if (detected === undefined)
            throw new Error(`speech-multi needs a usable GPU for ${this.spec.displayName}; none was found`);
        const capacity = this.config.gpuVramOverrideBytes === undefined
            ? detected.vramBytes
            : this.config.gpuVramOverrideBytes;
        const existingReservation = await vramReservationOf(this.config.dataRoot, this.spec.id);
        const alreadyReserved = activeGpu(this.config.dataRoot) === this.spec.id && existingReservation?.pid === process.pid;
        const reservation = alreadyReserved
            ? undefined
            : await reserveVram(this.config.dataRoot, {
                providerId: this.spec.id,
                bytes: this.spec.requiredBytes ?? 0,
                capacityBytes: capacity,
            });
        const lease = await reserveGpu(this.config.dataRoot, this.spec.id, () => this.createServer(paths, true, async () => {
            await releaseVram(this.config.dataRoot, this.spec.id);
        }), this.config.idleTimeoutMs, this.config.keepAliveSeconds).catch(async (error) => {
            await reservation?.release();
            throw error;
        });
        try {
            if (!lease.server.running)
                await lease.server.start(call);
            await persistResidentServers(this.config.dataRoot);
            touchGpu(this.config.dataRoot, this.config.idleTimeoutMs);
            return await lease.server.transcribe(input.audio, call, xasrLanguage(input.language));
        }
        finally {
            lease.release();
        }
    }
    armIdle() {
        if (this.pending > 0 || this.lifetime.signal.aborted || this.config.idleTimeoutMs <= 0)
            return;
        if (this.idle !== undefined)
            clearTimeout(this.idle);
        this.idle = setTimeout(() => {
            this.idle = undefined;
            this.tail = this.tail.then(async () => {
                await this.stopCpuServer();
            });
            void this.tail.catch((error) => {
                this.ctx.logger.warn(`speech-multi ${this.spec.id} idle cleanup failed`, error);
            });
        }, this.config.idleTimeoutMs);
    }
    async stopCpuServer() {
        const server = this.cpuServer;
        if (server === undefined)
            return;
        await server.stop();
    }
    /** Settle queued work and stop the server this provider owns. */
    async unload() {
        if (this.spec.device === 'cpu') {
            await this.stopCpuServer();
        }
        else {
            await releaseAll(this.config.dataRoot);
            await releaseVram(this.config.dataRoot, this.spec.id);
        }
    }
    /** Settle queued work and stop the CPU server this provider owns. */
    async dispose() {
        this.listeners.clear();
        this.lifetime.abort(new Error('speech-multi provider disposed'));
        if (this.idle !== undefined) {
            clearTimeout(this.idle);
            this.idle = undefined;
        }
        await this.tail;
        if (this.spec.device === 'cpu')
            await this.stopCpuServer();
    }
}
//# sourceMappingURL=provider.js.map