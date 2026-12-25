/** Options for resolving the engine binary; tests inject the platform and package root. */
export interface EngineBinaryOptions {
    readonly env?: NodeJS.ProcessEnv | undefined;
    readonly platform?: NodeJS.Platform | undefined;
    readonly arch?: string | undefined;
    readonly packageRoot?: string | undefined;
}
/**
 * Resolve the engine executable for this host.
 *
 * `DSH_SPEECH_ENGINE_BIN` wins when it names an existing file; otherwise the bundled
 * `bin/<platform>-<arch>/dsh-speech-engine(.exe)` must exist. There is no download fallback: a
 * missing binary is a packaging error, and fetching one at activation time would defeat the
 * self-contained plugin package.
 * @param options - environment, platform and package root overrides for tests.
 * @returns the absolute path of the engine binary.
 * @throws when neither the environment variable nor the bundled binary exists.
 */
export declare function resolveEngineBinary(options?: EngineBinaryOptions): string;
