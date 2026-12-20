import { describe, expect, it } from 'vitest'
import { ImeSession } from '../ime/helper/session.ts'

type TriggerAction = 'press' | 'release' | 'cancel' | 'confirm'

interface SessionHarness {
  state: string
  settings: { triggerMode: 'hold' | 'toggle' }
  stopped: boolean
  startUtterance: () => Promise<void>
  finishUtterance: () => Promise<void>
  handleTrigger: (event: { source: string; action: TriggerAction }) => Promise<void>
}

function deferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve!: () => void
  const promise = new Promise<void>((done) => { resolve = done })
  return { promise, resolve }
}

function harness(mode: 'hold' | 'toggle'): {
  session: SessionHarness
  finished: () => number
} {
  const session = new ImeSession({ environment: {}, onEvent: () => undefined }) as unknown as SessionHarness
  session.stopped = false
  session.state = 'idle'
  session.settings = { triggerMode: mode }
  let finishCount = 0
  session.finishUtterance = async () => {
    finishCount += 1
    session.state = 'idle'
  }
  return { session, finished: () => finishCount }
}

describe('IME trigger release handling', () => {
  it('queues a release that arrives while the utterance is still starting', async () => {
    const { session, finished } = harness('hold')
    const gate = deferred()
    session.startUtterance = async () => {
      await gate.promise
      session.state = 'recording'
    }
    const press = session.handleTrigger({ source: 'keyboard', action: 'press' })
    await session.handleTrigger({ source: 'keyboard', action: 'release' })
    expect(finished()).toBe(0)
    gate.resolve()
    await press
    expect(finished()).toBe(1)
    expect(session.state).toBe('idle')
  })

  it('finishes a normal hold-mode recording on release', async () => {
    const { session, finished } = harness('hold')
    session.startUtterance = async () => {
      session.state = 'recording'
    }
    await session.handleTrigger({ source: 'keyboard', action: 'press' })
    expect(session.state).toBe('recording')
    await session.handleTrigger({ source: 'keyboard', action: 'release' })
    expect(finished()).toBe(1)
    expect(session.state).toBe('idle')
  })

  it('ignores release in toggle mode and when a start never reached recording', async () => {
    const toggle = harness('toggle')
    toggle.session.startUtterance = async () => {
      toggle.session.state = 'recording'
    }
    await toggle.session.handleTrigger({ source: 'keyboard', action: 'press' })
    await toggle.session.handleTrigger({ source: 'keyboard', action: 'release' })
    expect(toggle.finished()).toBe(0)
    expect(toggle.session.state).toBe('recording')

    const failed = harness('hold')
    failed.session.startUtterance = async () => undefined
    const press = failed.session.handleTrigger({ source: 'keyboard', action: 'press' })
    await failed.session.handleTrigger({ source: 'keyboard', action: 'release' })
    await press
    expect(failed.finished()).toBe(0)
    expect(failed.session.state).toBe('idle')
  })
})
