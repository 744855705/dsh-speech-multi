/**
 * The floating microphone button talks to the Node IME helper through the
 * `toggle-dictation` control message. This exercises the server side: idle or
 * recording calls ImeSession.toggleLocalDictation (which is independent of the
 * hotkey's hold/toggle setting); a pending preview is confirmed instead.
 */
import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { connect, type Socket } from 'node:net'
import { ImeServer } from '../ime/helper/server.ts'
import type { ImeSession } from '../ime/helper/session.ts'

const waitFor = async (predicate: () => boolean, timeoutMs = 3000): Promise<void> => {
  const deadline = Date.now() + timeoutMs
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error('timed out waiting for the toggle message')
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
}

const socketPathFor = (dir: string, label: string): string => process.platform === 'win32'
  ? `\\\\.\\pipe\\dsh-speech-ime-${label}-test-${process.pid}-${Date.now()}`
  : join(dir, `${label}.sock`)

describe('floating mic toggle-dictation message', () => {
  const cleanups: (() => Promise<void>)[] = []
  afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup() })

  it('starts/stops local dictation and confirms a pending preview', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'speech-floating-mic-'))
    cleanups.push(async () => { await rm(dir, { recursive: true, force: true }) })
    let state: 'idle' | 'recording' | 'preview' = 'idle'
    let toggles = 0
    let confirms = 0
    const session = {
      currentSettings: { hotkey: 'Ctrl+Alt+Space', triggerMode: 'hold', autoCommit: true, language: 'auto', floatingMicSize: 30 },
      provider: { id: 'test-provider' },
      providerOptions: [],
      get currentState() { return state },
      unavailableError: undefined,
      root: dir,
      prepare: async () => undefined,
      reloadSettings: async () => undefined,
      toggleLocalDictation: async () => { toggles += 1 },
      confirm: async () => { confirms += 1 },
    } as unknown as ImeSession
    const socketPath = socketPathFor(dir, 'float')
    const server = new ImeServer({
      session,
      socketPath,
      onTrigger: () => undefined,
      environment: { ...process.env, TEMP: dir, TMP: dir },
    })
    await server.listen()
    cleanups.push(async () => { await server.close() })
    const socket: Socket = connect(socketPath)
    cleanups.push(async () => { socket.destroy() })
    await new Promise<void>((resolve, reject) => {
      socket.once('connect', () => resolve())
      socket.once('error', reject)
    })

    socket.write('{"type":"toggle-dictation"}\n')
    await waitFor(() => toggles === 1)
    expect(state).toBe('idle')

    state = 'recording'
    socket.write('{"type":"toggle-dictation"}\n')
    await waitFor(() => toggles === 2)

    state = 'preview'
    socket.write('{"type":"toggle-dictation"}\n')
    await waitFor(() => confirms === 1)
    expect(toggles).toBe(2)
  })
  it('does not broadcast session events to a writer-only control connection', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'speech-floating-writer-'))
    cleanups.push(async () => { await rm(dir, { recursive: true, force: true }) })
    const session = {
      currentSettings: { hotkey: 'Ctrl+Alt+Space', triggerMode: 'hold', autoCommit: true, language: 'auto', floatingMicSize: 30 },
      provider: { id: 'test-provider' },
      providerOptions: [],
      currentState: 'idle',
      root: dir,
    } as unknown as ImeSession
    const socketPath = socketPathFor(dir, 'writer')
    const server = new ImeServer({ session, socketPath, onTrigger: () => undefined, environment: { ...process.env, TEMP: dir, TMP: dir } })
    await server.listen()
    cleanups.push(async () => { await server.close() })
    const open = async (): Promise<Socket> => {
      const socket: Socket = connect(socketPath)
      cleanups.push(async () => { socket.destroy() })
      socket.setEncoding('utf8')
      await new Promise<void>((resolve, reject) => { socket.once('connect', () => resolve()); socket.once('error', reject) })
      return socket
    }
    const control = await open()
    const writer = await open()
    let controlText = ''
    let writerText = ''
    control.on('data', (chunk: string) => { controlText += chunk })
    writer.on('data', (chunk: string) => { writerText += chunk })
    writer.write('{"type":"writer"}\n')
    await new Promise((resolve) => setTimeout(resolve, 50))
    server.broadcast({ type: 'state', state: 'idle' } as never)
    await waitFor(() => controlText.includes('"type":"state"'))
    await new Promise((resolve) => setTimeout(resolve, 80))
    expect(writerText).toBe('')
  })
})
