import { afterEach, describe, expect, it } from 'vitest'
import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { connect, type Socket } from 'node:net'
import { fileURLToPath } from 'node:url'
import { ImeServer } from '../ime/helper/server.ts'
import { darwinHotkeySpec } from '../ime/helper/hotkey-spec.ts'
import { darwinSystemHotkeyConflict, parseDarwinSymbolicHotkeys } from '../ime/helper/darwin-hotkey-conflict.ts'
import { startSettingsWebServer } from '../ime/helper/settings-web.ts'
import type { ImeSession } from '../ime/helper/session.ts'
import { DEFAULT_IME_SETTINGS, type ImeSettings } from '../ime/helper/settings.ts'
import type { RemoteController } from '../ime/remote/controller.ts'

const cleanups: (() => Promise<void>)[] = []
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup()
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-macos-platform-'))
  cleanups.push(async () => { await rm(dir, { recursive: true, force: true }) })
  return dir
}

function fakeSession(dir: string): ImeSession {
  return {
    currentSettings: { hotkey: 'Ctrl+Alt+Space', triggerMode: 'hold', autoCommit: true, language: 'auto', floatingMicSize: 30 },
    provider: { id: 'test-provider' },
    providerOptions: [],
    currentState: 'idle',
    unavailableError: undefined,
    root: dir,
    prepare: async () => undefined,
    reloadSettings: async () => undefined,
  } as unknown as ImeSession
}

const waitFor = async (predicate: () => boolean, timeoutMs = 3000): Promise<void> => {
  const deadline = Date.now() + timeoutMs
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error('timed out waiting for a control message')
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
}

describe('macOS hotkey spec', () => {
  it('maps the default chord and rejects a media or unknown chord as a keyboard hotkey', () => {
    expect(darwinHotkeySpec('Ctrl+Alt+Space')).toEqual({
      keyCode: 49,
      ctrl: true,
      alt: true,
      shift: false,
      meta: false,
    })
    expect(darwinHotkeySpec('Ctrl+Shift+K')).toEqual({
      keyCode: 40,
      ctrl: true,
      alt: false,
      shift: true,
      meta: false,
    })
    expect(darwinHotkeySpec('MediaPlayPause')).toBeNull()
    expect(darwinHotkeySpec('NotAKey')).toBeNull()
  })
})

describe('macOS system hotkey conflicts', () => {
  const symbolic = {
    AppleSymbolicHotKeys: {
      60: { enabled: true, value: { type: 'standard', parameters: [32, 49, 262144] } },
      61: { enabled: true, value: { type: 'standard', parameters: [32, 49, 786432] } },
      64: { enabled: false, value: { type: 'standard', parameters: [65535, 49, 1048576] } },
      79: { enabled: true },
    },
  }

  it('detects the enabled system shortcut that consumes the configured chord', () => {
    expect(parseDarwinSymbolicHotkeys(symbolic).map(entry => entry.id)).toEqual([60, 61])
    expect(darwinSystemHotkeyConflict('Ctrl+Alt+Space', symbolic)).toEqual({
      id: 61,
      name: '在输入菜单中切换到下一个输入源',
      chord: 'Ctrl+Alt+Space',
    })
    expect(darwinSystemHotkeyConflict('Ctrl+Space', symbolic)?.id).toBe(60)
    expect(darwinSystemHotkeyConflict('Ctrl+Alt+D', symbolic)).toBeNull()
    expect(darwinSystemHotkeyConflict('MediaPlayPause', symbolic)).toBeNull()
    expect(darwinSystemHotkeyConflict('Ctrl+Alt+Space', {
      AppleSymbolicHotKeys: { 61: { enabled: false, value: { parameters: [32, 49, 786432] } } },
    })).toBeNull()
  })
})

