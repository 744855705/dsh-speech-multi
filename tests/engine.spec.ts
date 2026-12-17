import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { acquireFileLock, LockHeldError, readLockFile } from '../src/engine/file-lock.ts'
import {
  acquirePrepareLock,
  clearPrepareLock,
  listPrepareLocks,
  prepareLockPath,
} from '../src/engine/prepare-lock.ts'
import {
  InsufficientVramError,
  precheckVram,
  readVramReservations,
  releaseVram,
  reserveVram,
  vramReservationOf,
} from '../src/engine/gpu-ledger.ts'
import {
  readSelections,
  releaseClientSelection,
  selectionHolders,
  switchSelection,
} from '../src/engine/selection.ts'

const created: string[] = []
afterEach(async () => {
  await Promise.all(created.splice(0).map(async (dir) => await rm(dir, { recursive: true, force: true })))
})

async function tempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'speech-engine-'))
  created.push(dir)
  return dir
}

describe('file locks', () => {
  it('lets only one holder in and releases by owner token', async () => {
    const dir = await tempDir()
    const path = join(dir, 'a.lock')
    const first = await acquireFileLock(path, { purpose: 'test' })
    expect((await readLockFile(path)).owner?.purpose).toBe('test')
    await expect(acquireFileLock(path)).rejects.toBeInstanceOf(LockHeldError)
    await first.release()
    const second = await acquireFileLock(path)
    await second.release()
    expect((await readLockFile(path)).missing).toBe(true)
  })

  it('waits for a live owner and obtains the lock after release', async () => {
    const dir = await tempDir()
    const path = join(dir, 'a.lock')
    const first = await acquireFileLock(path)
    let waited = 0
    const second = acquireFileLock(path, {
      waitMs: 2_000,
      pollMs: 5,
      onWait: () => { waited += 1 },
    })
    await new Promise((resolve) => setTimeout(resolve, 30))
    expect(waited).toBeGreaterThan(0)
    await first.release()
    const lock = await second
    await lock.release()
  })

  it('aborts a wait without taking the lock', async () => {
    const dir = await tempDir()
    const path = join(dir, 'a.lock')
    const first = await acquireFileLock(path)
    const abort = new AbortController()
    const waiting = acquireFileLock(path, { waitMs: 60_000, pollMs: 5, signal: abort.signal })
    setTimeout(() => abort.abort(new Error('stop')), 20)
    await expect(waiting).rejects.toThrow(/stop/u)
    await first.release()
  })

  it('clears a stale lock automatically for plain locks', async () => {
    const dir = await tempDir()
    const path = join(dir, 'stale.lock')
    await writeFile(path, JSON.stringify({ pid: 2_147_483_600, host: 'host', startedAt: 1, token: 'old' }))
    const lock = await acquireFileLock(path)
    await lock.release()
  })

  it('refuses to take over a stale lock when the caller wants it reported', async () => {
    const dir = await tempDir()
    const path = join(dir, 'stale.lock')
    await writeFile(path, JSON.stringify({ pid: 2_147_483_600, host: 'host', startedAt: 1, token: 'old' }))
    const error = await acquireFileLock(path, { stale: 'error' }).catch((reason: unknown) => reason)
    expect(error).toBeInstanceOf(LockHeldError)
    expect((error as LockHeldError).stale).toBe(true)
    expect((await readLockFile(path)).owner?.token).toBe('old')
  })

  it('clears an incomplete lock file after the writer grace even with waitMs 0', async () => {
    const dir = await tempDir()
    const path = join(dir, 'broken.lock')
    await writeFile(path, '')
    const lock = await acquireFileLock(path, { waitMs: 0 })
    expect(lock.owner.pid).toBe(process.pid)
    await lock.release()
  })
})

