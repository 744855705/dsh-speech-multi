import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { chmod, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const SELECTED = 'AAAAAAAA-0000-0000-0000-000000000001'
const OTHER = 'BBBBBBBB-0000-0000-0000-000000000002'

let scratch = ''
let openLogKeys: typeof import('../ime/remote/host/platform/darwin/log-keys.ts').openLogKeys

beforeAll(async () => {
  scratch = await mkdtemp(join(tmpdir(), 'speech-remote-log-'))
  const command = join(scratch, 'fake-log.mjs')
  await writeFile(command, `#!${process.execPath}
const selected = '${SELECTED}'
const other = '${OTHER}'
const base = Date.now()
const lines = [
  { subsystem: 'com.apple.bluetooth', eventMessage: 'Dispatching GATT indication for device "' + other + '" to session "x" for BTLEServer', timestamp: new Date(base).toISOString() },
  { subsystem: 'com.apple.bluetooth', eventMessage: 'Updated input report for ID #2: {length = 2, bytes = 0x4300}', timestamp: new Date(base + 20).toISOString() },
  { subsystem: 'com.apple.bluetooth', eventMessage: 'Dispatching GATT indication for device "' + selected + '" to session "x" for BTLEServer', timestamp: new Date(base + 200).toISOString() },
  { subsystem: 'com.apple.bluetooth', eventMessage: 'Updated input report for ID #2: {length = 2, bytes = 0x4200}', timestamp: new Date(base + 220).toISOString() },
]
for (const line of lines) process.stdout.write(JSON.stringify(line) + '\\n')
setInterval(() => {}, 1000)
`, 'utf8')
  await chmod(command, 0o755)
  process.env.G9N9N_LOG_PREFIX = process.execPath
  process.env.G9N9N_LOG_COMMAND = command
  vi.resetModules()
  openLogKeys = (await import('../ime/remote/host/platform/darwin/log-keys.ts')).openLogKeys
})

afterAll(async () => {
  delete process.env.G9N9N_LOG_PREFIX
  delete process.env.G9N9N_LOG_COMMAND
  await rm(scratch, { recursive: true, force: true })
})

describe('macOS log key filtering', () => {
  it('delivers only reports attributed to the selected peripheral', async () => {
    const reports: number[][] = []
    const transport = await openLogKeys('30:A1:81:E1:4D:4E', SELECTED, {
      onReport: (data) => { reports.push([...data]) },
    })
    await new Promise((resolve) => setTimeout(resolve, 400))
    transport.close()
    expect(reports).toEqual([[0x02, 0x42, 0x00]])
  })

  it('refuses to open the log path without a peripheral identity', async () => {
    await expect(openLogKeys('30:A1:81:E1:4D:4E', '', { onReport: () => undefined }))
      .rejects.toThrow(/no CoreBluetooth peripheral identity/)
  })
})
