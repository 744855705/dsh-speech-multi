/**
 * Which backend this machine can offer.
 *
 * The platform directories are selected through this registry so the shared
 * remote code never names an OS at its call sites. Keeping the registry explicit
 * (instead of importing a computed `.ts` path) also lets the IME helper run from
 * its compiled output without a TypeScript loader.
 */
import { unsupported, type Backend } from './backend.ts'

interface PlatformModule {
  create(platform: string): Promise<Backend> | Backend
}

type PlatformLoader = () => Promise<PlatformModule>

const PLATFORMS: Readonly<Record<string, PlatformLoader>> = {
  linux: () => import('./linux/index.ts'),
  darwin: () => import('./darwin/index.ts'),
  win32: () => import('./win32/index.ts'),
}

/**
 * A platform module to load instead of the discovered one, for tests.
 * Read at call time because tests set it after this module was imported once.
 */
function override(): string | undefined {
  return process.env.DSH_SPEECH_REMOTE_PLATFORM_MODULE?.trim()
}

/**
 * Load the backend for this platform.
 * @param platform - defaults to the running one.
 * @returns the backend, or null when this build has none for the platform.
 */
export async function loadBackend(platform: string = process.platform): Promise<Backend | null> {
  const chosen = override()
  let module: PlatformModule | null
  if (chosen !== undefined && chosen.length > 0) {
    module = (await import(/* @vite-ignore */ chosen).catch(() => null)) as PlatformModule | null
  } else {
    const loader = PLATFORMS[platform]
    module = loader === undefined ? null : await loader().catch(() => null)
  }
  if (module === null || typeof module.create !== 'function') return null
  const backend = await module.create(platform)
  return assertBackend(backend, platform)
}

/**
 * Reject a backend that does not carry what the host will call.
 * @param value - what the platform returned.
 * @param platform - its name, for the message.
 * @returns the same value, once it is known to be usable.
 */
function assertBackend(value: unknown, platform: string): Backend {
  const backend = value as Partial<Backend> | null
  const missing = (['openVoice', 'openKeys', 'access', 'list', 'choose'] as const).filter(
    name => typeof backend?.[name] !== 'function',
  )
  if (missing.length > 0) {
    throw new Error(`the ${platform} backend is missing ${missing.join(', ')}`)
  }
  return backend as Backend
}

/**
 * The access state for a platform with no backend.
 * @param platform - the running platform.
 * @returns what the settings page should say.
 */
export function accessFor(platform: string): ReturnType<typeof unsupported> {
  return unsupported(platform)
}
