import { ModelProvider } from "../provider.js";
import { GpuProvider } from "../gpu/provider.js";
import { MimoProvider } from "../mimo/provider.js";
import { XasrProvider } from "../xasr/provider.js";
/**
 * Create one provider instance for a backend.
 * @param descriptor - visible provider descriptor.
 * @param config - effective engine configuration.
 * @param ctx - logger/subprocess object.
 * @param manifest - shipped asset manifest.
 * @param visible - resolved visible providers (device facts and tier).
 * @param resolved - the chosen provider's resolved facts.
 * @returns the provider implementation.
 */
export function createProviderInstance(descriptor, config, ctx, manifest, visible, resolved) {
    const context = ctx;
    switch (descriptor.kind) {
        case 'onnx': {
            const model = descriptor.model;
            if (model === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no model descriptor`);
            return new ModelProvider(context, config, model, {
                manifest,
                deviceTier: visible.tier,
                maxRecordingSeconds: visible.maxRecordingSeconds,
            });
        }
        case 'gpu': {
            const spec = descriptor.gpuSpec;
            if (spec === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no GPU spec`);
            if (resolved.device === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no resolved GPU device`);
            return new GpuProvider(context, config, spec, resolved.device, manifest, visible.maxRecordingSeconds);
        }
        case 'mimo': {
            const spec = descriptor.mimoSpec;
            if (spec === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no MiMo spec`);
            return new MimoProvider(context, config, spec, visible.maxRecordingSeconds, manifest);
        }
        case 'xasr': {
            const spec = descriptor.xasrSpec;
            if (spec === undefined)
                throw new Error(`speech-multi provider ${descriptor.id} has no X-ASR spec`);
            return new XasrProvider(context, config, spec, visible.maxRecordingSeconds);
        }
    }
}
//# sourceMappingURL=provider-factory.js.map