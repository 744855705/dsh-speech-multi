import { EngineClient } from "../engine/client.js";
import { releaseClientSelection, switchSelection } from "../engine/selection.js";
/** Keeps the plugin's selected provider held and pre-checked. */
export class SelectionSync {
    ctx;
    config;
    visible;
    providers;
    clientId;
    abort = new AbortController();
    task;
    current;
    disposed = false;
    constructor(ctx, config, visible, providers, clientId) {
        this.ctx = ctx;
        this.config = config;
        this.visible = visible;
        this.providers = providers;
        this.clientId = clientId;
    }
    /** Start observing the host's selection. */
    start() {
        for (const [id, provider] of this.providers) {
            provider.setRecheckHandler?.(async () => {
                await this.recheck(id);
            });
        }
        const speech = this.ctx.speechToText;
        if (speech === undefined || typeof speech.follow !== 'function')
            return;
        this.task = (async () => {
            try {
                const initial = speech.snapshot().selection.providerId;
                await this.apply(initial);
            }
            catch (error) {
                this.ctx.logger.warn(`speech-multi could not read the initial selection: ${String(error)}`);
            }
            await this.follow(speech);
        })().catch((error) => {
            if (!this.abort.signal.aborted)
                this.ctx.logger.warn(`speech-multi selection observer stopped: ${String(error)}`);
        });
    }
    async unloadProvider(id) {
        const known = this.providers.get(id);
        if (known !== undefined) {
            await known.unloadExisting();
            return;
        }
        const client = new EngineClient({
            dataRoot: this.config.dataRoot,
            providerId: id,
            role: 'plugin',
            clientId: `${this.clientId}:unload`,
        });
        try {
            await client.unloadExisting();
        }
        catch {
            // Best-effort unload when the provider is outside this client's registered map.
        }
        finally {
            client.close();
        }
    }
    /** Re-run the VRAM pre-check for the currently selected provider (e.g. after another client freed GPU memory). */
    async recheck(providerId) {
        if (this.disposed || this.current !== providerId)
            return;
        const target = this.visible.byId.get(providerId);
        if (target === undefined)
            return;
        const requiredBytes = target.descriptor.requiredBytes;
        const capacity = target.device?.vramBytes;
        const gpu = target.descriptor.device === 'gpu' && requiredBytes !== undefined && capacity !== undefined && capacity > 0
            ? { requiredBytes, capacityBytes: capacity }
            : undefined;
        const result = await switchSelection({
            dataRoot: this.config.dataRoot,
            clientId: this.clientId,
            role: 'plugin',
            providerId,
            ...gpu === undefined ? {} : { gpu },
            unload: async (id) => {
                await this.unloadProvider(id);
            },
        });
        if (this.disposed || this.current !== providerId)
            return;
        if (result.ok) {
            this.providers.get(providerId)?.setUnavailable(undefined);
        }
        else {
            this.providers.get(providerId)?.setUnavailable(result.error);
            this.ctx.logger.warn(result.error);
        }
    }
    async follow(speech) {
        for await (const snapshot of speech.follow(this.abort.signal)) {
            if (this.disposed)
                return;
            await this.apply(snapshot.selection.providerId);
        }
    }
    async apply(providerId) {
        if (this.disposed || providerId === this.current)
            return;
        const previous = this.current;
        this.current = providerId;
        try {
            for (const provider of this.providers.values())
                provider.setUnavailable(undefined);
            const target = this.visible.byId.get(providerId);
            if (target === undefined) {
                await releaseClientSelection(this.config.dataRoot, this.clientId, async (id) => {
                    await this.unloadProvider(id);
                });
                if (previous !== undefined)
                    this.providers.get(previous)?.disconnect?.();
                return;
            }
            const requiredBytes = target.descriptor.requiredBytes;
            const capacity = target.device?.vramBytes;
            const gpu = target.descriptor.device === 'gpu' && requiredBytes !== undefined && capacity !== undefined && capacity > 0
                ? { requiredBytes, capacityBytes: capacity }
                : undefined;
            const result = await switchSelection({
                dataRoot: this.config.dataRoot,
                clientId: this.clientId,
                role: 'plugin',
                providerId,
                ...gpu === undefined ? {} : { gpu },
                unload: async (id) => {
                    await this.unloadProvider(id);
                },
            });
            if (previous !== undefined && previous !== providerId) {
                this.providers.get(previous)?.disconnect?.();
            }
            if (!result.ok && !this.disposed) {
                this.providers.get(providerId)?.setUnavailable(result.error);
                this.ctx.logger.warn(result.error);
            }
        }
        catch (error) {
            this.current = undefined;
            if (!this.disposed)
                this.ctx.logger.warn(`speech-multi could not update the selection hold: ${String(error)}`);
        }
    }
    /** Stop observing and release this plugin's hold; other clients keep their providers. */
    async dispose() {
        this.disposed = true;
        for (const provider of this.providers.values())
            provider.setRecheckHandler?.(undefined);
        this.abort.abort(new Error('speech-multi selection observer disposed'));
        await this.task?.catch(() => undefined);
        await releaseClientSelection(this.config.dataRoot, this.clientId, async (id) => {
            await this.unloadProvider(id);
        });
    }
}
//# sourceMappingURL=selection-sync.js.map