describe.runIf(process.platform === 'darwin')('macOS input source declaration', () => {
  it('declares a discoverable bundle identifier, mode, icon and localized names', () => {
    const infoPath = fileURLToPath(new URL('../ime/macos/Info.plist', import.meta.url))
    const plist = JSON.parse(
      execFileSync('plutil', ['-convert', 'json', '-o', '-', infoPath], { encoding: 'utf8' }),
    ) as Record<string, any>
    const bundleId = plist.CFBundleIdentifier as string
    expect(bundleId.split('.')[2]).toBe('inputmethod')
    expect(plist.TISInputSourceID).toBe(bundleId)
    expect(plist.InputMethodConnectionName).toBe(`${bundleId}_Connection`)
    expect(plist.tsInputMethodIconFileKey).toBe('DSH.tiff')
    expect(plist.TISIconIsTemplate).toBe(true)
    expect(plist.TISIconLabels).toBeUndefined()
    expect(plist.NSMicrophoneUsageDescription).toBeTruthy()
    expect(plist.NSInputMonitoringUsageDescription).toBeTruthy()
    expect(plist.NSBluetoothAlwaysUsageDescription).toBeTruthy()
    const modeId = plist.ComponentInputModeDict.tsVisibleInputModeOrderedArrayKey[0] as string
    const mode = plist.ComponentInputModeDict.tsInputModeListKey[modeId] as Record<string, any>
    expect(mode.TISInputSourceID).toBe(modeId)
    expect(mode.TISIntendedLanguage).toBeTruthy()
    expect(mode.TISIconLabels).toBeUndefined()
    expect(mode.tsInputModeMenuIconFileKey).toBe('DSH.tiff')
    expect(mode.tsInputModeAlternateMenuIconFileKey).toBeUndefined()
    const resources = join(fileURLToPath(new URL('../ime/macos/Resources', import.meta.url)))
    for (const file of ['DSH.tiff', 'zh-Hans.lproj/InfoPlist.strings', 'zh_CN.lproj/InfoPlist.strings', 'en.lproj/InfoPlist.strings']) {
      expect(existsSync(join(resources, file)), file).toBe(true)
    }
    const iconInfo = execFileSync('tiffutil', ['-info', join(resources, 'DSH.tiff')], { encoding: 'utf8' })
    expect(iconInfo).toContain('Image Width: 22 Image Length: 16')
    expect(iconInfo).toContain('Resolution: 72, 72')
    expect(iconInfo).toContain('Image Width: 44 Image Length: 32')
    expect(iconInfo).toContain('Resolution: 144, 144')
    expect(iconInfo).toContain('Bits/Sample: 8')
    expect(iconInfo).toContain('Lempel-Ziv & Welch encoding')
    expect(iconInfo).toContain('Alpha: Present')
  })

  it('keeps the ad-hoc designated requirement pinned to the bundle identifier', () => {
    const distApp = fileURLToPath(new URL('../ime/dist/macos/DSH Speech IME.app', import.meta.url))
    if (!existsSync(distApp)) return
    const result = spawnSync('codesign', ['-d', '-r-', distApp], { encoding: 'utf8' })
    const output = `${result.stdout ?? ''}${result.stderr ?? ''}`
    expect(result.status).toBe(0)
    expect(output).toContain('designated => identifier "io.github.inputmethod.dshspeechime.macos"')
    expect(output).not.toContain('cdhash H"')
  })
})

