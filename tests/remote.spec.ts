import { afterEach, describe, expect, it, vi } from 'vitest'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  defaultRemoteSettings,
  normalizeRemoteSettings,
  readRemoteSettings,
  remoteConfigPath,
  validateRemoteSettings,
  writeRemoteSettings,
  REMOTE_SCHEMA_VERSION,
  type RemoteSettings,
} from '../ime/remote/config.ts'
import { parseChord } from '../ime/remote/actions/chord.ts'
import { parseLinuxCodes, linuxKeyCodes } from '../ime/remote/actions/linux.ts'
import { RemoteActionExecutor } from '../ime/remote/actions/executor.ts'
import { RemoteController } from '../ime/remote/controller.ts'
import { KEYS } from '../ime/remote/host/devices/g9n9n.ts'
import type { Backend, Remote, AccessState } from '../ime/remote/host/platform/backend.ts'
import { READY } from '../ime/remote/host/platform/backend.ts'
import type { PlatformActions, KeyboardPlatform, Launcher } from '../ime/remote/actions/platform.ts'

const dirs: string[] = []
afterEach(async () => {
  vi.useRealTimers()
  await Promise.all(dirs.splice(0).map(dir => rm(dir, { recursive: true, force: true })))
})

async function environment(): Promise<{ readonly env: NodeJS.ProcessEnv; readonly dir: string }> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-remote-'))
  dirs.push(dir)
  return {
    dir,
    env: {
      ...process.env,
      DSH_SPEECH_IME_REMOTE_CONFIG: join(dir, 'remote.json'),
    },
  }
}

const SETTINGS_ADDRESS = 'AA:BB:CC:DD:EE:FF'

function settingsWith(input: Partial<RemoteSettings>): RemoteSettings {
  return { ...defaultRemoteSettings(), ...input }
}

describe('remote settings', () => {
  it('is disabled and selects no remote by default; every HID key is not taken over', async () => {
    const defaults = defaultRemoteSettings()
    expect(defaults.enabled).toBe(false)
    expect(defaults.address).toBeNull()
    expect(defaults.keys).toEqual({})
    for (const key of KEYS) expect(defaults.keys[key]).toBeUndefined()
    const { env } = await environment()
    expect(await readRemoteSettings(env)).toEqual(defaults)
    expect(remoteConfigPath(env)).toBe(env.DSH_SPEECH_IME_REMOTE_CONFIG)
  })

  it('persists settings and round-trips normalized content', async () => {
    const { env } = await environment()
    const settings: RemoteSettings = {
      schemaVersion: REMOTE_SCHEMA_VERSION,
      enabled: true,
      address: SETTINGS_ADDRESS.toLowerCase(),
      keys: {
        ok: { takeover: true, action: { kind: 'shortcut', chord: 'Ctrl+Shift+Space' } },
        up: { takeover: false },
        home: { takeover: true, action: { kind: 'media', media: 'play-pause' } },
      },
    }
    // The writer assumes validated settings; the address is normalized by validation.
    await writeRemoteSettings(validateRemoteSettings(settings), env)
    const read = await readRemoteSettings(env)
    expect(read.enabled).toBe(true)
    expect(read.address).toBe(SETTINGS_ADDRESS)
    expect(read.keys.ok).toEqual({ takeover: true, action: { kind: 'shortcut', chord: 'Ctrl+Shift+Space' } })
    expect(read.keys.up).toBeUndefined()
    expect(read.keys.home).toEqual({ takeover: true, action: { kind: 'media', media: 'play-pause' } })
  })

  it('rejects invalid strict input, including taken-over keys without an action', () => {
    expect(() => validateRemoteSettings({ enabled: false, address: null, keys: {} })).not.toThrow()
    expect(() => validateRemoteSettings({ enabled: 'yes', address: null, keys: {} })).toThrow()
    expect(() => validateRemoteSettings({ enabled: true, address: 'not-an-address', keys: {} })).toThrow()
    expect(() => validateRemoteSettings({
      enabled: false,
      address: null,
      keys: { ok: { takeover: true } },
    })).toThrow()
    expect(() => validateRemoteSettings({
      enabled: false,
      address: null,
      keys: { ok: { takeover: true, action: { kind: 'shortcut', chord: 'not a chord' } } },
    })).toThrow()
    expect(() => validateRemoteSettings({
      enabled: false,
      address: null,
      keys: { notAKey: { takeover: true, action: { kind: 'launch', target: 'x' } } },
    })).toThrow()
  })

  it('ignores malformed fields when reading a hand-edited file, so the IME still starts', () => {
    const normalized = normalizeRemoteSettings({
      enabled: true,
      address: null,
      keys: {
        ok: { takeover: true, action: { kind: 'shortcut', chord: 'Ctrl+Shift+Space' } },
        home: { takeover: true },
        nope: { takeover: true, action: { kind: 'launch', target: 'x' } },
      },
    })
    expect(normalized.enabled).toBe(true)
    expect(normalized.address).toBeNull()
    expect(normalized.keys.ok).toBeDefined()
    expect(normalized.keys.home).toBeUndefined()
    expect(Object.keys(normalized.keys)).toEqual(['ok'])
  })
})

