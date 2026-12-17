/**
 * Small JSON state files shared between processes.
 *
 * Every writer goes through a temporary sibling and an atomic rename, so a crash can never leave
 * a half-written JSON document for the next reader to parse as a different state.
 */
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises'
import { dirname } from 'node:path'
import { randomBytes } from 'node:crypto'

/**
 * Read a JSON state file, treating absence and damage as an empty record.
 * @param path - absolute path.
 * @returns the parsed value, or undefined when missing or unreadable.
 */
export async function readJsonState<T>(path: string): Promise<T | undefined> {
  try {
    return JSON.parse(await readFile(path, 'utf8')) as T
  } catch {
    return undefined
  }
}

/**
 * Write a JSON state file atomically.
 * @param path - absolute path.
 * @param value - JSON-serializable value.
 */
export async function writeJsonState(path: string, value: unknown): Promise<void> {
  await mkdir(dirname(path), { recursive: true })
  const temporary = `${path}.${process.pid}.${randomBytes(6).toString('hex')}.tmp`
  try {
    await writeFile(temporary, `${JSON.stringify(value, null, 2)}\n`, { encoding: 'utf8', mode: 0o600 })
    await rename(temporary, path)
  } catch (error) {
    await rm(temporary, { force: true }).catch(() => undefined)
    throw error
  }
}
