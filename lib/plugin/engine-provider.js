import { EngineClient } from "../engine/client.js";
import { inspectProviderLocal } from "../engine/local-inspect.js";
import { mergeHotwords } from "../hotwords.js";
import { providerInfo } from "../provider.js";
import { gpuProviderInfo } from "../gpu/provider.js";
import { mimoProviderInfo } from "../mimo/provider.js";
import { xasrProviderInfo } from "../xasr/provider.js";
function infoFor(descriptor, resolved) {
    switch (descriptor.kind) {
        case 'onnx':
            if (descriptor.model === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no model`);
            return providerInfo(descriptor.model);
        case 'gpu':
            if (descriptor.gpuSpec === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no GPU spec`);
            return gpuProviderInfo(descriptor.gpuSpec, resolved.capabilities);
        case 'mimo':
            if (descriptor.mimoSpec === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no MiMo spec`);
            return mimoProviderInfo(descriptor.mimoSpec);
        case 'xasr':
            if (descriptor.xasrSpec === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no X-ASR spec`);
            return xasrProviderInfo(descriptor.xasrSpec);
    }
}
function initialSteps(descriptor) {
    if (descriptor.kind === 'mimo' || descriptor.kind === 'xasr')
        return [];
    return ['check', 'model', 'verify', 'load'].map((kind) => ({ kind, status: kind === 'check' ? 'complete' : 'pending' }));
}
function hotwordsFor(descriptor, config) {
    switch (descriptor.kind) {
        case 'onnx':
            return config.hotwordsEnabled && descriptor.model !== undefined
                && config.hotwordsModels.includes(descriptor.model.family)
                ? mergeHotwords(config.hotwords)
                : [];
        case 'gpu':
            return config.hotwordsEnabled ? mergeHotwords(config.hotwords) : [];
        case 'mimo':
        case 'xasr':
            return undefined;
    }
}
/** One registered DSH provider whose inference runs in the shared backend. */
export class EngineSpeechProvider {
    ctx;
    config;
    descriptor;
    resolved;
    info;
    client;
    listeners = new Set();
    state;
    availabilityError;
    recheckHandler;
    live = false;
    disposed = false;
    lastLivePhase;
    stopEvents;
    constructor(ctx, config, descriptor, resolved, options = {}) {
        this.ctx = ctx;
        this.config = config;
        this.descriptor = descriptor;
        this.resolved = resolved;
        this.info = infoFor(descriptor, resolved);
        this.state = { phase: 'unprepared', steps: initialSteps(descriptor) };
        this.client = new EngineClient({
            dataRoot: config.dataRoot,
            providerId: descriptor.id,
            role: options.role ?? 'plugin',
            clientId: options.clientId,
        });
        this.stopEvents = this.client.onEvent((event) => {
            if (event.event !== 'state')
                return;
            const next = event.data;
            if (typeof next !== 'object' || next === null || typeof next.phase !== 'string')
                return;
            this.state = next;
            this.live = true;
            const phase = next.phase;
            if (phase === 'ready' && this.lastLivePhase !== 'ready')
                options.onReady?.();
            this.lastLivePhase = phase;
            this.publish();
            options.onStateChange?.();
        });
        void this.refreshLocal();
    }
    /** Refresh the disk-only state when no backend has answered yet. */
    async refreshLocal() {
        if (this.disposed)
            return;
        if (this.live && this.state.phase === 'ready')
            return;
        try {
            const local = await inspectProviderLocal(this.descriptor, this.config, this.resolved);
            if (this.disposed || this.live)
                return;
            this.state = local;
            this.publish();
        }
        catch (error) {
            this.ctx.logger.debug?.(`speech-multi could not inspect ${this.descriptor.id}: ${String(error)}`);
        }
    }
    /** @returns the current preparation state, or the VRAM availability failure for this selection. */
    snapshot() {
        if (this.availabilityError !== undefined)
            return { phase: 'failed', message: this.availabilityError };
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
     * Mark this provider unusable after a failed GPU pre-check, or clear that state.
     * @param message - failure text, or undefined to clear.
     */
    setUnavailable(message) {
        if (this.availabilityError === message)
            return;
        this.availabilityError = message;
        this.publish();
    }
    /** Register a callback invoked to re-check GPU VRAM availability before failing. */
    setRecheckHandler(handler) {
        this.recheckHandler = handler;
    }
    publish() {
        for (const listener of this.listeners)
            listener();
    }
    prepare(options = {}) {
        if (options.downloadSource !== undefined)
            throw new Error('speech-multi download source is unavailable');
        if (this.availabilityError !== undefined) {
            if (this.recheckHandler !== undefined) {
                void this.recheckHandler().then(() => {
                    if (!this.disposed && this.availabilityError === undefined)
                        this.prepare(options);
                }).catch(() => undefined);
            }
            this.publish();
            return;
        }
        const steps = this.state.steps ?? initialSteps(this.descriptor);
        this.state = {
            phase: 'loading',
            step: 'check',
            startedAt: Date.now(),
            steps: steps.map((step) => step.kind === 'check' ? { kind: step.kind, status: 'running', startedAt: Date.now() } : step),
        };
        this.publish();
        void this.client.prepare().then(async () => {
            const status = await this.client.status().catch(() => undefined);
            if (this.disposed || status === undefined)
                return;
            if (typeof status.preparation === 'object' && status.preparation !== null
                && typeof status.preparation.phase === 'string') {
                this.state = status.preparation;
                this.live = true;
                this.publish();
            }
        }).catch((error) => {
            if (this.disposed)
                return;
            this.state = { phase: 'failed', message: error instanceof Error ? error.message : String(error) };
            this.publish();
        });
    }
    async cancel() {
        if (this.disposed)
            return;
        try {
            await this.client.cancel();
        }
        catch (error) {
            this.ctx.logger.warn(`speech-multi could not cancel ${this.descriptor.id} preparation: ${String(error)}`);
        }
    }
    async transcribe(input, signal) {
        if (this.availabilityError !== undefined)
            await this.recheckHandler?.();
        if (this.availabilityError !== undefined)
            throw new Error(this.availabilityError);
        const hotwords = hotwordsFor(this.descriptor, this.config);
        const result = await this.client.transcribe({
            audio: input.audio,
            language: input.language,
            ...hotwords === undefined ? {} : { hotwords },
        }, signal);
        return {
            text: result.text,
            audioSeconds: result.audioSeconds,
            inferenceSeconds: result.inferenceSeconds,
        };
    }
    /** Ask the already-running backend to unload its model; never starts one. */
    async unloadExisting() {
        await this.client.unloadExisting().catch(() => false);
    }
    /** Drop the active socket without disposing the adapter so idle backends can exit. */
    disconnect() {
        this.client.disconnect();
    }
    /** Disconnect from the backend without stopping it. */
    async dispose() {
        this.disposed = true;
        this.stopEvents();
        this.client.close();
        this.listeners.clear();
    }
}
//# sourceMappingURL=engine-provider.js.map