describe('remote chords and Linux key mapping', () => {
  it('parses modifier chords, bare navigation keys and media keys', () => {
    expect(parseChord('Ctrl+Shift+Space')).toEqual({
      code: 'Space', ctrl: true, alt: false, shift: true, meta: false,
    })
    expect(parseChord('Shift+Enter')?.code).toBe('Enter')
    expect(parseChord('MediaPlayPause')?.code).toBe('MediaPlayPause')
    expect(parseChord('ArrowUp')?.code).toBe('ArrowUp')
    expect(parseChord('A')).toBeNull()
    expect(parseChord('Ctrl+NotAKey')).toBeNull()
  })

  it('maps a chord to ordered Linux input codes', () => {
    expect(parseLinuxCodes('Ctrl+Shift+Space')).toEqual([29, 42, 57])
    expect(parseLinuxCodes('Shift+Enter')).toEqual([42, 28])
    expect(parseLinuxCodes('MediaPlayPause')).toEqual([164])
    expect(parseLinuxCodes('Ctrl+Alt+Shift+Meta+Space')).toEqual([29, 56, 42, 125, 57])
    expect(parseLinuxCodes('Ctrl+Mouse')).toBeNull()
    expect(() => linuxKeyCodes(parseChord('Meta+Enter')!)).not.toThrow()
  })
})

describe('remote action executor', () => {
  function fixture(settings: RemoteSettings): {
    readonly executor: RemoteActionExecutor
    readonly injected: string[]
    readonly launched: string[]
    readonly commands: string[]
    readonly ime: string[]
  } {
    const injected: string[] = []
    const launched: string[] = []
    const commands: string[] = []
    const ime: string[] = []
    const keyboard: KeyboardPlatform = {
      async inject(chord) { injected.push(chord.code) },
      async access() { return READY },
    }
    const launcher: Launcher = {
      async open(target) { launched.push(target) },
    }
    const platformActions: PlatformActions = { platform: 'linux', keyboard, launcher }
    const executor = new RemoteActionExecutor({
      settings: () => settings,
      platformActions,
      ime: {
        async toggleDictation() { ime.push('toggle') },
        async cancelDictation() { ime.push('cancel') },
        async confirmDictation() { ime.push('confirm') },
        async prepareProvider() { ime.push('prepare') },
        async openSettings() { ime.push('settings') },
      },
      runCommand: async command => { commands.push(command) },
    })
    return { executor, injected, launched, commands, ime }
  }

  it('does not act on non-mic keys that have not been taken over', async () => {
    const { executor, injected, launched, ime } = fixture(settingsWith({}))
    executor.handleKey('ok', 'down')
    executor.handleKey('power', 'down')
    await Promise.resolve()
    expect(injected).toEqual([])
    expect(launched).toEqual([])
    expect(ime).toEqual([])
    executor.dispose()
  })

  it('runs shortcuts, launch, commands, media and IME actions', async () => {
    const settings = settingsWith({
      keys: {
        ok: { takeover: true, action: { kind: 'shortcut', chord: 'Ctrl+Shift+Space' } },
        home: { takeover: true, action: { kind: 'launch', target: 'https://example.com' } },
        power: { takeover: true, action: { kind: 'command', command: 'echo hi' } },
        mute: { takeover: true, action: { kind: 'media', media: 'mute' } },
        input: { takeover: true, action: { kind: 'ime', command: 'open-settings' } },
      },
    })
    const { executor, injected, launched, commands, ime } = fixture(settings)
    executor.handleKey('ok', 'down')
    executor.handleKey('home', 'down')
    executor.handleKey('power', 'down')
    executor.handleKey('mute', 'down')
    executor.handleKey('input', 'down')
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(injected).toEqual(['Space', 'AudioVolumeMute'])
    expect(launched).toEqual(['https://example.com'])
    expect(commands).toEqual(['echo hi'])
    expect(ime).toEqual(['settings'])
    executor.dispose()
  })

  it('repeats a held shortcut key and stops on release', async () => {
    vi.useFakeTimers()
    const settings = settingsWith({
      keys: { ok: { takeover: true, action: { kind: 'shortcut', chord: 'Ctrl+Shift+Space' } } },
    })
    const { executor, injected } = fixture(settings)
    executor.handleKey('ok', 'down')
    await vi.advanceTimersByTimeAsync(0)
    expect(injected).toHaveLength(1)
    await vi.advanceTimersByTimeAsync(500)
    expect(injected).toHaveLength(2)
    await vi.advanceTimersByTimeAsync(80)
    expect(injected).toHaveLength(3)
    executor.handleKey('ok', 'up')
    await vi.advanceTimersByTimeAsync(300)
    expect(injected).toHaveLength(3)
    executor.dispose()
  })
})

