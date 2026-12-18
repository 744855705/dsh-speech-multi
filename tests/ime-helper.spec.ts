import { afterEach, describe, expect, it } from 'vitest'
import { chmod, mkdir, mkdtemp, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { imeConfigPath, readImeSettings, writeImeSettings } from '../ime/helper/settings.ts'
import { IpcTriggerSource, TriggerHub } from '../ime/helper/triggers.ts'
import { findOnPath } from '../ime/helper/recorder.ts'
import { SilenceAutoStop } from '../ime/helper/auto-stop.ts'
import { runSettingsUi } from '../ime/helper/settings-ui.ts'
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
    expect(defaults.hotwordsModels).toEqual(['funasr'])
    await writeImeSettings({
      ...defaults,
      providerId: 'multi-gpu-qwen3-1.7b-q8',
      language: 'en',
      triggerMode: 'toggle',
      hotkey: 'Ctrl+Shift+Space',
      autoCommit: false,
      floatingMicSize: 42,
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

describe('IME settings dialog lock clearing', () => {
  async function runDialog(secondConfirm: 'yes' | 'no'): Promise<{ readonly locks: number; readonly configExists: boolean }> {
    const dir = await tempDir()
    const dataRoot = join(dir, 'data')
    const statePath = join(dir, 'dialog-state.json')
    await writeText(join(dataRoot, 'locks', 'held.lock'), JSON.stringify({
      pid: 2_147_483_600, host: 'other-host', startedAt: Date.now(), token: 'dead', purpose: 'probe lock',
    }))
    await writeText(join(dir, 'zenity'), `#!/usr/bin/env node
const fs = require('node:fs')
const args = process.argv.slice(2)
const title = args.includes('--text') ? args[args.indexOf('--text') + 1] : ''
const statePath = process.env.FAKE_ZENITY_STATE
const state = fs.existsSync(statePath) ? JSON.parse(fs.readFileSync(statePath, 'utf8')) : { menu: 0, question: 0 }
const save = () => fs.writeFileSync(statePath, JSON.stringify(state))
if (args.includes('--list')) {
  if (title === '准备锁') console.log('0|held.lock — 僵死')
  else if (title === 'DSH 语音输入设置') { console.log((state.menu++ === 0 ? 'locks' : 'close') + '|x'); save() }
  process.exit(0)
}
if (args.includes('--question')) {
  state.question += 1
  save()
  process.exit(state.question > 1 && process.env.FAKE_SECOND_CONFIRM !== 'yes' ? 1 : 0)
}
process.exit(1)
`)
    await chmod(join(dir, 'zenity'), 0o755)
    const environment = {
      ...process.env,
      PATH: `${dir}:${process.env.PATH ?? ''}`,
      DSH_SPEECH_IME_DATA_ROOT: dataRoot,
      DSH_SPEECH_IME_CONFIG: join(dir, 'ime-config.json'),
      DSH_SPEECH_IME_DIALOG: 'zenity',
      FAKE_ZENITY_STATE: statePath,
      FAKE_SECOND_CONFIRM: secondConfirm,
    }
    await runSettingsUi(environment)
    return { locks: (await listPrepareLocks(dataRoot)).length, configExists: await pathExists(join(dir, 'ime-config.json')) }
  }

  it('clears a stale lock only after both confirmations', async () => {
    expect(await runDialog('yes')).toEqual({ locks: 0, configExists: true })
    expect(await runDialog('no')).toEqual({ locks: 1, configExists: true })
  })
})
