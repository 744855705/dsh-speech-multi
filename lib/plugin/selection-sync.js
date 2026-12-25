/**
 * Keep one client's selection hold and GPU pre-check in step with the provider chosen by its UI.
 *
 * DeepSeek Harness owns the plugin selection and exposes changes through its official `follow()`
 * stream; the plugin does not wrap `configure()` to make this work. The native engine owns the
 * selection ledger and VRAM pre-check: this adapter only calls `dsh-speech-engine select` and
 * `release-selection`.
 */
import { execFile } from 'node:child_process';
import { resolveEngineBinary } from "../engine/binary.js";
/** Run one engine CLI command and collect its output. */
function runEngineCli(args) {
    const binary = resolveEngineBinary();
    return new Promise((resolvePromise, rejectPromise) => {
        execFile(binary, [...args], { encoding: 'utf8', env: process.env, timeout: 60_000 }, (error, stdout, stderr) => {
            if (error !== null) {
                rejectPromise(new Error(stderr.trim() || error.message));
                return;
            }
            resolvePromise(stdout);
        });
    });
}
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
    async select(providerId) {
        const output = await runEngineCli([
            'select', '--data-root', this.config.dataRoot, '--client-id', this.clientId,
            '--role', 'plugin', '--provider', providerId, '--pid', String(process.pid),
        ]);
        let parsed;
        try {
            parsed = JSON.parse(output);
        }
        catch {
            return { ok: false, error: `speech-multi engine returned an unreadable selection result for ${providerId}` };
        }
        if (typeof parsed !== 'object' || parsed === null)
            return { ok: false, error: `speech-multi engine returned an unreadable selection result for ${providerId}` };
        const record = parsed;
        return {
            ok: record.ok === true,
            error: typeof record.error === 'string' ? record.error : undefined,
        };
    }
    async release() {
        await runEngineCli(['release-selection', '--data-root', this.config.dataRoot, '--client-id', this.clientId]);
    }
    markUnavailable(providerId, message) {
        this.providers.get(providerId)?.setUnavailable(message);
        this.ctx.logger.warn(message);
    }
    /** Re-run the selection and VRAM pre-check for the currently selected provider. */
    async recheck(providerId) {
        if (this.disposed || this.current !== providerId || !this.visible.byId.has(providerId))
            return;
        try {
            const result = await this.select(providerId);
            if (this.disposed || this.current !== providerId)
                return;
            if (result.ok) {
                this.providers.get(providerId)?.setUnavailable(undefined);
            }
            else {
                this.markUnavailable(providerId, result.error ?? `speech-multi provider ${providerId} is unavailable`);
            }
        }
        catch (error) {
            if (!this.disposed)
                this.ctx.logger.warn(`speech-multi could not re-check ${providerId}: ${String(error)}`);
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
            if (!this.visible.byId.has(providerId)) {
                await this.release();
                if (previous !== undefined)
                    this.providers.get(previous)?.disconnect?.();
                return;
            }
            const result = await this.select(providerId);
            if (previous !== undefined && previous !== providerId)
                this.providers.get(previous)?.disconnect?.();
            if (!result.ok && !this.disposed) {
                this.markUnavailable(providerId, result.error ?? `speech-multi provider ${providerId} is unavailable`);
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
        try {
            await this.release();
        }
        catch (error) {
            this.ctx.logger.warn(`speech-multi could not release the selection hold: ${String(error)}`);
        }
    }
}
//# sourceMappingURL=selection-sync.js.map