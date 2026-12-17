/** Locate the Windows remote helper built by the Windows IME package. */
import { existsSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

export const WINDOWS_REMOTE_HELPER_NAME = 'dsh-speech-ime-remote-helper.exe'

function packageRoot(): string {
  let directory = dirname(fileURLToPath(import.meta.url))
  for (let depth = 0; depth < 10; depth += 1) {
    if (existsSync(join(directory, 'package.json'))) return directory
    const parent = dirname(directory)
    if (parent === directory) break
    directory = parent
  }
  return directory
}

/** Absolute path of the helper, or null when it has not been built. */
export function windowsRemoteHelperPath(environment: NodeJS.ProcessEnv = process.env): string | null {
  const override = environment.DSH_SPEECH_REMOTE_HELPER?.trim()
  if (override !== undefined && override.length > 0) return existsSync(override) ? override : null
  const root = packageRoot()
  const candidates = [
    join(root, 'native', WINDOWS_REMOTE_HELPER_NAME),
    join(root, 'build', 'win32', WINDOWS_REMOTE_HELPER_NAME),
    join(root, 'ime', 'windows', 'build', 'Release', WINDOWS_REMOTE_HELPER_NAME),
  ]
  return candidates.find(candidate => existsSync(candidate)) ?? null
}

/** What the settings page should say when the helper is not present. */
export function windowsRemoteHelperProblem(environment: NodeJS.ProcessEnv = process.env): string | null {
  if (windowsRemoteHelperPath(environment) !== null) return null
  return 'the Windows remote helper is not built; build the dsh-speech-ime-remote-helper CMake target on Windows'
}
