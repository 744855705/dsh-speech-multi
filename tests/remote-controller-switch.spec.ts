import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  defaultRemoteSettings,
  writeRemoteSettings,
} from '../ime/remote/config.ts'
import { RemoteController } from '../ime/remote/controller.ts'
import type { Backend, KeyTransport, VoiceTransport } from '../ime/remote/host/platform/backend.ts'
import { READY } from '../ime/remote/host/platform/backend.ts'
import type { PlatformActions } from '../ime/remote/actions/platform.ts'

const A = 'AA:00:00:00:00:01'
const B = 'BB:00:00:00:00:02'

const cleanups: (() => Promise<void>)[] = []
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup()
})

const waitFor = async (predicate: () => boolean, timeoutMs = 3000): Promise<void> => {
  const deadline = Date.now() + timeoutMs
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error('timed out waiting for the remote switch')
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
}

describe('remote address switching', () => {
  it('drops an older connection attempt when another address is selected while it is being resolved', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'speech-remote-switch-'))
    cleanups.push(async () => { await rm(dir, { recursive: true, force: true }) })
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      DSH_SPEECH_IME_REMOTE_CONFIG: join(dir, 'remote.json'),
      DSH_SPEECH_IME_CONFIG: join(dir, 'config.json'),
    }
    process.env.DSH_SPEECH_IME_REMOTE_CONFIG = env.DSH_SPEECH_IME_REMOTE_CONFIG
    process.env.DSH_SPEECH_IME_CONFIG = env.DSH_SPEECH_IME_CONFIG
    cleanups.push(async () => {
      delete process.env.DSH_SPEECH_IME_REMOTE_CONFIG
      delete process.env.DSH_SPEECH_IME_CONFIG
    })
    await writeRemoteSettings({ ...defaultRemoteSettings(), enabled: true, address: A, keys: {} }, env)

    const openedVoice: string[] = []
    const openedKeys: string[] = []
    let releaseA: (() => void) | null = null
    const backend: Backend = {
      platform: 'darwin',
      list: async () => [
        { address: A, name: 'Chromecast Remote' },
        { address: B, name: 'Chromecast Remote' },
      ],
      choose: chosen => (chosen ?? null),
      access: async () => READY,
      firmware: (address) => address === A
        ? new Promise<string | null>((resolve) => { releaseA = () => resolve(null) })
        : Promise.resolve(null),
      openVoice: async (address): Promise<VoiceTransport> => {
        openedVoice.push(address)
        return {
          write: () => true,
          ended: new Promise<void>(() => undefined),
          close: () => undefined,
        }
      },
      openKeys: async (address): Promise<KeyTransport> => {
        openedKeys.push(address)
        return {
          path: address,
          ended: new Promise<void>(() => undefined),
          close: () => undefined,
        }
      },
    }
    const actions: PlatformActions = {
      platform: 'darwin',
      keyboard: {
        async inject() { undefined },
        async access() { return READY },
      },
      launcher: {
        async open() { undefined },
      },
    }
    const controller = new RemoteController({
      environment: env,
      platform: 'darwin',
      live: true,
      loadBackend: async () => backend,
      loadPlatformActions: async () => actions,
      ime: {
        async toggleDictation() { undefined },
        async cancelDictation() { undefined },
        async confirmDictation() { undefined },
        async prepareProvider() { undefined },
        async openSettings() { undefined },
      },
      remoteVoice: {
        start: () => true,
        async finish() { undefined },
        cancel: () => undefined,
        cancelActive: () => undefined,
      },
    })
    cleanups.push(async () => { await controller.dispose() })

    const initial = controller.init()
    await waitFor(() => releaseA !== null)
    const updated = await controller.updateSettings({ schemaVersion: 1, enabled: true, address: B, keys: {} })
    await waitFor(() => openedVoice.includes(B))
    expect(updated.settings.address).toBe(B)
    releaseA!()
    await initial
    await new Promise((resolve) => setTimeout(resolve, 80))

    expect(openedVoice).toEqual([B])
    expect(openedKeys).toEqual([B])
    expect(JSON.parse(await readFile(join(dir, 'remote.json'), 'utf8'))).toMatchObject({ address: B, enabled: true })
  })
})
