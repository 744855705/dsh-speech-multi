/**
 * One provider catalog for the plugin, the engine and the IME.
 *
 * Before this module the plugin assembled providers in several loops and hid two of them behind
 * separate switches. Every consumer now reads the same descriptors and the same visibility gate;
 * flipping one descriptor's `hidden` flag is the only way to expose a withdrawn provider.
 */
import { existsSync } from 'node:fs';
import { totalmem } from 'node:os';
import { availableModels, classifyDevice, tierPolicy } from "../device.js";
import { MODELS, modelIds } from "../catalog.js";
import { hostProfile } from "../gpu/host.js";
import { detectGpu } from "../gpu/backend.js";
import { GPU_MODELS, runnableGpuModels } from "../gpu/spec.js";
import { MIMO_LANGUAGES, MIMO_MODELS, mimoBinaryPath, runnableMimoModels } from "../mimo/spec.js";
import { supportsCrispSourceBuild } from "../mimo/build.js";
import { XASR_LANGUAGES, XASR_MODELS, runnableXasrGpuModels } from "../xasr/spec.js";
/**
 * Provider ids withdrawn from registration.
 *
 * Fun-ASR was abandoned, and the CrispASR-backed X-ASR providers measured slower and less
 * accurate than the ONNX provider. They stay in the source tree for a future reconsideration;
 * there is deliberately no runtime switch.
 */
export const HIDDEN_PROVIDER_IDS = new Set([
    'multi-funasr',
    'multi-xasr-q8-cpu',
    'multi-xasr-q8-gpu',
    'multi-xasr-f16-gpu',
]);
const SILENT_LOGGER = { info: () => { }, warn: () => { } };
function onnxDescriptors() {
    return MODELS.map((model) => ({
        id: model.id,
        kind: 'onnx',
        runtime: 'sherpa-onnx',
        device: 'cpu',
        hidden: HIDDEN_PROVIDER_IDS.has(model.id),
        displayName: model.displayName,
        languages: model.languages,
        expectedMemoryBytes: model.expectedMemoryBytes,
        recommendedDiskBytes: model.recommendedDiskBytes,
        model,
    }));
}
function gpuDescriptors() {
    return GPU_MODELS.map((spec) => ({
        id: spec.id,
        kind: 'gpu',
        runtime: 'llama.cpp',
        device: 'gpu',
        hidden: HIDDEN_PROVIDER_IDS.has(spec.id),
        displayName: spec.label,
        languages: ['auto', 'zh', 'en'],
        expectedMemoryBytes: spec.expectedMemoryBytes,
        requiredBytes: spec.requiredBytes,
        recommendedDiskBytes: spec.recommendedDiskBytes,
        gpuSpec: spec,
    }));
}
function mimoDescriptors() {
    return MIMO_MODELS.map((spec) => ({
        id: spec.id,
        kind: 'mimo',
        runtime: 'crispasr',
        device: 'gpu',
        hidden: HIDDEN_PROVIDER_IDS.has(spec.id),
        displayName: spec.displayName,
        languages: [...MIMO_LANGUAGES],
        expectedMemoryBytes: spec.requiredBytes,
        requiredBytes: spec.requiredBytes,
        mimoSpec: spec,
    }));
}
function xasrDescriptors() {
    return XASR_MODELS.map((spec) => ({
        id: spec.id,
        kind: 'xasr',
        runtime: 'crispasr',
        device: spec.device,
        hidden: HIDDEN_PROVIDER_IDS.has(spec.id),
        displayName: spec.displayName,
        languages: [...XASR_LANGUAGES],
        expectedMemoryBytes: spec.requiredBytes ?? 0,
        requiredBytes: spec.requiredBytes,
        recommendedDiskBytes: spec.recommendedDiskBytes,
        xasrSpec: spec,
    }));
}
/** Every known provider, hidden or not, in catalog definition order. */
export const ALL_PROVIDERS = [
    ...onnxDescriptors(),
    ...gpuDescriptors(),
    ...mimoDescriptors(),
    ...xasrDescriptors(),
];
/**
 * Look up a provider regardless of visibility; a backend still checks `hidden` before serving.
 * @param id - provider id.
 * @returns the descriptor or undefined.
 */
