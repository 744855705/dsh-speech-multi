/**
 * A one-shot end signal.
 *
 * Every transport has to answer one question — has this stream finished? — and
 * four of them used to build the answer by hand: a `let fire` assigned inside a
 * Promise constructor, then called from several paths. The pattern is small but
 * it was repeated often enough that one copy quietly stopped firing on close.
 *
 * One implementation, one place to get it right.
 */

/** A signal a caller can await, and the owner can fire exactly once. */
export interface EndSignal {
  /** Resolves the first time {@link end} is called, and never rejects. */
  readonly ended: Promise<void>
  /** Mark the stream finished. Safe to call more than once. */
  end(): void
}

/**
 * Build an end signal.
 * @returns the signal.
 */
export function createEndSignal(): EndSignal {
  let fire: () => void = () => {}
  const ended = new Promise<void>(resolve => {
    fire = resolve
  })
  let done = false
  return {
    ended,
    end(): void {
      if (done) return
      done = true
      fire()
    },
  }
}
