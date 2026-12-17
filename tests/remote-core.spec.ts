import { describe, expect, it } from 'vitest'
import { keysOf, edgesOf } from '../ime/remote/host/devices/g9n9n.ts'
import { parseCapabilities, parseControl } from '../ime/remote/host/devices/atvv.ts'
import { normalizeAddress } from '../ime/remote/host/core/address.ts'
import { windowsVirtualKeyCodes } from '../ime/remote/actions/win32.ts'

describe('copied G9N9N protocol modules', () => {
  it('decodes the report layouts that carry the same key differently', () => {
    expect([...keysOf(Uint8Array.from([0x02, 0x41, 0x00]))]).toEqual(['ok'])
    expect([...keysOf(Uint8Array.from([0x01, 0x07, 0x00]))]).toEqual(['ok'])
    expect([...keysOf(Uint8Array.from([0x02, 0x00, 0x00]))]).toEqual([])
    expect(edgesOf(new Set(['ok']), new Set(['up']))).toEqual([
      { key: 'ok', kind: 'up' },
      { key: 'up', kind: 'down' },
    ])
  })

  it('reads capability frames and control start/stop frames', () => {
    const caps = parseCapabilities(Uint8Array.from([0x0b, 0x01, 0x00, 0x02, 0x03, 0x00, 0x78]))
    expect(caps).toMatchObject({ version: 0x0100, selectedCodec: 0x02, sampleRate: 16_000, frameSize: 120 })
    expect(parseControl(Uint8Array.from([0x04, 0x00, 0x00, 0x07]))).toEqual({
      kind: 'audio-start', sessionId: 7,
    })
    expect(parseControl(Uint8Array.from([0x00]))).toEqual({ kind: 'audio-stop', sessionId: null })
  })

  it('normalizes Bluetooth addresses consistently', () => {
    expect(normalizeAddress('aa:bb:cc:dd:ee:ff')).toBe('AA:BB:CC:DD:EE:FF')
    expect(normalizeAddress('aa-bb-cc-dd-ee-ff')).toBe('AA:BB:CC:DD:EE:FF')
    expect(normalizeAddress('not-an-address')).toBeNull()
  })

  it('maps the canonical chord to Windows virtual-key codes', () => {
    expect(windowsVirtualKeyCodes({ code: 'Space', ctrl: true, alt: false, shift: true, meta: false }))
      .toEqual([0xa2, 0xa0, 0x20])
    expect(windowsVirtualKeyCodes({ code: 'ArrowUp', ctrl: false, alt: false, shift: false, meta: false }))
      .toEqual([0x26])
    expect(() => windowsVirtualKeyCodes({ code: 'NotSupported', ctrl: false, alt: false, shift: false, meta: false }))
      .toThrow()
  })
})
