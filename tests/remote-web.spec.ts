import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { startSettingsWebServer } from '../ime/helper/settings-web.ts'
import { RemoteController } from '../ime/remote/controller.ts'
import { readRemoteSettings } from '../ime/remote/config.ts'
import { READY, type AccessState, type Backend, type Remote } from '../ime/remote/host/platform/backend.ts'
import type { PlatformActions } from '../ime/remote/actions/platform.ts'

const dirs: string[] = []
afterEach(async () => {
  await Promise.all(dirs.splice(0).map(dir => rm(dir, { recursive: true, force: true })))
})

describe('local remote settings page', () => {
  it('serves the page and state only with the launcher token, and stores validated edits', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'speech-remote-web-'))
    dirs.push(dir)
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      DSH_SPEECH_IME_REMOTE_CONFIG: join(dir, 'remote.json'),
      DSH_SPEECH_IME_SETTINGS_RUNTIME: join(dir, 'runtime.json'),
    }
    const remote: Remote = { address: 'AA:BB:CC:DD:EE:FF', name: 'Chromecast Remote', path: '/dev/hidraw-test' }
    const backend: Backend = {
      platform: 'linux',
      async openVoice() { throw new Error('not used') },
      async openKeys() { throw new Error('not used') },
      async access(): Promise<AccessState> { return READY },
      list: () => [remote],
      choose: () => null,
    }
    const actions: PlatformActions = {
      platform: 'linux',
      keyboard: { async inject() {}, async access() { return READY } },
      launcher: { async open() {} },
    }
    const controller = new RemoteController({
      environment: env,
      platform: 'linux',
      live: false,
      ime: {
        async toggleDictation() {},
        async cancelDictation() {},
        async confirmDictation() {},
        async prepareProvider() {},
        async openSettings() {},
      },
      loadBackend: async () => backend,
      loadPlatformActions: async () => actions,
    })
    await controller.init()
    const server = await startSettingsWebServer({ environment: env, controller, platform: 'linux' })
    try {
      const page = await fetch(server.url)
      expect(page.status).toBe(200)
      expect(await page.text()).toContain('启用遥控器')
      const noToken = await fetch(`http://127.0.0.1:${server.port}/`)
      expect(noToken.status).toBe(403)

      const unauthorized = await fetch(`http://127.0.0.1:${server.port}/api/state`)
      expect(unauthorized.status).toBe(401)

      const headers = { 'x-dsh-settings-token': server.token }
      const stateResponse = await fetch(`http://127.0.0.1:${server.port}/api/state`, { headers })
      expect(stateResponse.status).toBe(200)
      const state = (await stateResponse.json()) as { devices: Remote[]; settings: { enabled: boolean } }
      expect(state.devices).toEqual([remote])
      expect(state.settings.enabled).toBe(false)

      const invalid = await fetch(`http://127.0.0.1:${server.port}/api/remote`, {
        method: 'POST',
        headers: { ...headers, 'content-type': 'application/json' },
        body: JSON.stringify({ settings: { schemaVersion: 1, enabled: 'yes', address: null, keys: {} } }),
      })
      expect(invalid.status).toBe(400)

      const valid = await fetch(`http://127.0.0.1:${server.port}/api/remote`, {
        method: 'POST',
        headers: { ...headers, 'content-type': 'application/json' },
        body: JSON.stringify({
          settings: {
            schemaVersion: 1,
            enabled: false,
            address: null,
            keys: { ok: { takeover: true, action: { kind: 'shortcut', chord: 'Ctrl+Shift+Space' } } },
          },
        }),
      })
      expect(valid.status).toBe(200)
      expect((await readRemoteSettings(env)).keys.ok?.action).toEqual({
        kind: 'shortcut', chord: 'Ctrl+Shift+Space',
      })
    } finally {
      await server.close()
      await controller.dispose()
    }
  })
})
