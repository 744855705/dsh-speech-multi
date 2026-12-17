import { describe, expect, it } from 'vitest'
import { frameBelongsTo } from '../ime/remote/host/core/device-assignment.ts'
import { VoiceSession } from '../ime/remote/host/core/voice-session.ts'
import { REFERENCE_FIRMWARE } from '../ime/remote/host/core/voice-firmware.ts'
import { watchKeys } from '../ime/remote/host/core/keys/key-session.ts'
import { BLUEZ_DRIVER } from '../ime/remote/host/platform/linux/bluez-driver.ts'
import type { KeyLinkFactory, RemoteFrameSource } from '../ime/remote/host/platform/backend.ts'

const SELECTED = '70:4F:08:22:05:30'
const FOREIGN = '47:54:51:78:71:43'

function capabilities(): Uint8Array {
  // ATVV 1.0, ADPCM (16 kHz), frame size 0x78.
  return Uint8Array.from([0x0b, 0x01, 0x00, 0x02, 0x03, 0x00, 0x78])
}

describe('shared remote device assignment', () => {
  it('matches the selected remote with normalized addresses and drops bad or foreign sources', () => {
    expect(frameBelongsTo(SELECTED, undefined)).toBe(true)
    expect(frameBelongsTo(SELECTED, { address: '70-4f-08-22-05-30' })).toBe(true)
    expect(frameBelongsTo(SELECTED, { address: FOREIGN })).toBe(false)
    expect(frameBelongsTo(SELECTED, { address: '' })).toBe(false)
    expect(frameBelongsTo(SELECTED, { address: 'not-an-address' })).toBe(false)
  })

  it('drops voice frames attributed to another remote before they reach episodes', async () => {
    let handlers: { onFrame: (data: Uint8Array, source?: RemoteFrameSource) => void } | undefined
    const started: number[] = []
    const captures: unknown[] = []
    const session = new VoiceSession(
      async next => {
        handlers = next
        return {
          write: () => true,
          ended: new Promise<void>(() => {}),
          close: () => {},
        }
      },
      {
        onStart: id => { started.push(id) },
        onCapture: capture => { captures.push(capture) },
        onEmpty: () => {},
        onLink: () => {},
      },
      REFERENCE_FIRMWARE,
      'remote',
      REFERENCE_FIRMWARE.keepAliveMs,
      SELECTED,
    )
    session.start()
    await new Promise(resolve => setImmediate(resolve))
    expect(handlers).toBeDefined()

    const foreign: RemoteFrameSource = {
      address: FOREIGN,
      channel: '/org/bluez/hci0/dev_47_54_51_78_71_43/service0010/char0011',
    }
    handlers!.onFrame(capabilities(), foreign)
    handlers!.onFrame(Uint8Array.from([0x04, 0x00, 0x00, 0x01]), foreign)
    for (let index = 0; index < 20; index += 1) handlers!.onFrame(new Uint8Array(120), foreign)
    handlers!.onFrame(Uint8Array.from([0x00]), foreign)
    await new Promise(resolve => setImmediate(resolve))
    expect(started).toEqual([])
    expect(captures).toEqual([])

    const selected: RemoteFrameSource = {
      address: SELECTED,
      channel: '/org/bluez/hci0/dev_70_4F_08_22_05_30/service0010/char0011',
    }
    handlers!.onFrame(capabilities(), selected)
    handlers!.onFrame(Uint8Array.from([0x04, 0x00, 0x00, 0x01]), selected)
    for (let index = 0; index < 20; index += 1) handlers!.onFrame(new Uint8Array(120), selected)
    handlers!.onFrame(Uint8Array.from([0x00]), selected)
    await new Promise(resolve => setImmediate(resolve))
    expect(started).toEqual([1])
    expect(captures).toHaveLength(1)
    session.stop()
  })

  it('drops key reports attributed to another remote and accepts the selected remote', async () => {
    let handlers: { onReport: (data: Uint8Array, source?: RemoteFrameSource) => void } | undefined
    let endLink: (() => void) | undefined
    const events: unknown[] = []
    const backend = {
      async openKeys(_address: string, next: { onReport: (data: Uint8Array, source?: RemoteFrameSource) => void }) {
        handlers = next
        const ended = new Promise<void>(resolve => { endLink = resolve })
        return { path: '/dev/hidraw-test', ended, close: () => { endLink?.() } }
      },
    } as unknown as KeyLinkFactory
    const session = watchKeys(backend, SELECTED, {
      publish: event => { events.push(event) },
      isStopped: () => false,
    })
    await new Promise(resolve => setImmediate(resolve))
    expect(handlers).toBeDefined()

    handlers!.onReport(Uint8Array.from([0x02, 0x41, 0x00]), { address: FOREIGN, channel: '/dev/hidraw-a' })
    expect(events.filter(event => (event as { kind?: string }).kind === 'key')).toEqual([])

    handlers!.onReport(Uint8Array.from([0x02, 0x41, 0x00]), { address: SELECTED, channel: '/dev/hidraw-b' })
    handlers!.onReport(Uint8Array.from([0x02, 0x00, 0x00]), { address: SELECTED, channel: '/dev/hidraw-b' })
    expect(events.filter(event => (event as { kind?: string }).kind === 'key')).toEqual([
      { kind: 'key', key: 'ok', edge: 'down' },
      { kind: 'key', key: 'ok', edge: 'up' },
    ])
    session.stop()
    endLink?.()
    await session.done
  })

  it('attributes BlueZ notifications to the device address in the D-Bus path', () => {
    expect(BLUEZ_DRIVER).toContain('def address_from_path(path):')
    expect(BLUEZ_DRIVER).toContain("path_keyword='path'")
    expect(BLUEZ_DRIVER).toContain("emit('frame', data, path, address)")
    expect(BLUEZ_DRIVER).toContain("message['address'] = address")
  })
})
