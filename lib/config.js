/** Deployment configuration for the local recognizers. */
import { cpus, homedir, totalmem } from 'node:os';
import { isAbsolute, join, resolve } from 'node:path';
import z from '@deepseek-ai/schemastery';
const MODEL_IDS = ['multi-xasr', 'multi-funasr'];
/**
 * Model ids in priority order.
 * @returns the ordered id list.
 */
export function modelIds() {
    return MODEL_IDS;
}
/**
 * Whether a value is one of this plugin's model ids.
 * @param value - candidate id.
 * @returns true when the catalog contains it.
 */
export function isModelId(value) {
    return MODEL_IDS.includes(value);
}
/** Largest delay `setTimeout` accepts. */
const MAX_TIMER_DELAY_MS = 2_147_483_647;
/** Most hotword terms a configuration may hold. */
const HOTWORD_CONFIG_LIMIT = 400;
/** Release that serves the archives listed in `runtime/assets.json`. */
export const DEFAULT_RELEASE_BASE_URL = 'https://github.com/744855705/dsh-speech-multi/releases/download/models-v1';
/** Expand a leading `~` against the operating-system home. */
function expandHome(value, home) {
    if (value === '~')
        return home;
    if (value.startsWith('~/') || value.startsWith('~\\'))
        return join(home, value.slice(2));
    return value;
}
/**
 * Resolve the harness home shared by every profile: `$DSH_HOME`, otherwise `~/.dsh`.
 * @param env - environment to read.
 * @param home - operating-system home.
 * @returns the absolute harness home.
 */
export function defaultHarnessHome(env = process.env, home = homedir()) {
    const configured = env.DSH_HOME?.trim();
    return resolve(configured === undefined || configured.length === 0 ? join(home, '.dsh') : expandHome(configured, home));
}
/**
 * Cache root shared by every profile, independent of the profile directory.
 * @param env - environment to read.
 * @param home - operating-system home.
 * @returns the absolute model root.
 */
export function defaultDataRoot(env = process.env, home = homedir()) {
    return join(defaultHarnessHome(env, home), 'speech-to-text', 'multi');
}
/**
 * Lock file outside the profile, so a profile refresh cannot remove it.
 * @param env - environment to read.
 * @param home - operating-system home.
 * @returns the absolute lock-file path.
 */
export function defaultLockFile(env = process.env, home = homedir()) {
    return join(defaultHarnessHome(env, home), 'speech-multi-lock.json');
}
const DEFAULT_MODELS = [...modelIds()];
/**
 * Keepalive interval appropriate for this machine.
 *
 * Only the Intel Mac Metal path needs it: the driver there reclaims an idle model, which costs about
 * a second on the next recording. Apple Silicon and the vendor stacks on other systems keep the
 * weights themselves, so the default is off rather than paying to hold memory nobody asked for.
 * @param platform - host platform.
 * @param architecture - host architecture.
 * @returns seconds between keepalive requests, or zero when it is not needed.
 */
export function defaultKeepAliveSeconds(platform = process.platform, architecture = process.arch) {
    return platform === 'darwin' && architecture === 'x64' ? 3 : 0;
}
/**
 * Compiler processes to use by default.
 *
 * One compiler per two gigabytes of memory, capped by the core count. A sixteen-core machine with
 * sixteen gigabytes spends its build swapping instead of compiling and finishes later than one
 * running eight at a time; a machine with ample memory keeps every core busy.
 * @param cores - available cores.
 * @param memoryBytes - total memory.
 * @returns a job count between one and the core count.
 */
