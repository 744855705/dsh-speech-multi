import { type Config } from '../config.ts';
/** Version written into the shared file. */
export declare const SHARED_CONFIG_VERSION = 1;
/** Fields that belong to the machine rather than to one client. */
export type SharedConfig = Pick<Config, 'dataRoot' | 'releaseBaseUrl' | 'deviceTier' | 'threads' | 'vadThreshold' | 'minSilenceSeconds' | 'minSpeechSeconds' | 'maxSpeechSeconds' | 'maxRecordingSeconds' | 'maxAudioBytes' | 'prepareTimeoutMs' | 'inferenceTimeoutMs' | 'idleTimeoutMs' | 'maxPending' | 'graceMs' | 'maxLogBytes' | 'maxResponseBytes' | 'progressIntervalMs' | 'downloadSegments' | 'buildJobs' | 'gpuEnabled' | 'gpuLocalRoot' | 'gpuBinary' | 'keepAliveSeconds' | 'gpuDeviceClass' | 'gpuRuntimeDir' | 'gpuToolchainRoot' | 'gpuVramOverrideBytes' | 'gpuBackend' | 'mimoEnabled' | 'mimoBinary' | 'mimoLocalRoot'>;
/** Raised when the shared file exists but cannot be trusted. */
export declare class SharedConfigError extends Error {
    constructor(message: string, options?: ErrorOptions);
}
/** Absolute path of the shared configuration file. */
export declare function sharedConfigPath(dataRoot: string): string;
/**
 * Pick the shared subset out of a plugin configuration.
 * @param config - full plugin configuration.
 * @returns the machine-level fields.
 */
export declare function sharedConfigFromPlugin(config: Config): SharedConfig;
/**
 * Default shared configuration for a standalone engine or IME install.
 * @param dataRoot - shared data directory.
 * @returns defaults as a full Config, then reduced to shared fields.
 */
export declare function defaultSharedConfig(dataRoot: string): SharedConfig;
/**
 * Fill plugin-only fields so the engine's provider modules can use the same Config type.
 * @param shared - shared configuration.
 * @param pluginFields - optional hotword fields for a direct provider call.
 * @returns a complete Config.
 */
export declare function sharedToConfig(shared: SharedConfig, pluginFields?: {
    readonly hotwords?: readonly string[] | undefined;
    readonly hotwordsEnabled?: boolean | undefined;
    readonly hotwordsModels?: readonly string[] | undefined;
}): Config;
/**
 * Write the shared configuration file atomically.
 *
 * The plugin calls this; there is no merge with unknown keys because the plugin is the single
 * writer. Unknown keys are dropped, which keeps a stale hand-edit from lingering forever.
 * @param config - full plugin configuration.
 */
export declare function writeSharedConfig(config: Config): Promise<void>;
/**
 * Synchronous write used at plugin activation, where the host expects `apply` to stay synchronous.
 * Atomic rename prevents half-written files; the plugin is the only writer, so no advisory lock
 * is needed here.
 * @param config - full plugin configuration.
 */
export declare function writeSharedConfigSync(config: Config): void;
/**
 * Read the shared configuration.
 *
 * A missing file means a fresh standalone install and yields defaults. A malformed or future
 * version is refused rather than silently ignored, so a client cannot run with settings the user
 * never chose.
 * @param dataRoot - shared data directory.
 * @returns the effective shared configuration.
 * @throws SharedConfigError when the file is present but damaged or from another schema version.
 */
export declare function readSharedConfig(dataRoot: string): Promise<SharedConfig>;
/**
 * Guard a writer against a concurrent writer from another process.
 * Kept here so clients that need a read-modify-write around the shared file use one helper.
 * @param dataRoot - shared data directory.
 * @param run - critical section.
 * @returns the section's result.
 */
export declare function withSharedConfigLock<T>(dataRoot: string, run: () => Promise<T>): Promise<T>;