export function findProviderDescriptor(id) {
    return ALL_PROVIDERS.find((descriptor) => descriptor.id === id);
}
function resolveTier(config, totalMemoryBytes) {
    return config.deviceTier === 'auto' ? classifyDevice(totalMemoryBytes) : config.deviceTier;
}
function gpuDevice(config, options, logger) {
    if (options.detect !== undefined)
        return options.detect(config);
    const profile = hostProfile(config, options.platform);
    const detected = detectGpu(config.gpuBackend, profile, config.gpuDeviceClass);
    if (detected === undefined) {
        logger.info('speech-multi gpu: no usable discrete GPU found, registering only the CPU decoders');
        return undefined;
    }
    return config.gpuVramOverrideBytes === undefined
        ? detected
        : { ...detected, vramBytes: config.gpuVramOverrideBytes };
}
/**
 * Resolve the providers this host should offer, in registration order.
 *
 * The order is preserved from the original registration path (GPU, MiMo, X-ASR, ONNX) so the
 * settings list does not reshuffle when the code is shared with the engine.
 * @param config - validated plugin or engine configuration.
 * @param options - optional logger, platform, memory and detection overrides.
 * @returns visible providers and the IME's default provider.
 */
export function resolveVisibleProviders(config, options = {}) {
    const logger = options.logger ?? SILENT_LOGGER;
    const platform = options.platform ?? process.platform;
    const memory = options.totalMemoryBytes ?? totalmem();
    const tier = resolveTier(config, memory);
    const policy = tierPolicy(tier);
    const maxRecordingSeconds = config.maxRecordingSeconds ?? policy.maxRecordingSeconds;
    const gpuProviders = [];
    const mimoProviders = [];
    const xasrProviders = [];
    const onnxProviders = [];
    const profile = hostProfile(config, platform);
    let gpuProbed = false;
    let cachedRawGpu;
    const detectOnce = () => {
        if (!gpuProbed) {
            gpuProbed = true;
            cachedRawGpu = options.detect !== undefined
                ? options.detect(config)
                : detectGpu(config.gpuBackend, profile, config.gpuDeviceClass);
        }
        return cachedRawGpu;
    };
    if (config.gpuEnabled) {
        if (profile.runtimeSource === 'build' && profile.runtimePreference === 'build-first') {
            const backend = config.gpuBackend ?? 'opencl';
            const pending = { backend, name: 'pending', vramBytes: 0 };
            logger.info(`speech-multi gpu: ${profile.id} host, ${backend} runtime will be built; models offered for preparation`);
            for (const descriptor of ALL_PROVIDERS.filter((item) => item.kind === 'gpu' && !item.hidden)) {
                gpuProviders.push({ descriptor, device: pending });
            }
        }
        else {
            const detected = detectOnce();
            if (detected === undefined) {
                logger.info('speech-multi gpu: no usable discrete GPU found, registering only the CPU decoders');
            }
            else {
                const device = config.gpuVramOverrideBytes === undefined
                    ? detected
                    : { ...detected, vramBytes: config.gpuVramOverrideBytes };
                const runnable = runnableGpuModels(device.vramBytes, device.capabilities);
                if (runnable.length === 0) {
                    logger.warn(`speech-multi found ${device.name} with ${(device.vramBytes / 1e9).toFixed(1)} GB, too small for any GPU model`);
                }
                else {
                    const withheld = runnableGpuModels(device.vramBytes).length - runnable.length;
                    const note = withheld > 0 ? `, ${withheld} withheld by capability` : '';
                    logger.info(`speech-multi gpu: ${device.name} via ${device.backend} on ${profile.id}, ${(device.vramBytes / 1e9).toFixed(1)} GB, ${runnable.length} model(s) offered${note}`);
                    for (const spec of runnable) {
                        const descriptor = findProviderDescriptor(spec.id);
                        if (descriptor !== undefined && !descriptor.hidden) {
                            gpuProviders.push({ descriptor, device, capabilities: device.capabilities });
                        }
                    }
                }
            }
        }
    }
    if (config.mimoEnabled) {
        const detected = detectOnce();
        if (detected === undefined) {
            logger.info('speech-multi mimo: no usable GPU found, hiding MiMo providers');
        }
        else {
            const device = config.gpuVramOverrideBytes === undefined
                ? detected
                : { ...detected, vramBytes: config.gpuVramOverrideBytes };
            const runnable = runnableMimoModels(device.vramBytes, device.capabilities);
            if (runnable.length === 0) {
                logger.warn(`speech-multi found ${device.name} with ${(device.vramBytes / 1e9).toFixed(1)} GB, too small for any MiMo model`);
            }
            else {
                let available = true;
                const binary = mimoBinaryPath(config);
                if (!existsSync(binary)) {
                    if (config.mimoBinary !== undefined) {
                        logger.warn(`speech-multi mimo: CrispASR binary not found: ${binary}`);
                        available = false;
                    }
                    else if (!supportsCrispSourceBuild(detected.backend)) {
                        logger.info(`speech-multi mimo: no source build for the ${detected.backend} backend, hiding MiMo providers`);
                        available = false;
                    }
                    else {
                        logger.info('speech-multi mimo: CrispASR runtime is absent; it will be built from source on preparation');
                    }
                }
                if (available) {
                    const withheld = MIMO_MODELS.length - runnable.length;
                    const note = withheld > 0 ? `, ${withheld} hidden by memory/capability` : '';
                    logger.info(`speech-multi mimo: ${runnable.map((spec) => spec.id).join(', ')} offered on ${device.name} (${(device.vramBytes / 1e9).toFixed(1)} GB)${note}`);
                    for (const spec of runnable) {
                        const descriptor = findProviderDescriptor(spec.id);
                        if (descriptor !== undefined && !descriptor.hidden) {
                            mimoProviders.push({ descriptor, device });
                        }
                    }
                }
            }
        }
    }
    const visibleXasr = xasrDescriptors().filter((descriptor) => !descriptor.hidden);
    if (visibleXasr.length > 0) {
        const detected = detectOnce();
        let gpuRunnable = [];
        let device;
        if (detected === undefined) {
            logger.info('speech-multi xasr: no usable GPU found, registering CPU providers only');
        }
        else {
            device = config.gpuVramOverrideBytes === undefined
                ? detected
                : { ...detected, vramBytes: config.gpuVramOverrideBytes };
            gpuRunnable = runnableXasrGpuModels(device.vramBytes, device.capabilities);
            if (gpuRunnable.length === 0) {
                logger.warn(`speech-multi found ${device.name} with ${(device.vramBytes / 1e9).toFixed(1)} GB, too small for any X-ASR GPU model`);
            }
            else {
                logger.info(`speech-multi xasr: ${gpuRunnable.map((spec) => spec.id).join(', ')} offered on ${device.name} (${(device.vramBytes / 1e9).toFixed(1)} GB)`);
            }
        }
        for (const descriptor of visibleXasr) {
            const spec = descriptor.xasrSpec;
            if (spec === undefined)
                continue;
            if (spec.device === 'cpu' || gpuRunnable.some((item) => item.id === spec.id)) {
                xasrProviders.push({
                    descriptor,
                    ...device === undefined ? {} : { device },
                    ...device?.capabilities === undefined ? {} : { capabilities: device.capabilities },
                });
            }
        }
    }
    const enabled = config.enabledModels.filter((id) => !HIDDEN_PROVIDER_IDS.has(id));
    const runnableOnnx = availableModels(enabled, tier);
    const skipped = enabled.filter((id) => !runnableOnnx.includes(id));
    if (skipped.length > 0)
        logger.warn(`speech-multi skipped ${skipped.join(', ')} on the ${tier} device tier`);
    for (const id of runnableOnnx) {
        const descriptor = findProviderDescriptor(id);
        if (descriptor !== undefined && descriptor.kind === 'onnx' && !descriptor.hidden) {
            onnxProviders.push({ descriptor });
        }
    }
    const all = [...gpuProviders, ...mimoProviders, ...xasrProviders, ...onnxProviders];
    const byId = new Map(all.map((provider) => [provider.descriptor.id, provider]));
    const defaultImeProviderId = pickImeDefault([...all]);
    return { all, byId, defaultImeProviderId, tier, maxRecordingSeconds };
}
/**
 * Pick the IME's default provider: the visible CPU provider with the smallest advertised memory.
 * @param providers - visible providers.
 * @returns the provider id, or undefined when no CPU provider is visible.
 */
