/**
 * Platform services a remote key action needs beyond device transports.
 *
 * Device access belongs to `host/platform`; injecting a keyboard shortcut,
 * opening an application and sending a media key are system actions. Each
 * platform implements this small contract so the remote service and the
 * settings page never branch on an OS name.
 */
import type { AccessState } from '../host/platform/backend.ts'
import type { ParsedChord } from './chord.ts'

/** A platform keyboard injector. */
export interface KeyboardPlatform {
  /** Press and release a key chord in the focused application. */
  inject(chord: ParsedChord): Promise<void>
  /** Whether the system currently permits this injection. */
  access(): Promise<AccessState>
  /** Release any helper process owned by the injector. */
  dispose?(): Promise<void>
}

/** A platform application/URL launcher. */
export interface Launcher {
  /** Open one user-configured target. */
  open(target: string): Promise<void>
}

/** All system-action capabilities of one platform. */
export interface PlatformActions {
  readonly platform: string
  readonly keyboard: KeyboardPlatform
  readonly launcher: Launcher
}

type PlatformLoader = () => Promise<{ create(environment: NodeJS.ProcessEnv): PlatformActions | Promise<PlatformActions> }>

const LOADERS: Readonly<Record<string, PlatformLoader>> = {
  linux: () => import('./linux.ts'),
  darwin: () => import('./darwin.ts'),
  win32: () => import('./win32.ts'),
}

/** Load the action backend for a platform. */
export async function loadPlatformActions(
  platform: string = process.platform,
  environment: NodeJS.ProcessEnv = process.env,
): Promise<PlatformActions | null> {
  const override = environment.DSH_SPEECH_REMOTE_ACTIONS_MODULE?.trim()
  let module: { create?: (env: NodeJS.ProcessEnv) => PlatformActions | Promise<PlatformActions> } | null
  if (override !== undefined && override.length > 0) {
    module = (await import(/* @vite-ignore */ override).catch(() => null)) as typeof module
  } else {
    const loader = LOADERS[platform]
    module = loader === undefined ? null : await loader().catch(() => null)
  }
  if (module === null || typeof module.create !== 'function') return null
  const actions = await module.create(environment)
  if (
    typeof actions?.keyboard?.inject !== 'function'
    || typeof actions?.keyboard?.access !== 'function'
    || typeof actions?.launcher?.open !== 'function'
  ) {
    throw new Error(`the ${platform} action backend is incomplete`)
  }
  return actions
}
