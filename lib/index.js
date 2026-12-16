/**
 * Registers one local provider per enabled model.
 *
 * Activation resolves the device tier, reads the lock file, and inspects each model's cache.
 * It never downloads and never loads a model: a model that is not on disk stays `unprepared`
 * until the user prepares exactly that provider.
 */
import { totalmem } from 'node:os';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { findModel } from "./catalog.js";
import { enabledModelIds, validateConfig } from "./config.js";
import { availableModels, classifyDevice, tierPolicy } from "./device.js";
import { installLock, readLock } from "./lock.js";
import { ModelProvider, providerInfo } from "./provider.js";
import { detectGpu } from "./gpu/backend.js";
import { GpuProvider, gpuProviderInfo } from "./gpu/provider.js";
import { GPU_MODELS, runnableGpuModels } from "./gpu/spec.js";
import { MimoProvider, mimoProviderInfo } from "./mimo/provider.js";
import { MIMO_MODELS, mimoBinaryPath, mimoModelRoot, runnableMimoModels } from "./mimo/spec.js";
import { supportsCrispSourceBuild } from "./mimo/build.js";
import { shutdownGpu } from "./gpu/registry.js";
import { onRuntimeAvailable } from "./gpu/build.js";
import { cleanupOrphans } from "./gpu/ledger.js";
import { hostProfile, withSuppliedRuntime } from "./gpu/host.js";
import { loadManifest } from "./runtime/assets.js";
export { Config } from "./config.js";
export const name = 'dsh-speech-multi';
export const inject = ['speechToText', 'subprocess'];
/**
 * Resolve the tier, honouring an explicit choice over the machine's memory.
 * @param config - validated configuration.
 * @returns the tier this installation runs.
 */
function resolveTier(config) {
    return config.deviceTier === 'auto' ? classifyDevice(totalmem()) : config.deviceTier;
}
/**
 * Register the enabled models as separate providers and install the selection lock.
 * @param ctx - host registry, subprocess owner and logger.
 * @param config - validated configuration.
 */
export function apply(ctx, given) {
    // The App may hand over a bionic runtime through the environment; folding it in here means the
    // probe, the build and the runtime lookup all see the same directory.
    const config = withSuppliedRuntime(given);
    validateConfig(config);
    const manifest = loadManifest();
    const tier = resolveTier(config);
    const policy = tierPolicy(tier);
    const enabled = enabledModelIds(config.enabledModels);
    const runnable = availableModels(enabled, tier);
    const skipped = enabled.filter((id) => !runnable.includes(id));
    if (skipped.length > 0) {
        ctx.logger.warn(`speech-multi skipped ${skipped.join(', ')} on the ${tier} device tier`);
    }
    const maxRecordingSeconds = config.maxRecordingSeconds ?? policy.maxRecordingSeconds;
    const shared = { manifest, deviceTier: tier, maxRecordingSeconds };
    const providers = runnable.flatMap((id) => {
        const model = findModel(id);
        return model === undefined ? [] : [new ModelProvider(ctx, config, model, shared)];
    });
    const gpu = enabledGpuProviders(ctx, config, manifest);
    const mimo = enabledMimoProviders(ctx, config, shared);
    const lock = readLock(config.lockFile, ctx.logger, runnable);
    ctx.effect(() => {
        const gpuRegistrations = gpu.map((provider) => ctx.speechToText.register({
            info: gpuProviderInfo(provider.spec, provider.device.capabilities),
            preparation: provider,
            transcribe: async (input, signal) => await provider.transcribe(input, signal),
        }));
        for (const provider of gpu)
            provider.inspect();
        const mimoRegistrations = mimo.map((provider) => ctx.speechToText.register({
            info: mimoProviderInfo(provider.spec),
            preparation: provider,
            transcribe: async (input, signal) => await provider.transcribe(input, signal),
        }));
        for (const provider of mimo)
            provider.inspect();
        if (mimo.length > 0) {
            ctx.logger.info(`speech-multi mimo: registered ${mimo.map((provider) => provider.spec.id).join(', ')}`);
        }
        // A killed DSH leaves its server holding the card; take that memory back before starting more.
        // Detached because activation is synchronous: the cleanup only signals processes it verified.
        void cleanupOrphans(config.dataRoot).then((orphans) => {
            if (orphans.length > 0)
                ctx.logger.warn(`speech-multi stopped ${orphans.length} leftover runtime process(es)`);
        }, (error) => {
            ctx.logger.warn(`speech-multi could not clean up a previous runtime: ${String(error)}`);
        });
        // One provider builds the shared runtime; the rest must notice it is there.
        const stopWatching = onRuntimeAvailable(() => {
            for (const provider of gpu)
                provider.refresh();
            for (const provider of mimo)
                provider.refresh();
        });
        const unregisters = providers.map((provider) => ctx.speechToText.register({
            info: providerInfo(provider.model),
            preparation: provider,
            transcribe: async (input, signal) => await provider.transcribe(input, signal),
        }));
        for (const provider of providers)
            provider.inspect();
        if (lock !== undefined) {
            ctx.logger.info(`speech-multi lock active (${lock.mode}): ${lock.modelId} via ${config.lockFile}`);
        }
        const releaseLock = lock === undefined ? () => { } : installLock({
            speechToText: ctx.speechToText,
            logger: ctx.logger,
        }, lock);
        return async () => {
            stopWatching();
            releaseLock();
            const removals = [...gpuRegistrations, ...unregisters, ...mimoRegistrations].map((unregister) => unregister());
            await Promise.all(providers.map(async (provider) => await provider.dispose()));
            await Promise.all(mimo.map(async (provider) => await provider.dispose()));
            // Unloading the plugin must take the resident GPU model with it, or the device stays reserved
            // until the process exits.
            await shutdownGpu(config.dataRoot);
            await Promise.all(removals);
        };
    });
}
/**
 * Register the GPU providers this machine can run.
 *
 * A provider only appears when a backend is installed and the device has room for the model, so a
 * machine without a usable GPU simply never sees them. Registration is skipped entirely when the
 * feature is turned off, which also keeps the compilation step from ever running.
 * @param ctx - host registry and logger.
 * @param config - validated configuration.
 * @param manifest - published assets.
 * @returns one provider per runnable model, largest first.
 */
