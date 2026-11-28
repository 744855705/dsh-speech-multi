/**
 * The last preparation failure, kept where a later report can find it.
 *
 * A failure is published to the settings page and warned to the log, and both are gone by the time
 * anyone investigates: the panel closes, the terminal scrolls. Writing the reason beside the models
 * turns "it did nothing" into "it failed here, at this time".
 */
import { mkdir, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'

/** One recorded failure. */
export interface RecordedFailure {
  /** When it happened, in ISO 8601. */
  readonly at: string
  /** Provider that failed. */
  readonly providerId: string
  /** Message as the user saw it. */
  readonly message: string
}

/**
 * Path of the failure record for one data root.
 * @param dataRoot - plugin data directory.
 * @returns the absolute path.
 */
export function failurePath(dataRoot: string): string {
  return join(dataRoot, 'gpu', 'last-error.json')
}

/**
 * Record why a preparation failed.
 *
 * Best effort: a failure to write this must never replace the failure being reported.
 * @param dataRoot - plugin data directory.
 * @param providerId - provider that failed.
 * @param message - message shown to the user.
 */
export async function recordFailure(dataRoot: string, providerId: string, message: string): Promise<void> {
  const record: RecordedFailure = { at: new Date().toISOString(), providerId, message }
  const target = failurePath(dataRoot)
  try {
    await mkdir(dirname(target), { recursive: true })
    await writeFile(target, `${JSON.stringify(record, null, 2)}\n`, 'utf8')
  } catch {
    // Diagnostics are secondary to the failure itself.
  }
}