describe('preparation locks', () => {
  it('reports a live preparer while waiting and then acquires the lock', async () => {
    const dir = await tempDir()
    const first = await acquirePrepareLock(dir, 'provider-a', { purpose: 'prepare provider-a' })
    let sawWaiting = false
    const waiting = acquirePrepareLock(dir, 'provider-a', {
      pollMs: 5,
      onWaiting: (owner) => {
        sawWaiting = owner?.purpose === 'prepare provider-a'
      },
    })
    await new Promise((resolve) => setTimeout(resolve, 30))
    expect(sawWaiting).toBe(true)
    await first.release()
    const second = await waiting
    await second.release()
  })

  it('lists stale preparation locks and clears only on explicit request', async () => {
    const dir = await tempDir()
    await mkdir(join(dir, 'locks'), { recursive: true })
    const path = prepareLockPath(dir, 'runtime-llama')
    await writeFile(path, JSON.stringify({ pid: 2_147_483_600, host: 'other-host', startedAt: 1, token: 'dead', purpose: 'compile' }))
    const views = await listPrepareLocks(dir)
    expect(views).toHaveLength(1)
    expect(views[0]?.stale).toBe(true)
    expect(views[0]?.purpose).toBe('compile')
    expect(await clearPrepareLock(dir, 'runtime-llama')).toBe(true)
    expect(await listPrepareLocks(dir)).toEqual([])
    expect(await clearPrepareLock(dir, 'runtime-llama')).toBe(false)
  })

  it('rejects lock names that could escape the lock directory', () => {
    expect(() => prepareLockPath('/data', '../escape')).toThrow(/invalid preparation lock name/u)
    expect(() => prepareLockPath('/data', 'a/b')).toThrow(/invalid preparation lock name/u)
  })

  it('reports an incomplete preparation lock as stale after the grace', async () => {
    const dir = await tempDir()
    await mkdir(join(dir, 'locks'), { recursive: true })
    await writeFile(prepareLockPath(dir, 'broken'), '')
    expect((await listPrepareLocks(dir))[0]?.stale).toBe(true)
    const error = await acquirePrepareLock(dir, 'broken').catch((reason: unknown) => reason)
    expect(error).toBeInstanceOf(LockHeldError)
    expect((error as LockHeldError).stale).toBe(true)
  })
})

describe('GPU memory ledger', () => {
  it('reserves, rejects an overcommit, and releases', async () => {
    const dir = await tempDir()
    const first = await reserveVram(dir, { providerId: 'model-a', bytes: 6_000_000_000, capacityBytes: 10_000_000_000 })
    expect(await readVramReservations(dir)).toHaveLength(1)
    const second = await reserveVram(dir, { providerId: 'model-b', bytes: 5_000_000_000, capacityBytes: 10_000_000_000 })
      .catch((reason: unknown) => reason)
    expect(second).toBeInstanceOf(InsufficientVramError)
    expect((second as InsufficientVramError).code).toBe('insufficient-vram')
    expect((second as InsufficientVramError).holders.map((entry) => entry.providerId)).toEqual(['model-a'])
    await first.release()
    expect(await readVramReservations(dir)).toEqual([])
  })

  it('replaces the same provider/pid entry instead of double-counting it', async () => {
    const dir = await tempDir()
    const first = await reserveVram(dir, { providerId: 'model-a', bytes: 6_000_000_000, capacityBytes: 10_000_000_000 })
    const second = await reserveVram(dir, { providerId: 'model-a', bytes: 6_000_000_000, capacityBytes: 10_000_000_000 })
    expect(await readVramReservations(dir)).toHaveLength(1)
    await first.release()
    // The first release removed its own entry; the replacement entry is still the second's.
    await second.release()
    expect(await readVramReservations(dir)).toEqual([])
  })

  it('keeps the replacement reservation when the previous handle is released', async () => {
    const dir = await tempDir()
    const first = await reserveVram(dir, { providerId: 'model-a', bytes: 6_000_000_000, capacityBytes: 10_000_000_000 })
    const second = await reserveVram(dir, { providerId: 'model-a', bytes: 6_000_000_000, capacityBytes: 10_000_000_000 })
    await first.release()
    expect((await vramReservationOf(dir, 'model-a'))?.id).toBe(second.entry.id)
    await second.release()
    expect(await vramReservationOf(dir, 'model-a')).toBeUndefined()
  })

  it('ignores and prunes entries owned by dead processes', async () => {
    const dir = await tempDir()
    const first = await reserveVram(dir, { providerId: 'model-a', bytes: 9_000_000_000, capacityBytes: 10_000_000_000, pid: 2_147_483_600 })
    expect(await readVramReservations(dir)).toEqual([])
    const second = await reserveVram(dir, { providerId: 'model-b', bytes: 5_000_000_000, capacityBytes: 10_000_000_000 })
    await second.release()
    expect(await readVramReservations(dir)).toEqual([])
    void first
  })

  it('pre-checks against holders of other providers', async () => {
    const dir = await tempDir()
    const reservation = await reserveVram(dir, { providerId: 'model-a', bytes: 6_000_000_000, capacityBytes: 10_000_000_000 })
    expect((await precheckVram(dir, 'model-b', 5_000_000_000, 10_000_000_000)).fits).toBe(false)
    expect((await precheckVram(dir, 'model-b', 4_000_000_000, 10_000_000_000)).fits).toBe(true)
    await releaseVram(dir, 'model-a')
    expect(await readFile(join(dir, 'gpu', 'vram-ledger.json'), 'utf8')).toContain('"entries": []')
    void reservation
  })
})

