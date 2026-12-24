import { afterEach, describe, expect, it } from 'vitest'
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { imeConfigPath, readImeSettings, writeImeSettings, DEFAULT_IME_SETTINGS, type ImeSettings } from '../ime/helper/settings.ts'
import { ImeSession, type ImeSessionEvent } from '../ime/helper/session.ts'
import { normalizeImeSettingsUpdate, startSettingsWebServer } from '../ime/helper/settings-web.ts'
import { recorderArguments, recorderKind, startRecording } from '../ime/helper/recorder.ts'
import { create as createMacActions, macosHelperPath, macosKeyMapping } from '../ime/remote/actions/darwin.ts'
import { parseChord } from '../ime/remote/actions/chord.ts'
import { profilePath, profileProblem, readProfile } from '../ime/remote/host/platform/darwin/profile.ts'
import { READY } from '../ime/remote/host/platform/backend.ts'
import type { RemoteController } from '../ime/remote/controller.ts'

const dirs: string[] = []
afterEach(async () => {
  await Promise.all(dirs.splice(0).map(dir => rm(dir, { recursive: true, force: true })))
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-ime-macos-'))
  dirs.push(dir)
  return dir
}

const fakeController = {
  async describe() { return { devices: [], settings: { enabled: false } } },
} as unknown as RemoteController

describe('macOS IME settings paths and validation', () => {
  it('stores IME files under Application Support on macOS unless XDG is explicit', () => {
    expect(imeConfigPath({}, '/Users/me', 'darwin')).toBe(join('/Users/me', 'Library', 'Application Support', 'dsh-speech-ime', 'config.json'))
    expect(imeConfigPath({ XDG_CONFIG_HOME: '/Users/me/xdg' }, '/Users/me', 'darwin')).toBe(join('/Users/me/xdg', 'dsh-speech-ime', 'config.json'))
  })

  it('validates and merges basic settings without accepting an unknown provider', () => {
    const next = normalizeImeSettingsUpdate(
      { providerId: 'cpu-a', language: ' zh ', triggerMode: 'toggle', hotkey: ' Ctrl+Shift+Space ', autoCommit: false, floatingMicSize: 42, hotwords: [' 术语 ', ''], vadAutoStop: true },
      DEFAULT_IME_SETTINGS,
      [{ id: 'cpu-a' }, { id: 'cpu-b' }],
    )
    expect(next).toMatchObject({
      providerId: 'cpu-a',
      language: 'zh',
      triggerMode: 'toggle',
      hotkey: 'Ctrl+Shift+Space',
      autoCommit: false,
      floatingMicSize: 42,
      hotwords: ['术语'],
      vadAutoStop: true,
    })
    expect(next.hotwordsModels).toEqual(DEFAULT_IME_SETTINGS.hotwordsModels)
    expect(() => normalizeImeSettingsUpdate({ providerId: 'missing' }, DEFAULT_IME_SETTINGS, [{ id: 'cpu-a' }]))
      .toThrow(/unknown provider/)
    expect(() => normalizeImeSettingsUpdate({ triggerMode: 'hold-and-toggle' }, DEFAULT_IME_SETTINGS))
      .toThrow(/triggerMode/)
    expect(() => normalizeImeSettingsUpdate({ hotkey: '   ' }, DEFAULT_IME_SETTINGS))
      .toThrow(/hotkey/)
    expect(() => normalizeImeSettingsUpdate({ hotkey: 'NotAKey' }, DEFAULT_IME_SETTINGS))
      .toThrow(/hotkey/)
    expect(() => normalizeImeSettingsUpdate({ hotkey: 'Space' }, DEFAULT_IME_SETTINGS))
      .toThrow(/hotkey/)
    expect(() => normalizeImeSettingsUpdate({ hotkey: 'MediaPlayPause' }, DEFAULT_IME_SETTINGS, undefined, 'darwin'))
      .toThrow(/hotkey/)
    for (const invalidSize of [19, 65, 30.5, '30', null]) {
      expect(() => normalizeImeSettingsUpdate({ floatingMicSize: invalidSize }, DEFAULT_IME_SETTINGS))
        .toThrow(/floatingMicSize/)
    }
  })
})

describe('macOS basic settings endpoint', () => {
  it('serves and updates basic IME settings through the token-protected API', async () => {
    const dir = await tempDir()
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      DSH_SPEECH_IME_CONFIG: join(dir, 'config.json'),
      DSH_SPEECH_IME_SETTINGS_RUNTIME: join(dir, 'runtime.json'),
    }
    let current: ImeSettings = { ...DEFAULT_IME_SETTINGS }
    const saved: ImeSettings[] = []
    const server = await startSettingsWebServer({
      environment: env,
      platform: 'darwin',
      controller: fakeController,
      imeSettings: {
        path: join(dir, 'config.json'),
        async read() { return current },
        providers: () => [{ id: 'cpu-a', name: 'CPU A' }, { id: 'cpu-b', name: 'CPU B' }],
        async save(next) {
          saved.push(next)
          current = { ...next }
          return current
        },
      },
    })
    try {
      const unauthorized = await fetch(`http://127.0.0.1:${server.port}/api/ime-settings`)
      expect(unauthorized.status).toBe(401)
      const headers = { 'x-dsh-settings-token': server.token, 'content-type': 'application/json' }
      const initial = await fetch(`http://127.0.0.1:${server.port}/api/ime-settings`, { headers })
      expect(initial.status).toBe(200)
      const body = (await initial.json()) as { settings: ImeSettings; providers: { id: string }[]; path: string }
      expect(body.settings.hotkey).toBe('Ctrl+Alt+Space')
      expect(body.providers.map(provider => provider.id)).toEqual(['cpu-a', 'cpu-b'])
      expect(body.path).toBe(join(dir, 'config.json'))

      const invalid = await fetch(`http://127.0.0.1:${server.port}/api/ime-settings`, {
        method: 'POST',
        headers,
        body: JSON.stringify({ settings: { providerId: 'not-visible' } }),
      })
      expect(invalid.status).toBe(400)
      expect(saved).toEqual([])

      const update = await fetch(`http://127.0.0.1:${server.port}/api/ime-settings`, {
        method: 'POST',
        headers,
        body: JSON.stringify({ settings: { providerId: 'cpu-b', hotkey: 'Ctrl+Shift+Space', autoCommit: false, triggerMode: 'toggle', floatingMicSize: 44 } }),
      })
      expect(update.status).toBe(200)
      expect(saved).toHaveLength(1)
      expect(saved[0]).toMatchObject({ providerId: 'cpu-b', hotkey: 'Ctrl+Shift+Space', autoCommit: false, triggerMode: 'toggle', floatingMicSize: 44 })
      expect((await readFile(join(dir, 'config.json'), 'utf8').catch(() => ''))).toBe('')
    } finally {
      await server.close()
    }
  })

  it('reloads changed config into a live session and publishes the settings event frontends consume', async () => {
    const dir = await tempDir()
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      XDG_CONFIG_HOME: dir,
      DSH_SPEECH_IME_CONFIG: join(dir, 'config.json'),
      DSH_SPEECH_IME_REMOTE_CONFIG: join(dir, 'remote.json'),
      DSH_SPEECH_IME_DATA_ROOT: join(dir, 'data'),
    }
    const events: ImeSessionEvent[] = []
    const session = new ImeSession({ environment: env, onEvent: (event) => events.push(event) })
    try {
      await session.init()
      await writeImeSettings({
        ...DEFAULT_IME_SETTINGS,
        hotkey: 'Ctrl+Shift+Space',
        autoCommit: false,
        language: 'zh',
        triggerMode: 'toggle',
      }, env)
      events.length = 0
      await session.reloadSettings()
      expect(await readImeSettings(env)).toMatchObject({ hotkey: 'Ctrl+Shift+Space', autoCommit: false, language: 'zh' })
      expect(events.find(event => event.type === 'settings')).toEqual({
        type: 'settings',
        settings: {
          hotkey: 'Ctrl+Shift+Space',
          triggerMode: 'toggle',
          autoCommit: false,
          language: 'zh',
          floatingMicSize: 30,
          hudEnabled: true,
          floatingMicPosition: null,
        },
      })
    } finally {
      await session.dispose()
    }
  })

  it.runIf(process.platform === 'darwin')('reports a conflicting macOS system shortcut and rejects invalid hotkeys', async () => {
    const dir = await tempDir()
    const preferences = join(dir, 'Library', 'Preferences')
    await mkdir(preferences, { recursive: true })
    await writeFile(join(preferences, 'com.apple.symbolichotkeys.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>AppleSymbolicHotKeys</key><dict>
<key>60</key><dict><key>enabled</key><true/><key>value</key><dict><key>parameters</key><array><integer>32</integer><integer>49</integer><integer>262144</integer></array><key>type</key><string>standard</string></dict></dict>
<key>61</key><dict><key>enabled</key><true/><key>value</key><dict><key>parameters</key><array><integer>32</integer><integer>49</integer><integer>786432</integer></array><key>type</key><string>standard</string></dict></dict>
</dict></dict></plist>
`)
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      HOME: dir,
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
        async save(next) { current = { ...next }; return current },
      },
    })
    try {
      const headers = { 'x-dsh-settings-token': server.token, 'content-type': 'application/json' }
      const initial = await fetch(`http://127.0.0.1:${server.port}/api/ime-settings`, { headers })
      expect(initial.status).toBe(200)
      const initialBody = (await initial.json()) as {
        platform: string
        hotkeyConflict: { id: number; name: string; chord: string } | null
      }
      expect(initialBody.platform).toBe('darwin')
      expect(initialBody.hotkeyConflict).toEqual({
        id: 61,
        name: '在输入菜单中切换到下一个输入源',
        chord: 'Ctrl+Alt+Space',
      })

      const invalid = await fetch(`http://127.0.0.1:${server.port}/api/ime-settings`, {
        method: 'POST',
        headers,
        body: JSON.stringify({ settings: { hotkey: 'NotAKey' } }),
      })
      expect(invalid.status).toBe(400)
      expect(current.hotkey).toBe('Ctrl+Alt+Space')

      const free = await fetch(`http://127.0.0.1:${server.port}/api/ime-settings`, {
        method: 'POST',
        headers,
        body: JSON.stringify({ settings: { hotkey: 'Ctrl+Alt+D' } }),
      })
      expect(free.status).toBe(200)
      const freeBody = (await free.json()) as { settings: ImeSettings; hotkeyConflict: unknown }
      expect(freeBody.settings.hotkey).toBe('Ctrl+Alt+D')
      expect(freeBody.hotkeyConflict).toBeNull()
    } finally {
      await server.close()
    }
  })
})

