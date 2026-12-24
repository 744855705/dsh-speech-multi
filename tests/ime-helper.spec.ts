import { afterEach, describe, expect, it } from 'vitest'
import { chmod, mkdir, mkdtemp, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { imeConfigPath, readImeSettings, writeImeSettings } from '../ime/helper/settings.ts'
import { IpcTriggerSource, TriggerHub } from '../ime/helper/triggers.ts'
import { findOnPath, recorderArguments } from '../ime/helper/recorder.ts'
import { SilenceAutoStop } from '../ime/helper/auto-stop.ts'
import { linuxHotkeySpec, platformHotkeySpec } from '../ime/helper/hotkey-spec.ts'
import { loadImeUiSpec } from '../ime/helper/ui-spec.ts'
import { startSettingsWebServer } from '../ime/helper/settings-web.ts'
import { ImeStatusNotifier } from '../ime/helper/status-notifier.ts'
import { ImeSession, type ImeSessionEvent } from '../ime/helper/session.ts'
import type { RemoteController } from '../ime/remote/controller.ts'
import { listPrepareLocks } from '../src/engine/prepare-lock.ts'

const dirs: string[] = []
afterEach(async () => {
  await Promise.all(dirs.splice(0).map(async (dir) => {
    await rm(dir, { recursive: true, force: true })
  }))
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-ime-settings-'))
  dirs.push(dir)
  return dir
}

async function writeText(path: string, text: string): Promise<void> {
  await mkdir(dirname(path), { recursive: true })
  await writeFile(path, text)
}

async function pathExists(path: string): Promise<boolean> {
  try {
    await stat(path)
    return true
  } catch {
    return false
  }
}

describe('IME settings', () => {
  it('uses independent defaults, round-trips its own file, and never writes the shared config', async () => {
    const dir = await tempDir()
    const env = { ...process.env, DSH_SPEECH_IME_CONFIG: join(dir, 'ime', 'config.json') }
    const defaults = await readImeSettings(env)
    expect(defaults.providerId).toBeNull()
    expect(defaults.language).toBe('auto')
    expect(defaults.hotkey).toBe('Ctrl+Alt+Space')
    expect(defaults.triggerMode).toBe('hold')
    expect(defaults.autoCommit).toBe(true)
    expect(defaults.floatingMicSize).toBe(30)
    expect(defaults.hudEnabled).toBe(true)
    expect(defaults.floatingMicPosition).toBeNull()
    expect(defaults.hotwordsModels).toEqual(['funasr'])
    await writeImeSettings({
      ...defaults,
      providerId: 'multi-gpu-qwen3-1.7b-q8',
      language: 'en',
      triggerMode: 'toggle',
      hotkey: 'Ctrl+Shift+Space',
      autoCommit: false,
      floatingMicSize: 42,
      hudEnabled: false,
      floatingMicPosition: { x: 120, y: 340 },
      hotwords: ['包管理', '作用域'],
      hotwordsEnabled: true,
    }, env)
    const read = await readImeSettings(env)
    expect(read.providerId).toBe('multi-gpu-qwen3-1.7b-q8')
    expect(read.language).toBe('en')
    expect(read.triggerMode).toBe('toggle')
    expect(read.hotkey).toBe('Ctrl+Shift+Space')
    expect(read.autoCommit).toBe(false)
    expect(read.floatingMicSize).toBe(42)
    expect(read.hudEnabled).toBe(false)
    expect(read.floatingMicPosition).toEqual({ x: 120, y: 340 })
    expect(read.hotwords).toEqual(['包管理', '作用域'])
    expect(imeConfigPath(env)).toBe(join(dir, 'ime', 'config.json'))
  })

  it('uses the XDG config directory when no override is present', async () => {
    const dir = await tempDir()
    const env = { ...process.env, XDG_CONFIG_HOME: dir }
    delete env.DSH_SPEECH_IME_CONFIG
    expect(imeConfigPath(env, '/home/user')).toBe(join(dir, 'dsh-speech-ime', 'config.json'))
  })

  it('resolves the Windows IME settings under APPDATA', () => {
    expect(imeConfigPath({ APPDATA: 'C:\\Users\\me\\AppData\\Roaming' }, 'C:\\Users\\me', 'win32'))
      .toBe(join('C:\\Users\\me\\AppData\\Roaming', 'dsh-speech-ime', 'config.json'))
  })
})

describe('IME trigger sources', () => {
  it('routes actions from the keyboard IPC source to the session subscription', () => {
    const hub = new TriggerHub()
    const keyboard = new IpcTriggerSource('keyboard')
    hub.add(keyboard)
    const events: string[] = []
    const stop = hub.subscribe((event) => {
      events.push(`${event.source}:${event.action}`)
    })
    keyboard.feed('press')
    keyboard.feed('release')
    keyboard.feed('cancel')
    stop()
    keyboard.feed('confirm')
    expect(events).toEqual(['keyboard:press', 'keyboard:release', 'keyboard:cancel'])
    hub.dispose()
  })
})

describe('recorder lookup', () => {
  it('finds an executable on PATH and ignores missing ones', async () => {
    const dir = await tempDir()
    await writeFile(join(dir, 'fake-recorder'), '#!/bin/sh\n')
    await chmod(join(dir, 'fake-recorder'), 0o755)
    expect(findOnPath('fake-recorder', { PATH: dir })).toBe(join(dir, 'fake-recorder'))
    expect(findOnPath('missing-recorder', { PATH: dir })).toBeUndefined()
  })
})

describe('trailing-silence auto stop', () => {
  function pcm(frames: number, amplitude: number): Uint8Array {
    const bytes = new Uint8Array(frames * 320 * 2)
    for (let index = 0; index < frames * 320; index += 1) {
      const value = Math.round(amplitude * 32_767)
      bytes[index * 2] = value & 0xff
      bytes[index * 2 + 1] = (value >> 8) & 0xff
    }
    return bytes
  }

  it('does not stop on silence alone, and stops after speech followed by a quiet tail', () => {
    const detector = new SilenceAutoStop({ minSilenceSeconds: 0.1, threshold: 0.01 })
    expect(detector.push(pcm(20, 0))).toBe(false)
    expect(detector.heardSpeech).toBe(false)
    expect(detector.push(pcm(2, 0.2))).toBe(false)
    expect(detector.heardSpeech).toBe(true)
    expect(detector.push(pcm(10, 0))).toBe(true)
  })

  it('buffers partial frames across pushes', () => {
    const detector = new SilenceAutoStop({ minSilenceSeconds: 0.02, threshold: 0.01 })
    const speech = pcm(1, 0.2)
    expect(detector.push(speech.subarray(0, 10))).toBe(false)
    expect(detector.push(speech.subarray(10))).toBe(false)
    expect(detector.heardSpeech).toBe(true)
    const silence = pcm(1, 0)
    expect(detector.push(silence.subarray(0, 5))).toBe(false)
    expect(detector.push(silence.subarray(5))).toBe(true)
  })
})

describe('cross-platform hotkey specs, recorder args, and UI spec', () => {
  it('translates Linux keysyms and validates chords per host platform', () => {
    expect(linuxHotkeySpec('Ctrl+Alt+Space')).toEqual({
      keysym: 0x0020, ctrl: true, alt: true, shift: false, meta: false,
    })
    expect(linuxHotkeySpec('F13')).toEqual({
      keysym: 0xffca, ctrl: false, alt: false, shift: false, meta: false,
    })
    expect(linuxHotkeySpec('Ctrl+Numpad0')).toEqual({
      keysym: 0xffb0, ctrl: true, alt: false, shift: false, meta: false,
    })
    expect(platformHotkeySpec('MediaPlayPause', 'linux')).toBeNull()
    expect(platformHotkeySpec('MediaPlayPause', 'darwin')).toBeNull()
    expect(platformHotkeySpec('Ctrl+F16', 'win32')).toMatchObject({ vk: 0x7f, ctrl: true })
    expect(platformHotkeySpec('Ctrl+F16', 'darwin')).toMatchObject({ keyCode: 106, ctrl: true })
    expect(platformHotkeySpec('Ctrl+Numpad5', 'darwin')).toMatchObject({ keyCode: 87, ctrl: true })
  })

  it('forwards explicit microphone device flags on Windows WASAPI and macOS recorders', () => {
    expect(recorderArguments('wasapi', '/tmp/a.wav', 'mic-id')).toEqual(['--device', 'mic-id', '--output', '/tmp/a.wav'])
    expect(recorderArguments('wasapi', '/tmp/a.wav', undefined)).toEqual(['--output', '/tmp/a.wav'])
    expect(recorderArguments('macos', '/tmp/a.wav', 'coreaudio-uid')).toEqual(['--device', 'coreaudio-uid', '--record', '/tmp/a.wav'])
    expect(recorderArguments('macos', '/tmp/a.wav', undefined)).toEqual(['--record', '/tmp/a.wav'])
  })

  it('loads the canonical cross-platform UI spec', () => {
    const spec = loadImeUiSpec()
    expect(spec.version).toBe(1)
    expect(spec.floatingMic.shape).toBe('rounded-square')
    expect(spec.floatingMic.states.idle.bg).toBe('#1F6FEB')
    expect(spec.floatingMic.states.recording.bg).toBe('#CF222E')
    expect(spec.statusHud.bg).toBe('#1C1C20')
    expect(spec.statusHud.errorDisplayMs).toBe(5000)
  })
})

describe('IME session state ordering and status notifier error preservation', () => {
  it('guards rapid toggleLocalDictation re-entry while starting', async () => {
    const events: ImeSessionEvent[] = []
    const session = new ImeSession({ environment: {}, onEvent: (e) => events.push(e) }) as unknown as {
      state: string
      stopped: boolean
      startUtterance: (source?: string) => Promise<void>
      toggleLocalDictation: () => Promise<void>
    }
    session.stopped = false
    session.state = 'idle'
    let starts = 0
    let release!: () => void
    const gate = new Promise<void>((resolve) => { release = resolve })
    session.startUtterance = async () => {
      starts += 1
      await gate
      session.state = 'recording'
    }
    const first = session.toggleLocalDictation()
    const second = session.toggleLocalDictation()
    release()
    await Promise.all([first, second])
    expect(starts).toBe(1)
  })

  it('rejects empty transcript instead of entering preview and emits state before preview', async () => {
    const events: ImeSessionEvent[] = []
    const session = new ImeSession({ environment: {}, onEvent: (e) => events.push(e) }) as unknown as {
      stopped: boolean
      state: string
      settings: { autoCommit: boolean; language: string; hotwordsEnabled: boolean; hotwords: string[]; hotwordsModels: string[] }
      descriptor: { kind: string }
      client: { transcribe: () => Promise<{ text: string; audioSeconds: number; inferenceSeconds: number }> }
      transcribeAudio: (audio: Uint8Array) => Promise<void>
    }
    session.stopped = false
    session.state = 'transcribing'
    session.descriptor = { kind: 'mimo' }
    session.settings = { autoCommit: false, language: 'auto', hotwordsEnabled: false, hotwords: [], hotwordsModels: [] }

    session.client = { transcribe: async () => ({ text: '   ', audioSeconds: 1, inferenceSeconds: 0.1 }) }
    await session.transcribeAudio(new Uint8Array([1, 2]))
    expect(session.state).toBe('idle')
    expect(events[0]).toMatchObject({ type: 'error', code: 'empty-transcript', expiresMs: 5000 })
    expect(events[1]).toMatchObject({ type: 'state', state: 'idle', preserveError: true })

    events.length = 0
    session.state = 'transcribing'
    session.client = { transcribe: async () => ({ text: '你好世界', audioSeconds: 1, inferenceSeconds: 0.1 }) }
    await session.transcribeAudio(new Uint8Array([1, 2]))
    expect(session.state).toBe('preview')
    expect(events.map(e => e.type)).toEqual(['state', 'preview'])
    expect(events[0]).toMatchObject({ type: 'state', state: 'preview', previewText: '你好世界' })
  })

  it('does not immediately close a fresh error notification on preserveError idle', async () => {
    const dir = await tempDir()
    const logFile = join(dir, 'notify.log')
    const fakeNotify = join(dir, 'notify-send')
    const fakeBusctl = join(dir, 'busctl')
    await writeText(fakeNotify, `#!${process.execPath}
const fs = require('node:fs')
fs.appendFileSync(${JSON.stringify(logFile)}, 'SHOW:' + process.argv.slice(2).join(' ') + '\\n')
console.log('42')
`)
    await writeText(fakeBusctl, `#!${process.execPath}
const fs = require('node:fs')
fs.appendFileSync(${JSON.stringify(logFile)}, 'CLOSE:' + process.argv.slice(2).join(' ') + '\\n')
`)
    await chmod(fakeNotify, 0o755)
    await chmod(fakeBusctl, 0o755)
    const notifier = new ImeStatusNotifier({
      platform: 'linux',
      notifySendCommand: fakeNotify,
      closeCommand: fakeBusctl,
    })
    notifier.handle({ type: 'state', state: 'recording', triggerSource: 'floating-mic' })
    notifier.handle({ type: 'error', message: '未识别到有效语音', expiresMs: 5000 })
    notifier.handle({ type: 'state', state: 'idle', preserveError: true })
    const { readFile } = await import('node:fs/promises')
    const deadline = Date.now() + 3_000
    let log = ''
    while (Date.now() < deadline) {
      log = await readFile(logFile, 'utf8').catch(() => '')
      if (log.includes('未识别到有效语音')) break
      await new Promise(resolve => setTimeout(resolve, 40))
    }
    expect(log).toContain('再次点击或按键结束')
    expect(log).toContain('未识别到有效语音')
    expect(log).not.toContain('CLOSE:')
    await notifier.dispose()
  })
})

describe('unified settings web lock clearing & one-time launch code', () => {
  it('requires double confirmation to clear a stale lock and exchanges one-time code for HttpOnly cookie', async () => {
    const dir = await tempDir()
    const dataRoot = join(dir, 'data')
    await writeText(join(dataRoot, 'locks', 'held.lock'), JSON.stringify({
      pid: 2_147_483_600, host: 'other-host', startedAt: Date.now(), token: 'dead', purpose: 'probe lock',
    }))
    const fakeController = {
      async describe() { return { devices: [], settings: { enabled: false }, status: {}, access: { state: 'ready' }, keyboardAccess: { state: 'ready' } } },
    } as unknown as RemoteController
    const env = {
      ...process.env,
      DSH_SPEECH_IME_CONFIG: join(dir, 'ime-config.json'),
      DSH_SPEECH_IME_SETTINGS_RUNTIME: join(dir, 'runtime.json'),
    }
    const server = await startSettingsWebServer({
      environment: env,
      platform: 'linux',
      controller: fakeController,
      imeSettings: {
        path: join(dir, 'ime-config.json'),
        dataRoot,
        read: () => readImeSettings(env),
        providers: () => [],
        save: async (next) => { await writeImeSettings(next, env); return next },
      },
    })
    try {
      const headers = { 'x-dsh-settings-token': server.token, 'content-type': 'application/json' }
      // One-time code exchange sets HttpOnly cookie and strips secret from URL via 302 redirect.
      const launchUrl = server.createLaunchUrl()
      const exchange = await fetch(launchUrl, { redirect: 'manual' })
      expect(exchange.status).toBe(302)
      expect(exchange.headers.get('location')).toBe('/')
      const setCookie = exchange.headers.get('set-cookie') ?? ''
      expect(setCookie).toContain('HttpOnly')
      expect(setCookie).toContain('SameSite=Strict')
      // Reusing the same one-time code must fail.
      const replay = await fetch(launchUrl, { redirect: 'manual' })
      expect(replay.status).toBe(403)
      // Cookie authorizes API calls without exposing token in query or custom header.
      const cookie = setCookie.split(';')[0] ?? ''
      const locksRes = await fetch(`http://127.0.0.1:${server.port}/api/locks`, { headers: { cookie } })
      expect(locksRes.status).toBe(200)
      const locksBody = (await locksRes.json()) as { locks: { name: string }[] }
      expect(locksBody.locks.map(l => l.name)).toEqual(['held'])

      // Missing or mismatched second confirmation must be refused.
      const bad1 = await fetch(`http://127.0.0.1:${server.port}/api/locks/clear`, {
        method: 'POST', headers, body: JSON.stringify({ name: 'held', confirmed: false, confirmName: 'held' }),
      })
      expect(bad1.status).toBe(400)
      const bad2 = await fetch(`http://127.0.0.1:${server.port}/api/locks/clear`, {
        method: 'POST', headers, body: JSON.stringify({ name: 'held', confirmed: true, confirmName: 'wrong' }),
      })
      expect(bad2.status).toBe(400)
      expect((await listPrepareLocks(dataRoot)).length).toBe(1)

      // Matching double confirmation removes the stale lock.
      const ok = await fetch(`http://127.0.0.1:${server.port}/api/locks/clear`, {
        method: 'POST', headers, body: JSON.stringify({ name: 'held', confirmed: true, confirmName: 'held' }),
      })
      expect(ok.status).toBe(200)
      expect((await listPrepareLocks(dataRoot)).length).toBe(0)
    } finally {
      await server.close()
    }
  })
})
