/**
 * Which GPU model is resident, and for how long.
 *
 * Only one model may hold device memory at a time. A card that kept every prepared model loaded
 * would reserve several gigabytes for models nobody is using, and the user asked for the opposite:
 * switching models unloads the old weights at once, and switching to a CPU model stops the GPU
 * runtime entirely.
 *
 * Residency is therefore decided by use rather than by the settings page: whichever provider is
 * asked to transcribe is the one that stays, and the others are stopped before the new one starts.
 */
import { updateLedgerProvider } from './ledger.ts'

/** How long a switch waits for the current request before giving up. */
export const SWITCH_WAIT_MS = 60_000

/** How long a model may sit unused before its memory is released. */
export const DEFAULT_IDLE_TIMEOUT_MS = 2 * 60 * 60 * 1000

/**
 * What the registry needs from a resident model server, whether it is llama.cpp or CrispASR.
 * Keeping this structural lets every GPU-backed provider share the same residency, switching and
 * idle-release rules.
 */
export interface ResidentModelServer {
  readonly pid: number | undefined
  readonly port: number | undefined
  readonly running: boolean
  stop(): Promise<void>
  ping(signal: AbortSignal): Promise<void>
}

/** A server the registry can stop without knowing which model it belongs to. */
export interface ResidentServer {
  readonly id: string
  readonly server: ResidentModelServer
}

/** Everything resident for one data root. */
interface Residency {
  active: ResidentServer | undefined
  /** Provider whose ledger row this process last wrote, so a stop can clear exactly that row. */
  lastId: string | undefined
  idle: ReturnType<typeof setTimeout> | undefined
  /** Requests currently being served; the model may not be stopped underneath them. */
  busy: number
  /** Idle period in force, so a deferred release can re-arm with the same value. */
  timeoutMs: number
  /** Timer that keeps the resident model warm, when the platform needs one. */
  keepAlive: KeepAlive | undefined
}

/** A running keepalive loop. */
interface KeepAlive {
  readonly timer: ReturnType<typeof setInterval>
  /** Consecutive failures; the loop gives up after a second one. */
  failures: number
  /** Set while a ping is unanswered, so a slow server does not collect a queue of them. */
  pending: boolean
}

const ROOTS = new Map<string, Residency>()

/**
 * Write down what is running, so a crash cannot hide it.
 *
 * Called after a server starts as well as after it stops: only the start makes the pid and port
 * known, and without that record the next activation has nothing to clean up after a killed host.
 * @param dataRoot - plugin data directory.
 */
export async function persistResidentServers(dataRoot: string): Promise<void> {
  const residency = ROOTS.get(dataRoot)
  const active = residency?.active
  const pid = active?.server.pid
  const port = active?.server.port
  const servers = active !== undefined && pid !== undefined && port !== undefined
    ? [{ pid, port, providerId: active.id }]
    : []
  const providerId = active?.id ?? residency?.lastId
  if (providerId === undefined) return
  await updateLedgerProvider(dataRoot, providerId, servers).catch(() => undefined)
}

/**
 * State for one data root.
 * @param dataRoot - plugin data directory.
 * @returns the residency record.
 */
function residencyFor(dataRoot: string): Residency {
  let existing = ROOTS.get(dataRoot)
  if (existing === undefined) {
    existing = { active: undefined, lastId: undefined, idle: undefined, busy: 0, timeoutMs: 0, keepAlive: undefined }
    ROOTS.set(dataRoot, existing)
  }
  return existing
}

/**
 * Clear the pending idle timer.
 * @param residency - record to touch.
 */
function cancelIdle(residency: Residency): void {
  if (residency.idle !== undefined) clearTimeout(residency.idle)
  residency.idle = undefined
}

/**
 * Schedule the release of the active model.
 * @param dataRoot - plugin data directory.
 * @param residency - record to arm.
 * @param timeoutMs - idle period; zero keeps the model resident until something else needs the card.
 */