export function defaultBuildJobs(cores = cpus().length, memoryBytes = totalmem()) {
    const byMemory = Math.floor(memoryBytes / (2 * 1024 ** 3));
    return Math.max(1, Math.min(cores, byMemory));
}
/** Schema validated at plugin activation. */
export const Config = z.object({
    enabledModels: z.array(z.string().min(1)).default(DEFAULT_MODELS),
    dataRoot: z.string().min(1).default(defaultDataRoot()),
    releaseBaseUrl: z.string().min(1).default(DEFAULT_RELEASE_BASE_URL),
    lockFile: z.string().min(1).default(defaultLockFile()),
    deviceTier: z.union([z.const('auto'), z.const('light'), z.const('standard'), z.const('large')]).default('auto'),
    threads: z.natural().min(1).default(8),
    /** Extra hotwords appended to the built-in developer vocabulary. */
    hotwords: z.array(z.string().min(1)).max(HOTWORD_CONFIG_LIMIT).default([]),
    /** Turns the whole hotword list off, keeping the configuration intact. */
    hotwordsEnabled: z.boolean().default(true),
    /**
     * Families that receive the hotword list. Only Fun-ASR reads them as a prompt; X-ASR would
     * have to switch to beam search to use them, which measured worse than greedy on dictation.
     */
    hotwordsModels: z.array(z.string().min(1)).default(['funasr']),
    vadThreshold: z.number().min(0).max(1).default(0.5),
    minSilenceSeconds: z.number().min(0.01).default(0.8),
    minSpeechSeconds: z.number().min(0).default(0.1),
    maxSpeechSeconds: z.number().min(1).max(120).default(29.45),
    maxRecordingSeconds: z.union([z.natural().min(10), z.const(undefined)]),
    maxAudioBytes: z.natural().min(46).default(16 * 1024 * 1024),
    prepareTimeoutMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(3_600_000),
    inferenceTimeoutMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(600_000),
    idleTimeoutMs: z.natural().max(MAX_TIMER_DELAY_MS).default(7_200_000),
    maxPending: z.natural().min(1).default(2),
    graceMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(1000),
    maxLogBytes: z.natural().min(1).default(64 * 1024),
    maxResponseBytes: z.natural().min(1).default(256 * 1024),
    progressIntervalMs: z.natural().min(1).max(MAX_TIMER_DELAY_MS).default(150),
    downloadSegments: z.natural().min(1).max(16).default(8),
    buildJobs: z.natural().min(1).max(64).default(defaultBuildJobs()),
    gpuEnabled: z.boolean().default(true),
    gpuLocalRoot: z.union([z.string().min(1), z.const(undefined)]),
    gpuBinary: z.union([z.string().min(1), z.const(undefined)]),
    keepAliveSeconds: z.natural().max(60).default(defaultKeepAliveSeconds()),
    gpuDeviceClass: z.union([z.const('auto'), z.const('discrete'), z.const('integrated')]).default('auto'),
    gpuRuntimeDir: z.union([z.string().min(1), z.const(undefined)]),
    gpuToolchainRoot: z.union([z.string().min(1), z.const(undefined)]),
    gpuBackend: z.union([z.const('metal'), z.const('hip'), z.const('cuda'), z.const('vulkan'), z.const('opencl'), z.const(undefined)]),
    gpuVramOverrideBytes: z.union([z.natural(), z.const(undefined)]),
    mimoEnabled: z.boolean().default(true),
    mimoBinary: z.union([z.string().min(1), z.const(undefined)]),
    mimoLocalRoot: z.union([z.string().min(1), z.const(undefined)]),
});
/**
 * Validate deployment-varying choices before registration.
 * @param config - schema-validated configuration.
 * @throws when a path is relative, a model id is unknown, or the release URL is unusable.
 */
export function validateConfig(config) {
    // A relative path would resolve against wherever the engine was started, which is not a place the
    // user chose; the runtime and the data directory both have to be named outright.
    for (const path of [config.dataRoot, config.lockFile, config.gpuLocalRoot, config.gpuRuntimeDir,
        config.gpuToolchainRoot, config.gpuBinary, config.mimoBinary, config.mimoLocalRoot]
        .filter((value) => value !== undefined)) {
        if (!isAbsolute(path))
            throw new Error(`speech-multi paths must be absolute: ${path}`);
    }
    const known = new Set(modelIds());
    for (const id of config.enabledModels) {
        if (!known.has(id))
            throw new Error(`speech-multi does not register ${id}`);
    }
    if (config.enabledModels.length === 0)
        throw new Error('speech-multi requires at least one model');
    let url;
    try {
        url = new URL(config.releaseBaseUrl);
    }
    catch (error) {
        throw new Error('speech-multi releaseBaseUrl is not a valid URL', { cause: error });
    }
    if (url.protocol !== 'https:' || url.username !== '' || url.password !== '') {
        throw new Error('speech-multi releaseBaseUrl must be HTTPS without credentials');
    }
}
/**
 * Narrow the configured ids to real catalog ids.
 * @param ids - configured ids, already validated.
 * @returns the same list typed as model ids.
 */
export function enabledModelIds(ids) {
    return ids.filter((id) => modelIds().includes(id));
}
//# sourceMappingURL=config.js.map