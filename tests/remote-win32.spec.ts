/**
 * The Windows remote backend's pure decisions, ported from dsh-g9n9n-remote's
 * tests/win32.test.mjs: candidate parsing, firmware-aware device routing,
 * ETW report normalization, the registry probe, and address-bound handles.
 */
import { afterAll, describe, expect, it } from 'vitest'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { parseWindowsCandidateLines } from '../ime/remote/host/platform/win32/helper-process.ts'
import { remotesFromCandidates } from '../ime/remote/host/platform/win32/devices.ts'
import { reportForDecoder } from '../ime/remote/host/platform/win32/keys.ts'
import { dwordFromRegQuery, etwSettingsOk, ETW_COMMAND } from '../ime/remote/host/platform/win32/access.ts'
import { AddressBindings } from '../ime/remote/host/platform/win32/binding-store.ts'
import { keysOf } from '../ime/remote/host/devices/g9n9n.ts'
import { parseHostEvent } from '../ime/remote/shared/protocol.ts'

describe('Windows remote backend decisions', () => {
  it('parses candidate lines tolerantly and ignores non-candidate events', () => {
    const candidates = parseWindowsCandidateLines([
      '{"event":"listed"}',
      '{not json',
      JSON.stringify({
        event: 'candidate',
        address: '47:54:51:78:71:43',
        path: '\\\\?\\hid#first',
        name: '',
        usagePage: 12,
        usage: 1,
        inputLength: 3,
      }),
      JSON.stringify({ event: 'candidate', address: 12 }),
    ].join('\n'))
    expect(candidates.length).toBe(1)
    expect(candidates[0]?.address).toBe('47:54:51:78:71:43')
  })

  it('collapses consumer collections to one remote per canonical address', () => {
    const base = { name: '', usagePage: 0x000c, usage: 0x0001, inputLength: 3 }
    const remotes = remotesFromCandidates([
      { ...base, address: '47:54:51:78:71:43', path: 'p1' },
      { ...base, address: '47:54:51:78:71:43', path: 'duplicate' },
      { ...base, address: '70:4f:08:22:05:30', path: 'p2' },
      { ...base, address: '70:4F:08:22:05:30', path: 'vendor', usagePage: 0xff01 },
      { ...base, address: 'not-an-address', path: 'bad' },
    ])
    expect(remotes.length).toBe(2)
    expect(remotes[0]?.address).toBe('47:54:51:78:71:43')
    expect(remotes[0]?.name).toBe('Chromecast Remote')
    expect(remotes[0]?.path).toBe('p1')
    expect(remotes[1]?.address).toBe('70:4F:08:22:05:30')
  })

  it('normalizes 26.2 ETW index snapshots to the shared key decoder shape', () => {
    const expected = [...keysOf(Uint8Array.from([0x01, 0x05, 0x00]))]
    const eight = Uint8Array.from([0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
    expect([...reportForDecoder(eight)]).toEqual([0x01, 0x05, 0x00])
    expect([...keysOf(reportForDecoder(eight))]).toEqual(expected)
    expect([...reportForDecoder(Uint8Array.from([0x05, 0x00]))]).toEqual([0x01, 0x05, 0x00])
    expect([...reportForDecoder(Uint8Array.from([0x05]))]).toEqual([0x01, 0x05, 0x00])
    const already = Uint8Array.from([0x01, 0x05, 0x00])
    expect(reportForDecoder(already)).toBe(already)
    const notIndexed = Uint8Array.from([0x05, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00])
    expect(reportForDecoder(notIndexed)).toBe(notIndexed)
  })

  it('requires all three measured BthPort ETW values', () => {
    const query = [
      'HKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Services\\BthPort\\Parameters',
      '    EtwLogSensitiveData    REG_DWORD    0x1',
      '    MaxEtwBytes    REG_DWORD    0x400',
      '    EtwDropLargeEvents    REG_DWORD    0x0',
    ].join('\r\n')
    expect(dwordFromRegQuery(query, 'MaxEtwBytes')).toBe(1024)
    expect(dwordFromRegQuery(query, 'missing')).toBeNull()
    expect(etwSettingsOk(query)).toBe(true)
    expect(etwSettingsOk(query.replace('0x1\r\n', '0x0\r\n'))).toBe(false)
    expect(etwSettingsOk(query.replace('0x400', '0x3ff'))).toBe(false)
    expect(etwSettingsOk(query.replace('0x0', '0x1'))).toBe(false)
    expect(ETW_COMMAND).toMatch(/EtwLogSensitiveData -Value 1/u)
    expect(ETW_COMMAND).toMatch(/MaxEtwBytes -Value 1024/u)
    expect(ETW_COMMAND).toMatch(/EtwDropLargeEvents -Value 0/u)
  })

  it('accepts etw in the status contract and rejects an invented path', () => {
    expect(parseHostEvent('{"kind":"status","keys":true,"keyPath":"etw"}')).toEqual({
      kind: 'status',
      keys: true,
      keyPath: 'etw',
    })
    expect(parseHostEvent('{"kind":"status","keyPath":"magic"}')).toEqual({ kind: 'status' })
  })

  it('binds the current voice connection handle and drops stale publishes and timeouts', async () => {
    const bindings = new AddressBindings()
    const first = bindings.begin('47:54:51:78:71:43')
    const waiting = bindings.wait('47:54:51:78:71:43', 500)
    bindings.publish('47:54:51:78:71:43', 512, first)
    expect(await waiting).toBe(512)
    expect(await bindings.wait('47:54:51:78:71:43', 50)).toBe(512)

    const second = bindings.begin('47:54:51:78:71:43')
    let lateSettled = false
    const reconnected = bindings.wait('47:54:51:78:71:43', 500).then((handle) => {
      lateSettled = true
      return handle
    })
    bindings.publish('47:54:51:78:71:43', 600, first)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(lateSettled).toBe(false)
    bindings.publish('47:54:51:78:71:43', 700, second)
    expect(await reconnected).toBe(700)
    bindings.forget('47:54:51:78:71:43', second)
    expect(await bindings.wait('47:54:51:78:71:43', 20)).toBeNull()
  })
})

const scratch = mkdtempSync(join(tmpdir(), 'speech-win32-helper-'))
afterAll(() => { rmSync(scratch, { recursive: true, force: true }) })
const fakeHelper = join(scratch, 'fake-helper.cjs')
writeFileSync(
  fakeHelper,
  [
    "const readline = require('node:readline')",
    "console.log(JSON.stringify({ event: 'ready' }))",
    "if (process.argv[2] === 'keys') console.log(JSON.stringify(process.argv[4] === 'hid' ? { event: 'report', data: '010700', channel: 'hid' } : { event: 'report', data: '0500000000000000', channel: 'etw' }))",
    'readline.createInterface({ input: process.stdin }).on("line", line => {',
    '  if (line.startsWith("write ")) {',
    "    console.log(JSON.stringify({ event: 'frame', data: '0a01', channel: 'audio' }))",
    "    console.log(JSON.stringify({ event: 'frame', data: '0a01', channel: 'audio' }))",
    '  }',
    '  if (line === "quit") process.exit(0)',
    '})',
  ].join('\n'),
)
const previousHelper = process.env.DSH_SPEECH_REMOTE_HELPER
const previousPrefix = process.env.DSH_SPEECH_REMOTE_HELPER_PREFIX
process.env.DSH_SPEECH_REMOTE_HELPER = fakeHelper
process.env.DSH_SPEECH_REMOTE_HELPER_PREFIX = process.execPath
afterAll(() => {
  if (previousHelper === undefined) delete process.env.DSH_SPEECH_REMOTE_HELPER
  else process.env.DSH_SPEECH_REMOTE_HELPER = previousHelper
  if (previousPrefix === undefined) delete process.env.DSH_SPEECH_REMOTE_HELPER_PREFIX
  else process.env.DSH_SPEECH_REMOTE_HELPER_PREFIX = previousPrefix
})

const waitFor = async (predicate: () => boolean, timeoutMs = 4000): Promise<void> => {
  const until = Date.now() + timeoutMs
  while (!predicate() && Date.now() < until) await new Promise((resolve) => setTimeout(resolve, 20))
  expect(predicate()).toBe(true)
}

describe.runIf(process.platform === 'win32')('Windows remote helper wrappers (stand-in helper)', () => {
  it('deduplicates voice frames, attaches the selected address/channel and ends on close', async () => {
    const { openVoice } = await import('../ime/remote/host/platform/win32/voice.ts')
    const address = '47:54:51:78:71:43'
    const frames: { data: number[]; source: unknown }[] = []
    const voice = await openVoice(address, { onFrame: (data, source) => frames.push({ data: [...data], source }) })
    expect(voice.write(Uint8Array.from([0x01, 0x02]))).toBe(true)
    await waitFor(() => frames.length > 0)
    await new Promise((resolve) => setTimeout(resolve, 60))
    expect(frames.length).toBe(1)
    expect(frames[0]?.data).toEqual([0x0a, 0x01])
    expect(frames[0]?.source).toEqual({ address, channel: 'win32-audio' })
    voice.close()
    await voice.ended
    expect(voice.write(Uint8Array.from([0x01]))).toBe(false)
  })

  it('normalizes 26.2 reports and announces the etw path', async () => {
    const { openKeys } = await import('../ime/remote/host/platform/win32/keys.ts')
    const address = '47:54:51:78:71:43'
    const reports: { data: number[]; source: unknown }[] = []
    let path: string | null = null
    const keys = await openKeys(address, {
      onReport: (data, source) => reports.push({ data: [...data], source }),
      onPath: (value) => { path = value },
    }, { firmware: async () => '26.2', waitForBinding: async () => 0x0200 })
    await waitFor(() => reports.length > 0)
    expect(reports[0]?.data).toEqual([0x01, 0x05, 0x00])
    expect(reports[0]?.source).toEqual({ address, channel: 'win32-etw' })
    expect(path).toBe('etw')
    expect(keys.path).toBe(`win32:${address}`)
    keys.close()
    await keys.ended
  })

  it('forwards direct HID reports unchanged and announces the hid path', async () => {
    const { openKeys } = await import('../ime/remote/host/platform/win32/keys.ts')
    const address = '70:4F:08:22:05:30'
    const reports: { data: number[]; source: unknown }[] = []
    let path: string | null = null
    const keys = await openKeys(address, {
      onReport: (data, source) => reports.push({ data: [...data], source }),
      onPath: (value) => { path = value },
    }, { firmware: async () => '26.5' })
    await waitFor(() => reports.length > 0)
    expect(reports[0]?.data).toEqual([0x01, 0x07, 0x00])
    expect(reports[0]?.source).toEqual({ address, channel: 'win32-hid' })
    expect(path).toBe('hid')
    keys.close()
    await keys.ended
  })
})