function armIdle(dataRoot: string, residency: Residency, timeoutMs: number): void {
  cancelIdle(residency)
  if (timeoutMs <= 0) return
  residency.timeoutMs = timeoutMs
  residency.idle = setTimeout(() => {
    residency.idle = undefined
    // A request still in flight owns the model; releasing now would kill it mid-transcription.
    if (residency.busy > 0) {
      armIdle(dataRoot, residency, residency.timeoutMs)
      return
    }
    void releaseAll(dataRoot)
  }, timeoutMs)
}

/**
 * Stop whatever holds the card.
 * @param dataRoot - plugin data directory.
 */
export async function releaseAll(dataRoot: string): Promise<void> {
  const residency = residencyFor(dataRoot)
  cancelIdle(residency)
  const active = residency.active
  if (active !== undefined) residency.lastId = active.id
  residency.active = undefined
  disarmKeepAlive(residency)
  if (active !== undefined) {
    await active.server.stop()
    await persistResidentServers(dataRoot)
  }
}

/**
 * Start keeping the resident model warm.
 *
 * The ping is what stops the driver reclaiming the weights; it deliberately does not touch the idle
 * countdown, so a model that nobody uses is still released on schedule rather than being held
 * forever by the very mechanism meant to make it faster.
 * @param residency - record to arm.
 * @param seconds - interval; zero or less leaves it off.
 */
function armKeepAlive(residency: Residency, seconds: number): void {
  // Re-arming on every request would reset the failure count, so a server that keeps timing out
  // while it is being used would never reach the point of giving up.
  if (residency.keepAlive !== undefined) return
  if (seconds <= 0 || residency.active === undefined) return
  const loop: KeepAlive = {
    timer: setInterval(() => {
      void tickKeepAlive(residency, loop)
    }, seconds * 1000),
    failures: 0,
    pending: false,
  }
  // A background courtesy must not keep the process alive on its own.
  loop.timer.unref?.()
  residency.keepAlive = loop
}

/**
 * One keepalive tick.
 * @param residency - record being warmed.
 * @param loop - the loop that scheduled it.
 */
async function tickKeepAlive(residency: Residency, loop: KeepAlive): Promise<void> {
  const active = residency.active
  // Skip rather than queue: a real transcription owns the server, and the ping is only a courtesy.
  if (active === undefined || loop.pending || residency.busy > 0 || !active.server.running) return
  loop.pending = true
  try {
    await active.server.ping(AbortSignal.timeout(10_000))
    loop.failures = 0
  } catch {
    // A failure from a loop that has already been replaced must not cancel its successor.
    if (residency.keepAlive !== loop) return
    loop.failures += 1
    // Two consecutive failures mean the server is gone; retrying would only fill the log.
    if (loop.failures >= 2) disarmKeepAlive(residency)
  } finally {
    loop.pending = false
  }
}

/**
 * Stop the keepalive loop.
 * @param residency - record to disarm.
 */
function disarmKeepAlive(residency: Residency): void {
  const loop = residency.keepAlive
  residency.keepAlive = undefined
  if (loop !== undefined) clearInterval(loop.timer)
}

/**
 * Whether a keepalive loop is running, for tests and diagnostics.
 * @param dataRoot - plugin data directory.
 * @returns true when one is armed.
 */
export function keepAliveRunning(dataRoot: string): boolean {
  return ROOTS.get(dataRoot)?.keepAlive !== undefined
}

/**
 * Mark a CPU provider as the one in use.
 *
 * The reported order matters: a CPU model cannot share the device, so the GPU runtime is stopped
 * immediately rather than left to idle out.
 * @param dataRoot - plugin data directory.
 * @returns after the card has been released.
 */
export async function noteCpuUse(dataRoot: string): Promise<void> {
  await releaseAll(dataRoot)
}