describe('macOS recorder protocol', () => {
  it('selects the macos protocol from the frontend kind and passes the output path', () => {
    expect(recorderKind('/Applications/DSH Speech IME.app/Contents/MacOS/DSH Speech IME', {
      DSH_SPEECH_IME_RECORDER_KIND: 'macos',
    })).toBe('macos')
    expect(recorderKind('dsh-speech-ime-macos-helper', {})).toBe('macos')
    expect(recorderArguments('macos', '/tmp/recording.wav', undefined)).toEqual(['--record', '/tmp/recording.wav'])
  })

  it('stops a macOS-style recorder by sending stop on stdin', async () => {
    const dir = await tempDir()
    const script = join(dir, 'fake-macos-recorder')
    await writeFile(script, `#!/usr/bin/env node
const fs = require('node:fs')
const output = process.argv[3]
const header = Buffer.alloc(46)
header.write('RIFF', 0, 'ascii')
header.writeUInt32LE(38, 4)
header.write('WAVEfmt ', 8, 'ascii')
header.writeUInt32LE(16, 16)
header.writeUInt16LE(1, 20)
header.writeUInt16LE(1, 22)
header.writeUInt32LE(16000, 24)
header.writeUInt32LE(32000, 28)
header.writeUInt16LE(2, 32)
header.writeUInt16LE(16, 34)
header.write('data', 36, 'ascii')
header.writeUInt32LE(2, 40)
let input = ''
process.stdin.setEncoding('utf8')
process.stdin.on('data', (chunk) => {
  input += chunk
  if (input.includes('stop')) {
    fs.writeFileSync(output, header)
    process.exit(0)
  }
})
`)
    await chmod(script, 0o755)
    const recording = await startRecording({
      tool: script,
      environment: { ...process.env, DSH_SPEECH_IME_RECORDER_KIND: 'macos' },
    })
    const audio = await recording.stop()
    expect(audio.length).toBe(46)
    expect(Buffer.from(audio).subarray(0, 4).toString('ascii')).toBe('RIFF')
  })
})