describe('settings profile download', () => {
  it('serves the shipped Bluetooth logging profile only on macOS with valid authorization', async () => {
    const fakeController = {
      async describe() { return { devices: [], settings: { enabled: false } } },
    } as unknown as RemoteController
    const dir = await tempDir()
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      DSH_SPEECH_IME_CONFIG: join(dir, 'config.json'),
      DSH_SPEECH_IME_SETTINGS_RUNTIME: join(dir, 'runtime.json'),
    }
    let current: ImeSettings = { ...DEFAULT_IME_SETTINGS }
    const server = await startSettingsWebServer({
      environment: env,
      platform: 'darwin',
      controller: fakeController,
      imeSettings: {
        path: join(dir, 'config.json'),
        async read() { return current },
        providers: () => [],
        async save(next) { current = next; return current },
      },
    })
    try {
      const unauth = await fetch(`http://127.0.0.1:${server.port}/g9n9n-remote/bluetooth-logging.mobileconfig`)
      expect(unauth.status).toBe(401)
      const response = await fetch(`http://127.0.0.1:${server.port}/g9n9n-remote/bluetooth-logging.mobileconfig`, {
        headers: { 'x-dsh-settings-token': server.token },
      })
      expect(response.status).toBe(200)
      expect(response.headers.get('content-type')).toBe('application/x-apple-aspen-config')
      expect(response.headers.get('content-disposition')).toContain('g9n9n-remote-bluetooth-logging.mobileconfig')
      expect(await response.text()).toContain('com.apple.bluetooth')
    } finally {
      await server.close()
    }
    const linuxServer = await startSettingsWebServer({
      environment: env,
      platform: 'linux',
      controller: fakeController,
    })
    try {
      const linuxResponse = await fetch(`http://127.0.0.1:${linuxServer.port}/g9n9n-remote/bluetooth-logging.mobileconfig`, {
        headers: { 'x-dsh-settings-token': linuxServer.token },
      })
      expect(linuxResponse.status).toBe(404)
    } finally {
      await linuxServer.close()
    }
  })
})

const socketPathFor = (dir: string): string => join(dir, 'control.sock')

describe.runIf(process.platform === 'darwin')('macOS ImeServer single instance', () => {
  it('uses socket ownership instead of a lock file, and removes a stale socket once', async () => {
    const dir = await tempDir()
    const socketPath = socketPathFor(dir)
    const server = new ImeServer({ session: fakeSession(dir), socketPath, onTrigger: () => undefined })
    await server.listen()
    cleanups.push(async () => { await server.close() })

    expect((await stat(socketPath)).isSocket()).toBe(true)
    await expect(stat(`${socketPath}.lock`)).rejects.toMatchObject({ code: 'ENOENT' })

    const second = new ImeServer({ session: fakeSession(dir), socketPath, onTrigger: () => undefined })
    await expect(second.listen()).rejects.toThrow(/already running/)
    await second.close().catch(() => undefined)

    const messages: Record<string, unknown>[] = []
    let buffer = ''
    const socket: Socket = connect(socketPath)
    cleanups.push(async () => { socket.destroy() })
    socket.setEncoding('utf8')
    socket.on('data', (chunk: string) => {
      buffer += chunk
      for (;;) {
        const newline = buffer.indexOf('\n')
        if (newline < 0) break
        const line = buffer.slice(0, newline)
        buffer = buffer.slice(newline + 1)
        if (line.length > 0) messages.push(JSON.parse(line) as Record<string, unknown>)
      }
    })
    await new Promise<void>((resolve, reject) => {
      socket.once('connect', () => resolve())
      socket.once('error', reject)
    })
    socket.write('{"type":"hello"}\n')
    await waitFor(() => messages.some((message) => message.type === 'hello'))
    const hello = messages.find((message) => message.type === 'hello') as { settings: Record<string, unknown> }
    expect(hello.settings.darwinHotkeySpec).toEqual({
      keyCode: 49,
      ctrl: true,
      alt: true,
      shift: false,
      meta: false,
    })
    server.broadcast({
      type: 'settings',
      settings: { hotkey: 'Ctrl+Shift+K', triggerMode: 'hold', autoCommit: true, language: 'auto', floatingMicSize: 30 },
    })
    await waitFor(() => messages.some((message) => message.type === 'settings'))
    const settings = messages.find((message) => message.type === 'settings') as { settings: Record<string, unknown> }
    expect(settings.settings.darwinHotkeySpec).toMatchObject({ keyCode: 40, shift: true, ctrl: true })

    socket.destroy()
    await server.close()
    await expect(stat(socketPath)).rejects.toMatchObject({ code: 'ENOENT' })

    await writeFile(socketPath, 'stale socket file')
    const third = new ImeServer({ session: fakeSession(dir), socketPath, onTrigger: () => undefined })
    await third.listen()
    cleanups.push(async () => { await third.close() })
    expect((await stat(socketPath)).isSocket()).toBe(true)
  })
})