/**
 * Make one GPU model the resident one.
 *
 * The caller supplies a factory so the registry can stop the previous model before anything new is
 * loaded: starting first would need memory for both, which is exactly the situation this avoids.
 * @param dataRoot - plugin data directory.
 * @param id - provider id of the model being used.
 * @param create - builds the server for that model.
 * @param idleTimeoutMs - how long it may stay unused.
 * @returns the resident server.
 */
export async function acquireGpu<S extends ResidentModelServer>(
  dataRoot: string,
  id: string,
  create: () => S,
  idleTimeoutMs: number,
  keepAliveSeconds = 0,
): Promise<S> {
  const residency = residencyFor(dataRoot)
  cancelIdle(residency)
  if (residency.active !== undefined && residency.active.id !== id) {
    const previous = residency.active
    // Wait for the transcription it is serving rather than cutting the process off: the previous
    // provider's request would fail, and the user would see an error from a model they did not
    // choose.
    const deadline = Date.now() + SWITCH_WAIT_MS
    while (residency.busy > 0 && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 100))
    }
    if (residency.busy > 0) {
      throw new Error(`speech-multi ${previous.id} is still transcribing; the card cannot be switched yet`)
    }
    residency.active = undefined
    disarmKeepAlive(residency)
    await previous.server.stop()
    await persistResidentServers(dataRoot)
  }
  const server = (residency.active?.server ?? create()) as S
  residency.active = { id, server }
  residency.lastId = id
  armIdle(dataRoot, residency, idleTimeoutMs)
  armKeepAlive(residency, keepAliveSeconds)
  return server
}

/** A reserved model, released when the request finishes. */
export interface ServerLease<S extends ResidentModelServer = ResidentModelServer> {
  /** The resident server to talk to. */
  readonly server: S
  /** Marks the request finished; idempotent. */
  release(): void
}

/**
 * Reserve the resident model for one request.
 *
 * While reserved, the idle reclaimer leaves the model alone and a switch waits for it: stopping a
 * server mid-transcription turns a normal sentence into an error for whoever asked.
 * @param dataRoot - plugin data directory.
 * @param id - provider id of the model being used.
 * @param create - builds the server for that model.
 * @param idleTimeoutMs - how long it may stay unused once released.
 * @returns the lease.
 */
export async function reserveGpu<S extends ResidentModelServer>(
  dataRoot: string,
  id: string,
  create: () => S,
  idleTimeoutMs: number,
  keepAliveSeconds = 0,
): Promise<ServerLease<S>> {
  const server = await acquireGpu(dataRoot, id, create, idleTimeoutMs, keepAliveSeconds)
  const residency = residencyFor(dataRoot)
  residency.busy += 1
  let released = false
  return {
    server,
    release: () => {
      if (released) return
      released = true
      residency.busy = Math.max(0, residency.busy - 1)
      if (residency.busy === 0 && residency.active !== undefined) armIdle(dataRoot, residency, idleTimeoutMs)
    },
  }
}

/**
 * Restart the idle countdown for the model in use.
 * @param dataRoot - plugin data directory.
 * @param idleTimeoutMs - how long it may stay unused.
 */
export function touchGpu(dataRoot: string, idleTimeoutMs: number): void {
  const residency = residencyFor(dataRoot)
  if (residency.active === undefined) return
  armIdle(dataRoot, residency, idleTimeoutMs)
}

/**
 * Stop everything this module started.
 * @param dataRoot - plugin data directory, or undefined for all of them.
 */
export async function shutdownGpu(dataRoot?: string | undefined): Promise<void> {
  const roots = dataRoot === undefined ? [...ROOTS.keys()] : [dataRoot]
  for (const root of roots) await releaseAll(root)
}

/**
 * Report the resident model, for tests and diagnostics.
 * @param dataRoot - plugin data directory.
 * @returns the provider id, or undefined when nothing holds the card.
 */
export function activeGpu(dataRoot: string): string | undefined {
  return ROOTS.get(dataRoot)?.active?.id
}
