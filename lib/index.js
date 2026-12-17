/**
 * Registers one DSH provider per visible engine provider.
 *
 * Activation resolves the shared visible catalog, mirrors the machine-level settings into
 * `<dataRoot>/config.json`, and registers thin client adapters. No model is downloaded and no
 * worker or GPU server is started here; preparation and transcription are routed by the provider
 * backends, so the plugin and the system IME share the same backend for a provider.
 */
import { randomBytes } from 'node:crypto';
import { validateConfig } from "./config.js";
import { resolveVisibleProviders } from "./engine/catalog.js";
import { writeSharedConfigSync } from "./engine/shared-config.js";
import { withSuppliedRuntime } from "./gpu/host.js";
import { installLock, readLock } from "./lock.js";
import { EngineSpeechProvider } from "./plugin/engine-provider.js";
import { SelectionSync } from "./plugin/selection-sync.js";
export { Config } from "./config.js";
export const name = 'dsh-speech-multi';
export const inject = ['speechToText', 'subprocess'];
/**
 * Register the visible providers as separate DSH providers and install the selection lock.
 * @param ctx - host registry, subprocess owner and logger.
 * @param given - validated configuration.
 */
export function apply(ctx, given) {
    const config = withSuppliedRuntime(given);
    validateConfig(config);
    try {
        // The plugin is the single writer of the shared machine configuration. Engine backends and
        // the IME read this file, so writing it before any provider can be asked to prepare is what
        // makes a plugin-side setting change visible to every client.
        writeSharedConfigSync(config);
    }
    catch (error) {
        ctx.logger.warn(`speech-multi could not write the shared configuration: ${String(error)}`);
    }
    const visible = resolveVisibleProviders(config, { logger: ctx.logger, platform: process.platform });
    const pluginClientId = `plugin:${process.pid}:${randomBytes(6).toString('hex')}`;
    const providers = new Map();
    const refreshAll = () => {
        for (const provider of providers.values())
            void provider.refreshLocal();
    };
    for (const resolved of visible.all) {
        const provider = new EngineSpeechProvider(ctx, config, resolved.descriptor, resolved, {
            role: 'plugin',
            clientId: `${pluginClientId}:${resolved.descriptor.id}`,
            onReady: refreshAll,
        });
        providers.set(resolved.descriptor.id, provider);
    }
    const runnableOnnx = visible.all
        .filter((resolved) => resolved.descriptor.kind === 'onnx')
        .map((resolved) => resolved.descriptor.id);
    const lock = readLock(config.lockFile, ctx.logger, runnableOnnx);
    ctx.effect(() => {
        const registrations = visible.all.map((resolved) => {
            const provider = providers.get(resolved.descriptor.id);
            if (provider === undefined)
                throw new Error(`speech-multi lost provider ${resolved.descriptor.id}`);
            return ctx.speechToText.register({
                info: provider.info,
                preparation: provider,
                transcribe: async (input, signal) => await provider.transcribe(input, signal),
            });
        });
        for (const provider of providers.values())
            void provider.refreshLocal();
        if (lock !== undefined) {
            ctx.logger.info(`speech-multi lock active (${lock.mode}): ${lock.modelId} via ${config.lockFile}`);
        }
        const releaseLock = lock === undefined ? () => { } : installLock({
            speechToText: ctx.speechToText,
            logger: ctx.logger,
        }, lock);
        const selection = new SelectionSync(ctx, config, visible, providers, pluginClientId);
        selection.start();
        return async () => {
            releaseLock();
            await selection.dispose();
            const removals = registrations.map((unregister) => unregister());
            await Promise.all([...providers.values()].map(async (provider) => await provider.dispose()));
            await Promise.all(removals);
        };
    });
}
//# sourceMappingURL=index.js.map