export function pickImeDefault(providers) {
    const cpu = providers
        .filter((provider) => provider.descriptor.device === 'cpu' && !provider.descriptor.hidden)
        .sort((left, right) => left.descriptor.expectedMemoryBytes - right.descriptor.expectedMemoryBytes);
    return cpu[0]?.descriptor.id;
}
/** Ids of visible providers, in registration order. */
export function visibleProviderIds(config, options = {}) {
    return resolveVisibleProviders(config, options).all.map((provider) => provider.descriptor.id);
}
/**
 * Resolve one provider for a backend without probing unrelated GPU subsystems.
 *
 * The plugin already filtered the roster for its own settings; the backend still re-checks the
 * shared gates (hidden flag, machine switches, device capacity) so a stale or forged client
 * request cannot start a provider the host does not offer. In particular it does not read the
 * plugin-only `enabledModels`, which must not hide a provider from the IME.
 * @param config - effective engine configuration.
 * @param providerId - provider to resolve.
 * @param options - logger, platform, memory and detection overrides.
 * @returns the resolved provider or undefined when it is not offered here.
 */
export function resolveBackendProvider(config, providerId, options = {}) {
    const descriptor = findProviderDescriptor(providerId);
    if (descriptor === undefined || descriptor.hidden)
        return undefined;
    const logger = options.logger ?? SILENT_LOGGER;
    const platform = options.platform ?? process.platform;
    const memory = options.totalMemoryBytes ?? totalmem();
    const tier = resolveTier(config, memory);
    const policy = tierPolicy(tier);
    const maxRecordingSeconds = config.maxRecordingSeconds ?? policy.maxRecordingSeconds;
    let resolved;
    if (descriptor.kind === 'onnx') {
        if (policy.models.includes(descriptor.id))
            resolved = { descriptor };
    }
    else if (descriptor.kind === 'gpu') {
        if (!config.gpuEnabled)
            return undefined;
        const profile = hostProfile(config, platform);
        if (profile.runtimeSource === 'build' && profile.runtimePreference === 'build-first') {
            const backend = config.gpuBackend ?? 'opencl';
            const pending = { backend, name: 'pending', vramBytes: 0 };
            if (GPU_MODELS.some((spec) => spec.id === descriptor.id))
                resolved = { descriptor, device: pending };
        }
        else {
            const device = gpuDevice(config, options, logger);
            if (device !== undefined) {
                const runnable = runnableGpuModels(device.vramBytes, device.capabilities);
                if (runnable.some((spec) => spec.id === descriptor.id)) {
                    resolved = { descriptor, device, ...device.capabilities === undefined ? {} : { capabilities: device.capabilities } };
                }
            }
        }
    }
    else if (descriptor.kind === 'mimo') {
        if (!config.mimoEnabled)
            return undefined;
        const profile = hostProfile(config, platform);
        const detected = options.detect !== undefined ? options.detect(config) : detectGpu(config.gpuBackend, profile, config.gpuDeviceClass);
        if (detected === undefined)
            return undefined;
        const device = config.gpuVramOverrideBytes === undefined
            ? detected
            : { ...detected, vramBytes: config.gpuVramOverrideBytes };
        const runnable = runnableMimoModels(device.vramBytes, device.capabilities);
        if (!runnable.some((spec) => spec.id === descriptor.id))
            return undefined;
        const binary = mimoBinaryPath(config);
        if (!existsSync(binary)) {
            if (config.mimoBinary !== undefined)
                return undefined;
            if (!supportsCrispSourceBuild(detected.backend))
                return undefined;
        }
        resolved = { descriptor, device };
    }
    else {
        // X-ASR providers are hidden today; keep the backend gate ready for a future unhide.
        const profile = hostProfile(config, platform);
        const spec = descriptor.xasrSpec;
        if (spec === undefined)
            return undefined;
        if (spec.device === 'cpu') {
            resolved = { descriptor };
        }
        else {
            const detected = options.detect !== undefined ? options.detect(config) : detectGpu(config.gpuBackend, profile, config.gpuDeviceClass);
            if (detected !== undefined) {
                const device = config.gpuVramOverrideBytes === undefined
                    ? detected
                    : { ...detected, vramBytes: config.gpuVramOverrideBytes };
                if (runnableXasrGpuModels(device.vramBytes, device.capabilities).some((item) => item.id === spec.id)) {
                    resolved = { descriptor, device, ...device.capabilities === undefined ? {} : { capabilities: device.capabilities } };
                }
            }
        }
    }
    if (resolved === undefined)
        return undefined;
    const visible = {
        all: [resolved],
        byId: new Map([[resolved.descriptor.id, resolved]]),
        defaultImeProviderId: resolved.descriptor.device === 'cpu' ? resolved.descriptor.id : undefined,
        tier,
        maxRecordingSeconds,
    };
    return { provider: resolved, tier, maxRecordingSeconds, visible };
}
/** Hidden descriptors, kept for diagnostics and tests; never offered to clients. */
export function hiddenProviderDescriptors() {
    return ALL_PROVIDERS.filter((descriptor) => descriptor.hidden);
}
/** All ONNX model ids the catalog still knows (including hidden ones). */
export function knownModelIds() {
    return modelIds();
}
//# sourceMappingURL=catalog.js.map