describe('remote controller', () => {
  class FakeBackend implements Backend {
    readonly platform = 'linux'
    readonly openVoiceCalls: string[] = []
    readonly openKeysCalls: string[] = []
    chooseCalls = 0
    readonly device: Remote = { address: SETTINGS_ADDRESS, name: 'Chromecast Remote', path: '/dev/hidraw-test' }
    async openVoice(address: string) {
      this.openVoiceCalls.push(address)
      return { write: () => true, ended: new Promise<void>(() => {}), close: () => {} }
    }
    async openKeys(address: string) {
      this.openKeysCalls.push(address)
      return { path: '/dev/hidraw-test', ended: new Promise<void>(() => {}), close: () => {} }
    }
    async access(): Promise<AccessState> { return READY }
    list(): Remote[] { return [this.device] }
    choose(): string | null { this.chooseCalls += 1; return this.device.address }
  }

  function actions(): PlatformActions {
    return {
      platform: 'linux',
      keyboard: { async inject() {}, async access() { return READY } },
      launcher: { async open() {} },
    }
  }

  const ime = {
    async toggleDictation() {},
    async cancelDictation() {},
    async confirmDictation() {},
    async prepareProvider() {},
    async openSettings() {},
  }

  it('keeps links closed while disabled and never calls choose()', async () => {
    const { env } = await environment()
    const backend = new FakeBackend()
    const controller = new RemoteController({
      environment: env,
      platform: 'linux',
      live: true,
      ime,
      loadBackend: async () => backend,
      loadPlatformActions: async () => actions(),
    })
    await controller.init()
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(backend.openVoiceCalls).toEqual([])
    expect(backend.openKeysCalls).toEqual([])
    expect(backend.chooseCalls).toBe(0)
    expect(controller.currentSettings.enabled).toBe(false)
    await controller.dispose()
  })

  it('opens only the explicitly selected remote, without automatic selection', async () => {
    const { env } = await environment()
    await writeRemoteSettings(settingsWith({ enabled: true, address: SETTINGS_ADDRESS }), env)
    const backend = new FakeBackend()
    const controller = new RemoteController({
      environment: env,
      platform: 'linux',
      live: true,
      ime,
      loadBackend: async () => backend,
      loadPlatformActions: async () => actions(),
    })
    await controller.init()
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(backend.openVoiceCalls).toEqual([SETTINGS_ADDRESS])
    expect(backend.openKeysCalls).toEqual([SETTINGS_ADDRESS])
    expect(backend.chooseCalls).toBe(0)
    await controller.dispose()
  })

  it('does not open links when enabled without an explicit address, and in standalone mode', async () => {
    for (const live of [true, false]) {
      const { env } = await environment()
      await writeRemoteSettings(settingsWith({ enabled: true, address: live ? null : SETTINGS_ADDRESS }), env)
      const backend = new FakeBackend()
      const controller = new RemoteController({
        environment: env,
        platform: 'linux',
        live,
        ime,
        loadBackend: async () => backend,
        loadPlatformActions: async () => actions(),
      })
      await controller.init()
      await new Promise(resolve => setTimeout(resolve, 0))
      expect(backend.openVoiceCalls).toEqual([])
      expect(backend.openKeysCalls).toEqual([])
      expect(backend.chooseCalls).toBe(0)
      await controller.dispose()
    }
  })

  it('stores settings through the same validation the page uses', async () => {
    const { env } = await environment()
    const backend = new FakeBackend()
    const controller = new RemoteController({
      environment: env,
      platform: 'linux',
      live: false,
      ime,
      loadBackend: async () => backend,
      loadPlatformActions: async () => actions(),
    })
    await controller.init()
    const state = await controller.updateSettings({
      schemaVersion: 1,
      enabled: false,
      address: null,
      keys: { ok: { takeover: true, action: { kind: 'shortcut', chord: 'Enter' } } },
    })
    expect(state.settings.keys.ok?.action).toEqual({ kind: 'shortcut', chord: 'Enter' })
    expect((await readRemoteSettings(env)).keys.ok?.action).toEqual({ kind: 'shortcut', chord: 'Enter' })
    await expect(controller.updateSettings({
      schemaVersion: 1,
      enabled: 'yes',
      address: null,
      keys: {},
    })).rejects.toThrow()
    await controller.dispose()
  })
})
