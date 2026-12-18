/**
 * Windows hotkey spec and the TSF focus-owner routing on the IME control server.
 *
 * When the TSF text service owns the focused context only that socket receives the
 * text-bearing event with tsfOwner:true; the tray gets owner:'tsf' so it skips
 * SendInput. Without a TSF owner every event is a plain broadcast.
 */
import { afterEach, describe, expect, it } from 'vitest'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { connect, type Socket } from 'node:net'
import { ImeServer } from '../ime/helper/server.ts'
import { windowsHotkeySpec } from '../ime/helper/hotkey-spec.ts'
import type { ImeSession } from '../ime/helper/session.ts'

describe('Windows hotkey spec', () => {
  it('maps the default chord to the low-level hook fields', () => {
    expect(windowsHotkeySpec('Ctrl+Alt+Space')).toEqual({ vk: 0x20, ctrl: true, alt: true, shift: false, meta: false })
  })
  it('honours a changed hotkey and rejects an unknown chord', () => {
    expect(windowsHotkeySpec('Ctrl+Shift+K')?.vk).toBe(0x4b)
    expect(windowsHotkeySpec('Ctrl+Shift+K')?.shift).toBe(true)
    expect(windowsHotkeySpec('NotAKey')).toBeNull()
  })
})

interface Recorded { messages: Record<string, unknown>[]; buffer: string }

const waitFor = async (predicate: () => boolean, timeoutMs = 3000): Promise<void> => {
  const deadline = Date.now() + timeoutMs
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error('timed out waiting for the control message')
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
}

async function dial(socketPath: string, sink: Recorded): Promise<Socket> {
  const socket = connect(socketPath)
  socket.setEncoding('utf8')
  socket.on('data', (chunk: string) => {
    sink.buffer += chunk
    for (;;) {
      const newline = sink.buffer.indexOf('\n')
      if (newline < 0) break
      const line = sink.buffer.slice(0, newline)
      sink.buffer = sink.buffer.slice(newline + 1)
      if (line.length > 0) sink.messages.push(JSON.parse(line) as Record<string, unknown>)
    }
  })
  await new Promise<void>((resolve, reject) => {
    socket.once('connect', () => resolve())
    socket.once('error', reject)
  })
  return socket
}

describe.runIf(process.platform === 'win32')('ImeServer TSF ownership', () => {
  const cleanups: (() => Promise<void>)[] = []
  afterEach(async () => { for (const cleanup of cleanups.splice(0)) await cleanup() })

  it('routes commits to the focused TSF socket and tells the tray to skip SendInput', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'speech-server-owner-'))
    cleanups.push(async () => { await rm(dir, { recursive: true, force: true }) })
    const session = {
      currentSettings: { hotkey: 'Ctrl+Alt+Space', triggerMode: 'hold', autoCommit: true, language: 'auto', floatingMicSize: 30 },
      provider: { id: 'test-provider' },
      providerOptions: [],
      currentState: 'idle',
      unavailableError: undefined,
      root: dir,
      prepare: async () => undefined,
      reloadSettings: async () => undefined,
    } as unknown as ImeSession
    const socketPath = process.platform === 'win32'
      ? `\\\\.\\pipe\\dsh-speech-ime-test-${process.pid}-${Date.now()}`
      : join(dir, 'control.sock')
    const server = new ImeServer({
      session,
      socketPath,
      onTrigger: () => undefined,
      environment: { ...process.env, TEMP: dir, TMP: dir },
    })
    await server.listen()
    cleanups.push(async () => { await server.close() })

    const tray: Recorded = { messages: [], buffer: '' }
    const tsf: Recorded = { messages: [], buffer: '' }
    const traySocket = await dial(socketPath, tray)
    const tsfSocket = await dial(socketPath, tsf)
    cleanups.push(async () => { traySocket.destroy(); tsfSocket.destroy() })

    traySocket.write('{"type":"hello"}\n')
    await waitFor(() => tray.messages.some((message) => message.type === 'hello'))
    const hello = tray.messages.find((message) => message.type === 'hello') as { settings: Record<string, unknown> }
    expect(hello.settings.hotkeySpec).toEqual({ vk: 32, ctrl: true, alt: true, shift: false, meta: false })
    expect(hello.settings.floatingMicSize).toBe(30)

    // No TSF owner yet: the event is a plain broadcast.
    server.broadcast({ type: 'commit', text: 'before' })
    await waitFor(() => tray.messages.some((message) => message.text === 'before'))
    const before = tray.messages.find((message) => message.text === 'before')!
    expect(before.owner).toBeUndefined()
    expect(before.tsfOwner).toBeUndefined()

    tsfSocket.write('{"type":"tsf-focus","focused":true}\n')
    await new Promise((resolve) => setTimeout(resolve, 30))
    server.broadcast({ type: 'commit', text: 'claimed' })
    await waitFor(() => tray.messages.some((message) => message.text === 'claimed'))
    await waitFor(() => tsf.messages.some((message) => message.text === 'claimed'))
    const trayClaim = tray.messages.find((message) => message.text === 'claimed')!
    const tsfClaim = tsf.messages.find((message) => message.text === 'claimed')!
    expect(trayClaim.owner).toBe('tsf')
    expect(trayClaim.tsfOwner).toBeUndefined()
    expect(tsfClaim.tsfOwner).toBe(true)
    expect(tsfClaim.owner).toBeUndefined()

    tsfSocket.write('{"type":"tsf-focus","focused":false}\n')
    await new Promise((resolve) => setTimeout(resolve, 30))
    server.broadcast({ type: 'commit', text: 'released' })
    await waitFor(() => tray.messages.some((message) => message.text === 'released'))
    await waitFor(() => tsf.messages.some((message) => message.text === 'released'))
    const releasedForTray = tray.messages.find((message) => message.text === 'released')!
    expect(releasedForTray.owner).toBeUndefined()
    expect(releasedForTray.tsfOwner).toBeUndefined()
  })
})
