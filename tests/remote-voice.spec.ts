import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { RemoteController } from '../ime/remote/controller.ts'
import { writeRemoteSettings } from '../ime/remote/config.ts'
import { READY, type AccessState, type Backend, type Remote } from '../ime/remote/host/platform/backend.ts'
import type { PlatformActions } from '../ime/remote/actions/platform.ts'

const dirs: string[] = []
afterEach(async () => {
  await Promise.all(dirs.splice(0).map(dir => rm(dir, { recursive: true, force: true })))
})

const ADDRESS = 'AA:BB:CC:DD:EE:FF'

function capabilities(): Uint8Array {
  // ATVV 1.0, ADPCM (16 kHz), frame size 0x78.
  return Uint8Array.from([0x0b, 0x01, 0x00, 0x02, 0x03, 0x00, 0x78])
}

function audioFrames(count: number): Uint8Array[] {
  return Array.from({ length: count }, () => new Uint8Array(120))
}

describe('remote voice delivery', () => {
  it('turns an ATVV press into WAV and sends short presses to cancel instead of the recognizer', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'speech-remote-voice-'))
    dirs.push(dir)
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      DSH_SPEECH_IME_REMOTE_CONFIG: join(dir, 'remote.json'),
    }
    await writeRemoteSettings({
      schemaVersion: 1,
      enabled: true,
      address: ADDRESS,
      keys: {},
    }, env)

    let handlers: { onFrame: (data: Uint8Array) => void } | undefined
    const ended = new Promise<void>(() => {})
    const backend: Backend = {
      platform: 'linux',
      async openVoice(_address, next) {
        handlers = next
        return { write: () => true, ended, close: () => {} }
      },
      async openKeys() {
        return { path: '/dev/hidraw-test', ended: new Promise<void>(() => {}), close: () => {} }
      },
      async access(): Promise<AccessState> { return READY },
      list: (): Remote[] => [],
      choose: () => null,
    }
    const actions: PlatformActions = {
      platform: 'linux',
      keyboard: { async inject() {}, async access() { return READY } },
      launcher: { async open() {} },
    }
    const started: number[] = []
    const cancelled: number[] = []
    const finished: { id: number; audio: Uint8Array }[] = []
    const controller = new RemoteController({
      environment: env,
      platform: 'linux',
      live: true,
      ime: {
        async toggleDictation() {},
        async cancelDictation() {},
        async confirmDictation() {},
        async prepareProvider() {},
        async openSettings() {},
      },
      remoteVoice: {
        start: id => {
          started.push(id)
          return true
        },
        finish: async (id, audio) => { finished.push({ id, audio }) },
        cancel: id => { cancelled.push(id) },
        cancelActive: () => {},
      },
      loadBackend: async () => backend,
      loadPlatformActions: async () => actions,
    })
    await controller.init()
    await new Promise(resolve => setImmediate(resolve))
    expect(handlers).toBeDefined()
    handlers!.onFrame(capabilities())
    handlers!.onFrame(Uint8Array.from([0x04, 0x00, 0x00, 0x01]))
    for (const frame of audioFrames(20)) handlers!.onFrame(frame)
    handlers!.onFrame(Uint8Array.from([0x00]))
    await new Promise(resolve => setImmediate(resolve))
    expect(started).toEqual([1])
    expect(cancelled).toEqual([])
    expect(finished).toHaveLength(1)
    expect(finished[0]?.audio.subarray(0, 4)).toEqual(Uint8Array.from([0x52, 0x49, 0x46, 0x46]))

    // The next press is too short and must not reach the recognizer.
    handlers!.onFrame(Uint8Array.from([0x04, 0x00, 0x00, 0x02]))
    for (const frame of audioFrames(1)) handlers!.onFrame(frame)
    handlers!.onFrame(Uint8Array.from([0x00]))
    await new Promise(resolve => setImmediate(resolve))
    expect(started).toEqual([1, 2])
    expect(cancelled).toEqual([2])
    expect(finished).toHaveLength(1)
    await controller.dispose()
  })
})
