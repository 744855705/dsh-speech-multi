import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { chmod, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { pickRemote } from '../ime/remote/host/core/discovery.ts'

const ADDRESS = '30:A1:81:E1:4D:4E'
const OTHER = '30:A1:81:E1:4D:4F'
const PERIPHERAL = 'AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE'

interface DarwinModules {
  readonly helper: typeof import('../ime/remote/host/platform/darwin/helper-process.ts')
  readonly voice: typeof import('../ime/remote/host/platform/darwin/voice.ts')
  readonly keys: typeof import('../ime/remote/host/platform/darwin/keys.ts')
}

let scratch = ''
let modules: DarwinModules

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms))

beforeAll(async () => {
  scratch = await mkdtemp(join(tmpdir(), 'speech-remote-darwin-'))
  const helper = join(scratch, 'helper.mjs')
  await writeFile(helper, `#!${process.execPath}
const out = (line) => process.stdout.write(JSON.stringify(line) + '\\n')
const [mode, address, peripheral] = process.argv.slice(2)
const scenario = process.env.G9N9N_FAKE_REMOTE_SCENARIO || 'ok'
if (mode === 'identity') {
  if (address === '${ADDRESS}') out({ event: 'identity', address, peripheral: '${PERIPHERAL.toLowerCase()}' })
  else if (address === '${OTHER}') out({ event: 'identity', address, peripheral: '' })
  else out({ event: 'error', reason: 'no identity for ' + address })
  process.exit(0)
}
if (mode === 'voice') {
  process.stdin.setEncoding('utf8')
  process.stdin.on('data', (chunk) => { if (chunk.includes('quit')) process.exit(0) })
  const bound = scenario === 'wrong-bound' ? '00000000-0000-0000-0000-000000000000' : peripheral
  out({ event: 'bound', address, peripheral: bound })
  out({ event: 'ready', address, peripheral: bound })
  if (scenario === 'frames' || scenario === 'foreign-frame') {
    setTimeout(() => {
      if (scenario === 'foreign-frame') {
        out({ event: 'frame', data: '01', channel: 'ch', address: '70:4F:08:22:16:E5', peripheral: '00000000-0000-0000-0000-000000000000' })
      }
      out({ event: 'frame', data: '02', channel: 'ch', address, peripheral })
    }, 30)
  }
  setInterval(() => {}, 1000)
}
if (mode === 'keys') {
  process.stdin.setEncoding('utf8')
  process.stdin.on('data', (chunk) => { if (chunk.includes('quit')) process.exit(0) })
  out({ event: 'ready' })
  setTimeout(() => {
    out({ event: 'report', data: '02', address: '70:4F:08:22:16:E5', peripheral: '00000000-0000-0000-0000-000000000000' })
    out({ event: 'report', data: '03', address, peripheral: '${PERIPHERAL}' })
    out({ event: 'report', data: '04', address, peripheral: '11111111-1111-1111-1111-111111111111' })
  }, 30)
  setInterval(() => {}, 1000)
}
setInterval(() => {}, 1000)
`, 'utf8')
  await chmod(helper, 0o755)
  process.env.G9N9N_HELPER_PATH = helper
  process.env.G9N9N_HELPER_PREFIX = process.execPath
  modules = {
    helper: await import('../ime/remote/host/platform/darwin/helper-process.ts'),
    voice: await import('../ime/remote/host/platform/darwin/voice.ts'),
    keys: await import('../ime/remote/host/platform/darwin/keys.ts'),
  }
})

afterAll(async () => {
  delete process.env.G9N9N_HELPER_PATH
  delete process.env.G9N9N_HELPER_PREFIX
  delete process.env.G9N9N_FAKE_REMOTE_SCENARIO
  await rm(scratch, { recursive: true, force: true })
})

describe('macOS remote identity binding', () => {
  it('resolves an address to its upper-case CoreBluetooth UUID and fails closed otherwise', async () => {
    await expect(modules.helper.resolveRemotePeripheral(ADDRESS)).resolves.toBe(PERIPHERAL)
    await expect(modules.helper.resolveRemotePeripheral(OTHER)).rejects.toThrow(/no CoreBluetooth identity/)
    await expect(modules.helper.resolveRemotePeripheral('AA:BB:CC:DD:EE:FF')).rejects.toThrow(/no identity/)
  })

  it('rejects a helper that bound another peripheral before streaming', async () => {
    process.env.G9N9N_FAKE_REMOTE_SCENARIO = 'wrong-bound'
    await expect(modules.voice.openAtvv(ADDRESS, PERIPHERAL, { onFrame: () => undefined }))
      .rejects.toThrow(/bound another remote/)
  })

  it('delivers only frames attributed to the selected address and peripheral', async () => {
    process.env.G9N9N_FAKE_REMOTE_SCENARIO = 'foreign-frame'
    const frames: { data: number[]; address?: string }[] = []
    const transport = await modules.voice.openAtvv(ADDRESS, PERIPHERAL, {
      onFrame: (data, source) => {
        frames.push({ data: [...data], address: source?.address })
      },
    })
    await wait(150)
    transport.close()
    expect(frames).toHaveLength(1)
    expect(frames[0]?.data).toEqual([0x02])
    expect(frames[0]?.address).toBe(ADDRESS)
  })

  it('filters native key reports by the selected address and peripheral, and passes the UUID to the log path', async () => {
    process.env.G9N9N_FAKE_REMOTE_SCENARIO = 'keys'
    const reports: number[] = []
    let logAddress = ''
    let logPeripheral = ''
    const transport = await modules.keys.openKeys(ADDRESS, {
      onReport: (data) => { reports.push(data[0] ?? 0) },
    }, {
      peripheralOf: async () => PERIPHERAL,
      profileInstalled: async () => true,
      openLog: async (address, peripheral) => {
        logAddress = address
        logPeripheral = peripheral
        return {
          path: 'log:test',
          ended: new Promise(() => undefined),
          close: () => undefined,
        }
      },
      recheckMs: 60_000,
    })
    await wait(150)
    transport.close()
    expect(reports).toEqual([0x03])
    expect(logAddress).toBe(ADDRESS)
    expect(logPeripheral).toBe(PERIPHERAL)
  })
})

describe('remote discovery no-fallback rule', () => {
  it('does not replace a remembered offline remote with the only online one', () => {
    const remotes = [
      { address: 'AA:BB:CC:DD:EE:FF', name: 'Chromecast Remote' },
      { address: '11:22:33:44:55:66', name: 'Chromecast Remote' },
    ]
    expect(pickRemote('AA:BB:CC:DD:EE:FF', remotes)).toBe('AA:BB:CC:DD:EE:FF')
    expect(pickRemote('99:99:99:99:99:99', remotes)).toBeNull()
    expect(pickRemote(null, [remotes[0]!])).toBe('AA:BB:CC:DD:EE:FF')
    expect(pickRemote(null, remotes)).toBeNull()
  })
})
