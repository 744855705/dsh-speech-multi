/** Locate the native engine binary shipped with the plugin; never download one. */
import { existsSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

/** Options for resolving the engine binary; tests inject the platform and package root. */
export interface EngineBinaryOptions {
  readonly env?: NodeJS.ProcessEnv | undefined
  readonly platform?: NodeJS.Platform | undefined
  readonly arch?: string | undefined
  readonly packageRoot?: string | undefined
}

function defaultPackageRoot(): string {
  // Both src/engine/binary.ts and lib/engine/binary.js sit two levels below the package root.
  return fileURLToPath(new URL('../../', import.meta.url))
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
export function resolveEngineBinary(options: EngineBinaryOptions = {}): string {
  const env = options.env ?? process.env
  const configured = env.DSH_SPEECH_ENGINE_BIN?.trim()
  if (configured !== undefined && configured.length > 0 && existsSync(configured)) return resolve(configured)
  const platform = options.platform ?? process.platform
  const arch = options.arch ?? process.arch
  const root = options.packageRoot ?? defaultPackageRoot()
  const name = platform === 'win32' ? 'dsh-speech-engine.exe' : 'dsh-speech-engine'
  const bundled = join(root, 'bin', `${platform}-${arch}`, name)
  if (existsSync(bundled)) return bundled
  const configuredNote = configured !== undefined && configured.length > 0
    ? ` DSH_SPEECH_ENGINE_BIN names ${configured}, which does not exist.`
    : ''
  throw new Error(
    `speech-multi could not find the bundled dsh-speech-engine at ${bundled}.${configuredNote} `
    + `Install a package build containing bin/${platform}-${arch}/${name} or set DSH_SPEECH_ENGINE_BIN; `
    + 'the plugin never downloads the engine at runtime.',
  )
}