function enabledGpuProviders(ctx, config, manifest) {
    if (!config.gpuEnabled)
        return [];
    const profile = hostProfile(config);
    if (profile.runtimeSource === 'build' && profile.runtimePreference === 'build-first') {
        // The runtime has to be compiled before anything can enumerate the GPU, so the device cannot be
        // known yet. Registering every model and resolving the device during preparation is what puts
        // the settings page in front of the user instead of leaving them with CPU decoders alone.
        const backend = config.gpuBackend ?? 'opencl';
        const pending = { backend, name: 'pending', vramBytes: 0 };
        ctx.logger.info(`speech-multi gpu: ${profile.id} host, ${backend} runtime will be built; models offered for preparation`);
        return [...GPU_MODELS].map((spec) => new GpuProvider(ctx, config, spec, pending, manifest));
    }
    const detected = detectGpu(config.gpuBackend, profile, config.gpuDeviceClass);
    if (detected === undefined) {
        // Silence here reads as "this plugin has no GPU support", which is not the same as "this machine
        // has no usable GPU" — the difference decides whether the user goes looking for a driver.
        ctx.logger.info('speech-multi gpu: no usable discrete GPU found, registering only the CPU decoders');
        return [];
    }
    const device = config.gpuVramOverrideBytes === undefined
        ? detected
        : { ...detected, vramBytes: config.gpuVramOverrideBytes };
    const runnable = runnableGpuModels(device.vramBytes, device.capabilities);
    if (runnable.length === 0) {
        ctx.logger.warn(`speech-multi found ${device.name} with ${(device.vramBytes / 1e9).toFixed(1)} GB, too small for any GPU model`);
        return [];
    }
    const withheld = runnableGpuModels(device.vramBytes).length - runnable.length;
    const note = withheld > 0 ? `, ${withheld} withheld by capability` : '';
    ctx.logger.info(`speech-multi gpu: ${device.name} via ${device.backend} on ${profile.id}, ${(device.vramBytes / 1e9).toFixed(1)} GB, ${runnable.length} model(s) offered${note}`);
    return runnable.map((spec) => new GpuProvider(ctx, config, spec, device, manifest));
}
/**
 * Register the MiMo providers this machine can hold.
 *
 * A configured runtime is used as-is, but still has to fit in GPU memory. Without one, a provider
 * appears only when the detected backend can compile CrispASR from source, at least one runnable
 * model pair is present, and the device has room for that quantisation. Preparation then compiles
 * the pinned CrispASR source on this machine. Missing model files still show as unprepared.
 * @param ctx - host registry and logger.
 * @param config - validated configuration.
 * @param shared - tier recording limit shared with the other local providers.
 * @returns one provider per runnable MiMo variant.
 */
function enabledMimoProviders(ctx, config, shared) {
    if (!config.mimoEnabled)
        return [];
    const profile = hostProfile(config);
    const detected = detectGpu(config.gpuBackend, profile, config.gpuDeviceClass);
    if (detected === undefined) {
        ctx.logger.info('speech-multi mimo: no usable GPU found, hiding MiMo providers');
        return [];
    }
    const device = config.gpuVramOverrideBytes === undefined
        ? detected
        : { ...detected, vramBytes: config.gpuVramOverrideBytes };
    const runnable = runnableMimoModels(device.vramBytes, device.capabilities);
    if (runnable.length === 0) {
        ctx.logger.warn(`speech-multi found ${device.name} with ${(device.vramBytes / 1e9).toFixed(1)} GB, too small for any MiMo model`);
        return [];
    }
    const binary = mimoBinaryPath(config);
    if (!existsSync(binary)) {
        if (config.mimoBinary !== undefined) {
            ctx.logger.warn(`speech-multi mimo: CrispASR binary not found: ${binary}`);
            return [];
        }
        const root = mimoModelRoot(config);
        const hasModels = runnable.some((spec) => existsSync(join(root, spec.mainFile)) && existsSync(join(root, spec.tokenizerFile)));
        if (!hasModels)
            return [];
        if (!supportsCrispSourceBuild(detected.backend)) {
            ctx.logger.info(`speech-multi mimo: no source build for the ${detected.backend} backend, hiding MiMo providers`);
            return [];
        }
        ctx.logger.info('speech-multi mimo: CrispASR runtime is absent; it will be built from source on preparation');
    }
    const withheld = MIMO_MODELS.length - runnable.length;
    const note = withheld > 0 ? `, ${withheld} hidden by memory/capability` : '';
    ctx.logger.info(`speech-multi mimo: ${runnable.map((spec) => spec.id).join(', ')} offered on ${device.name} (${(device.vramBytes / 1e9).toFixed(1)} GB)${note}`);
    return runnable.map((spec) => new MimoProvider(ctx, config, spec, shared.maxRecordingSeconds));
}
//# sourceMappingURL=index.js.map