describe('macOS keyboard action bridge', () => {
  it('maps canonical chords to macOS key codes and modifier flags', () => {
    expect(macosKeyMapping(parseChord('Ctrl+Shift+Space')!)).toEqual({ kind: 'key', keyCode: 49, flags: 0x60000 })
    expect(macosKeyMapping(parseChord('Shift+Enter')!)).toEqual({ kind: 'key', keyCode: 36, flags: 0x20000 })
    expect(macosKeyMapping(parseChord('MediaPlayPause')!)).toEqual({ kind: 'media', name: 'MediaPlayPause' })
    expect(macosKeyMapping(parseChord('AudioVolumeMute')!)).toEqual({ kind: 'media', name: 'AudioVolumeMute' })
    expect(() => macosKeyMapping({ code: 'Nope', ctrl: false, alt: false, shift: false, meta: false })).toThrow()
  })

  it('finds the bridge through the frontend environment and probes readiness', async () => {
    const dir = await tempDir()
    const helper = join(dir, 'DSH Speech IME')
    const log = join(dir, 'args.log')
    await writeFile(helper, `#!/usr/bin/env node
const fs = require('node:fs')
const args = process.argv.slice(2)
if (args.includes('--access')) {
  process.stdout.write(JSON.stringify({ state: 'ready' }) + '\\n')
} else {
  fs.appendFileSync(${JSON.stringify(log)}, args.join(' ') + '\\n')
  process.stdout.write(JSON.stringify({ done: true }) + '\\n')
}
`)
    await chmod(helper, 0o755)
    const environment = { ...process.env, DSH_SPEECH_IME_MACOS_HELPER: helper }
    delete environment.DSH_SPEECH_IME_RECORDER
    expect(macosHelperPath(environment)).toBe(helper)
    const actions = createMacActions(environment)
    expect(await actions.keyboard.access()).toEqual(READY)
    await actions.keyboard.inject(parseChord('Ctrl+Shift+Space')!)
    expect(await readFile(log, 'utf8')).toBe(`--inject-key 49 ${0x60000}\n`)
  })

  it('reports the missing bridge as a permission step instead of pretending it is ready', async () => {
    const environment = { ...process.env, DSH_SPEECH_IME_MACOS_HELPER: '/nonexistent/DSH Speech IME' }
    delete environment.DSH_SPEECH_IME_RECORDER
    expect(macosHelperPath(environment)).toBeNull()
    const access = await createMacActions(environment).keyboard.access()
    expect(access.state).toBe('needs')
  })
})

describe('macOS remote logging profile packaging', () => {
  it('locates the shipped profile next to the compiled module', () => {
    expect(profileProblem()).toBeNull()
    expect(profilePath().endsWith('profiles/bluetooth-logging.mobileconfig')).toBe(true)
    expect(readProfile()).toContain('com.apple.bluetooth')
  })
})