describe('selection holds and switching', () => {
  it('releases the old provider hold on switch and unloads it only when nobody holds it', async () => {
    const dir = await tempDir()
    const unloaded: string[] = []
    await switchSelection({ dataRoot: dir, clientId: 'plugin-1', role: 'plugin', providerId: 'cpu-a' })
    await switchSelection({ dataRoot: dir, clientId: 'ime-1', role: 'ime', providerId: 'cpu-a' })
    await switchSelection({
      dataRoot: dir,
      clientId: 'plugin-1',
      role: 'plugin',
      providerId: 'cpu-b',
      unload: async (providerId) => { unloaded.push(providerId) },
    })
    expect(unloaded).toEqual([])
    expect((await selectionHolders(dir, 'cpu-a')).map((entry) => entry.clientId)).toEqual(['ime-1'])
    await switchSelection({
      dataRoot: dir,
      clientId: 'ime-1',
      role: 'ime',
      providerId: 'cpu-b',
      unload: async (providerId) => { unloaded.push(providerId) },
    })
    expect(unloaded).toEqual(['cpu-a'])
    expect((await readSelections(dir)).filter((entry) => entry.providerId === 'cpu-a')).toEqual([])
  })

  it('keeps the new selection and reports an unavailable state when VRAM pre-check fails', async () => {
    const dir = await tempDir()
    const reservation = await reserveVram(dir, { providerId: 'held-model', bytes: 6_000_000_000, capacityBytes: 10_000_000_000 })
    await switchSelection({ dataRoot: dir, clientId: 'ime-1', role: 'ime', providerId: 'held-model' })
    const result = await switchSelection({
      dataRoot: dir,
      clientId: 'ime-1',
      role: 'ime',
      providerId: 'new-model',
      gpu: { requiredBytes: 5_000_000_000, capacityBytes: 10_000_000_000 },
    })
    expect(result.ok).toBe(false)
    if (!result.ok) {
      expect(result.code).toBe('insufficient-vram')
      expect(result.error).toContain('new-model')
      expect(result.error).toContain('held-model')
    }
    expect((await selectionHolders(dir, 'new-model')).map((entry) => entry.clientId)).toEqual(['ime-1'])
    const next = await switchSelection({ dataRoot: dir, clientId: 'ime-1', role: 'ime', providerId: 'cpu-c' })
    expect(next.ok).toBe(true)
    await reservation.release()
  })

  it('releases a client hold and unloads a provider nobody else holds', async () => {
    const dir = await tempDir()
    const unloaded: string[] = []
    await switchSelection({ dataRoot: dir, clientId: 'ime-1', role: 'ime', providerId: 'cpu-a' })
    await releaseClientSelection(dir, 'ime-1', async (providerId) => { unloaded.push(providerId) })
    expect(unloaded).toEqual(['cpu-a'])
    expect(await readSelections(dir)).toEqual([])
  })
})
