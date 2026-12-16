/**
 * One MiMo-V2.5-ASR provider, backed by a resident CrispASR HTTP server.
 *
 * The provider asks the shared GPU residency registry for the model server, so the 7.5B weights are
 * loaded once and stay resident until another GPU model, a CPU model, or the idle timeout releases
 * them. Preparation checks the local model files and, unless an explicit mimoBinary is configured,
 * builds the pinned CrispASR source with this machine's GPU toolchain.
 */
import { existsSync } from 'node:fs';
import { withDeadline } from "../deadline.js";
import { checkTranscript, sanitize, trimShortTrailingMarks } from "../health.js";
import { decodeWave } from "../runtime/wav.js";
import { detectGpu } from "../gpu/backend.js";
import { hostProfile } from "../gpu/host.js";
import { persistResidentServers, releaseAll, reserveGpu, touchGpu } from "../gpu/registry.js";
import { ensureCrispBinary, supportsCrispSourceBuild } from "./build.js";
import { CrispServer, runtimeEnvironment } from "./server.js";
import { MIMO_LANGUAGES, mimoLanguage, mimoPaths } from "./spec.js";
/** Info the settings page renders for one MiMo variant. */
export function mimoProviderInfo(spec) {
    return {
        id: spec.id,
        name: spec.displayName,
        location: 'host-local',
        languages: [...MIMO_LANGUAGES],
    };
}
/** One recognizer provider. */
export class MimoProvider {
    ctx;
    config;
    spec;
    maxRecordingSeconds;
    tail = Promise.resolve();
    pending = 0;
    lifetime = new AbortController();
    state = { phase: 'unprepared' };
    listeners = new Set();
    /** The active preparation (source download/compile) when one is running. */
    running;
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
    /** Files missing from the local runtime/model paths. */
    missing() {
        const paths = mimoPaths(this.config, this.spec);
        return [paths.binary, paths.main, paths.tokenizer].filter((path) => !existsSync(path));
    }
    /** Model files missing for this variant. */
    missingModels() {
        const paths = mimoPaths(this.config, this.spec);
        return [paths.main, paths.tokenizer].filter((path) => !existsSync(path));
    }
    /** Inspect local files without downloading or starting a process. */
    inspect() {
        if (this.running !== undefined)
            return;
        const missing = this.missing();
        this.publish(missing.length === 0 ? { phase: 'ready' } : { phase: 'unprepared' });
    }
    /** Start or join preparation, building the pinned CrispASR runtime when needed. */
    prepare(options = {}) {
        if (this.running !== undefined)
            return;
        if (options.downloadSource !== undefined) {
            throw new Error('speech-multi MiMo runtime source is fixed; no download-source choice applies');
        }
        const missing = this.missing();
        if (missing.length === 0) {
            this.inspect();
            return;
        }
        const missingModels = this.missingModels();
        if (this.config.mimoBinary !== undefined) {
            // An explicit runtime path is the user's responsibility; a missing model would make the
            // build pointless, so neither case starts a compiler.
            this.publish({
                phase: 'failed',
                message: `speech-multi ${this.spec.id} is missing local files: ${missing.join(', ')}`,
            });
            return;
        }
        if (missingModels.length > 0) {
            this.publish({
                phase: 'failed',
                message: `speech-multi ${this.spec.id} is missing local files: ${missingModels.join(', ')}`,
            });
            return;
        }
        const abort = new AbortController();
        const task = this.install(abort.signal)
            .catch((error) => {
            if (abort.signal.aborted)
                return;
            const message = error instanceof Error ? error.message : String(error);
            this.ctx.logger.warn(`speech-multi mimo ${this.spec.id} preparation failed: ${message}`);
            this.publish({ phase: 'failed', message: `speech-multi ${this.spec.id} preparation failed: ${message}` });
        })
            .finally(() => {
            if (this.running?.abort === abort)
                this.running = undefined;
        });
        this.running = { abort, task };
    }
    /** Download the pinned source, compile, and stage the runtime; publish completion. */
    async install(signal) {
        signal.throwIfAborted();
        const missingModels = this.missingModels();
        if (missingModels.length > 0) {
            throw new Error(`speech-multi ${this.spec.id} is missing local files: ${missingModels.join(', ')}`);
        }
        const profile = hostProfile(this.config);
        const detected = detectGpu(this.config.gpuBackend, profile, this.config.gpuDeviceClass);
        if (detected === undefined) {
            throw new Error(`speech-multi needs a usable GPU for ${this.spec.displayName}; none was found`);
        }
        const device = this.config.gpuVramOverrideBytes === undefined
            ? detected
            : { ...detected, vramBytes: this.config.gpuVramOverrideBytes };
        if (this.spec.requiredBytes > device.vramBytes) {
            throw new Error(`speech-multi needs ${(this.spec.requiredBytes / 1e9).toFixed(1)} GB of GPU memory for ${this.spec.displayName}, but ${device.name} offers ${(device.vramBytes / 1e9).toFixed(1)} GB`);
        }
        if (this.config.mimoBinary === undefined && !supportsCrispSourceBuild(device.backend)) {
            throw new Error(`speech-multi cannot build CrispASR for the ${device.backend} backend; set mimoBinary to a compatible runtime`);
        }
        const startedAt = Date.now();
        this.publish({ phase: 'loading', startedAt });
        if (this.config.mimoBinary === undefined) {
            await ensureCrispBinary({
                config: this.config,
                backend: device.backend,
                deviceName: device.name,
                signal,
                onStep: (step) => {
                    if (step === 'extract' || step === 'compile')
                        this.publish({ phase: 'loading', startedAt });
                },
                onDownload: (archive, progress) => {
                    if (signal.aborted)
                        return;
                    this.publish({
                        phase: 'downloading',
                        resource: archive.name,
                        completedBytes: progress.completedBytes,
                        ...progress.totalBytes === undefined ? {} : { totalBytes: progress.totalBytes },
                    });
                },
            });
        }
        signal.throwIfAborted();
        const missing = this.missing();
        if (missing.length > 0) {
            throw new Error(`speech-multi ${this.spec.id} is missing local files: ${missing.join(', ')}`);
        }
        this.publish({ phase: 'ready' });
        this.ctx.logger.info(`speech-multi mimo: ${this.spec.id} runtime ready`);
    }
    /** Cancel a running source build; otherwise cancel a transient state. */
    async cancel() {
        const running = this.running;
        if (running === undefined) {
            if (this.state.phase === 'loading' || this.state.phase === 'downloading' || this.state.phase === 'cancelling') {
                this.publish({ phase: 'cancelled' });
            }
            return;
        }
        this.publish({ phase: 'cancelling', startedAt: Date.now() });
        running.abort.abort();
        await running.task.catch(() => undefined);
        if (this.running === running)
            this.running = undefined;
        this.publish({ phase: 'cancelled' });
    }
    /** Re-inspect when another provider finishes building the shared runtime. */
    refresh() {
        if (this.running !== undefined)
            return;
        this.inspect();
    }
    /**
     * Decode one recording.
     * @param input - WAV bytes and language hint.
     * @param signal - caller cancellation.
     * @returns the transcript and measured durations.
     */
    async transcribe(input, signal) {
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
        this.pending += 1;
        const job = this.tail.then(async () => {
            combined.throwIfAborted();
            return await this.execute(input, combined);
        });
        this.tail = job.then(() => undefined, () => undefined).finally(() => {
            this.pending -= 1;
        });
        return await job;
    }
    async execute(input, signal) {
        const wave = decodeWave(input.audio);
        if (wave.seconds > this.maxRecordingSeconds) {
            throw new Error(`speech-multi accepts at most ${this.maxRecordingSeconds}s on this device tier; got ${wave.seconds.toFixed(1)}s`);
        }
        const paths = mimoPaths(this.config, this.spec);
        const started = Date.now();
        const call = withDeadline(signal, this.config.inferenceTimeoutMs);
        try {
            const lease = await reserveGpu(this.config.dataRoot, this.spec.id, () => new CrispServer({
                binary: paths.binary,
                paths,
                threads: this.config.threads,
                environment: runtimeEnvironment(paths.binary),
                onLog: (line) => this.ctx.logger.debug?.(`speech-multi ${this.spec.id}: ${line}`),
            }), this.config.idleTimeoutMs, this.config.keepAliveSeconds);
            try {
                if (!lease.server.running)
                    await lease.server.start(call);
                await persistResidentServers(this.config.dataRoot);
                touchGpu(this.config.dataRoot, this.config.idleTimeoutMs);
                const raw = await lease.server.transcribe(input.audio, call, mimoLanguage(input.language));
                call.throwIfAborted();
                const text = trimShortTrailingMarks(sanitize(raw));
                const verdict = checkTranscript({ text, audioSeconds: wave.seconds, speechSeconds: wave.seconds });
                if (!verdict.ok) {
                    this.ctx.logger.warn(`speech-multi mimo ${this.spec.id} rejected a transcript: ${verdict.detail}`);
                }
                return { text, audioSeconds: wave.seconds, inferenceSeconds: (Date.now() - started) / 1000 };
            }
            finally {
                lease.release();
            }
        }
        catch (error) {
            if (!signal.aborted) {
                // A failed server may be left holding the card; stop it so the next attempt starts clean.
                await releaseAll(this.config.dataRoot).catch(() => undefined);
            }
            throw error;
        }
    }
    /** Settle queued work; the resident server is stopped by the shared GPU registry. */
    async dispose() {
        this.listeners.clear();
        this.lifetime.abort(new Error('speech-multi provider disposed'));
        const running = this.running;
        running?.abort.abort();
        await running?.task.catch(() => undefined);
        await this.tail;
    }
}
//# sourceMappingURL=provider.js.map