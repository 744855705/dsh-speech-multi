/** Regression: the Windows IME control helper must not use a temp-file lock. */
import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { hostname, tmpdir } from 'node:os'
import { join } from 'node:path'
import { ImeServer } from '../ime/helper/server.ts'
import type { ImeSession } from '../ime/helper/session.ts'

const cleanups: (() => Promise<void>)[] = []
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup() })

describe.runIf(process.platform === 'win32')('Windows IME control helper single-instance', () => {
  it('ignores a stale temp lock and rejects a second listener on the same named pipe', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'speech-ime-control-pipe-'))
    cleanups.push(async () => { await rm(dir, { recursive: true, force: true }) })
    const lockPath = join(dir, 'dsh-speech-ime-control.lock')
    const legacyLock = JSON.stringify({ pid: process.pid, host: hostname(), startedAt: Date.now(), token: 'legacy-lock', purpose: 'dsh-speech-ime-control' })
    await writeFile(lockPath, legacyLock)
    const session = {
      currentSettings: { hotkey: 'Ctrl+Alt+Space', triggerMode: 'hold', autoCommit: true, language: 'auto', floatingMicSize: 30 },
      provider: { id: 'test-provider' },
      providerOptions: [],
      currentState: 'idle',
      root: dir,
    } as unknown as ImeSession
    const socketPath = `\\\\.\\pipe\\dsh-speech-ime-control-test-${process.pid}-${Date.now()}`
    const environment = { ...process.env, TEMP: dir, TMP: dir }
    const first = new ImeServer({ session, socketPath, onTrigger: () => undefined, environment })
    await first.listen()
    cleanups.push(async () => { await first.close() })
    expect(await readFile(lockPath, 'utf8')).toBe(legacyLock)
    const second = new ImeServer({ session, socketPath, onTrigger: () => undefined, environment })
    await expect(second.listen()).rejects.toThrow(/already running/)
    await second.close().catch(() => undefined)
  })
})
