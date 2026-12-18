/**
 * The Windows helper's path and its two entry points.
 *
 * The helper owns the WinRT GATT link, the BthPort ETW reader and the HID
 * enumeration; this module only decides what program runs and collects the
 * one-shot list answer. The line-protocol lifecycle is the shared one.
 */
import { execFile } from 'node:child_process'
import { existsSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { startChildTransport, type ChildTransport } from '../../core/link/child-transport.ts'
import type { HelperMessage } from '../../core/link/line-protocol.ts'

/** What one `list` answer carries, before any policy is applied. */
export interface WindowsCandidate {
  readonly address: string
  readonly path: string
  readonly name: string
  readonly usagePage: number
  readonly usage: number
  readonly inputLength: number
}

function packageRoot(): string {
  let directory = dirname(fileURLToPath(import.meta.url))
  for (let depth = 0; depth < 8; depth += 1) {
    if (existsSync(join(directory, 'package.json'))) return directory
    const parent = dirname(directory)
    if (parent === directory) break
    directory = parent
  }
  return directory
}

const HELPER_NAME = 'g9n9n-helper.exe'

function helperCandidates(): string[] {
  const root = packageRoot()
  return [
    join(root, 'native', HELPER_NAME),
    join(root, 'build', 'win32', HELPER_NAME),
    join(root, 'ime', 'windows', 'build', 'win32', HELPER_NAME),
  ]
}

/**
 * Absolute path of the compiled helper, or null when it is not present.
 *
 * The packaged IME puts the helper next to the Node app in `app/native`; a
 * source checkout reads the CMake build output. DSH_SPEECH_REMOTE_HELPER is
 * the explicit override used by the IME (the DSH remote plugin keeps its own
 * copy of this logic under its own environment names).
 */
export function windowsRemoteHelperPath(environment: NodeJS.ProcessEnv = process.env): string | null {
  const override = environment.DSH_SPEECH_REMOTE_HELPER?.trim()
  if (override !== undefined && override.length > 0) return existsSync(override) ? override : null
  return helperCandidates().find(candidate => existsSync(candidate)) ?? null
}

/** Why the Windows helper cannot run, or null when it is present. */
export function windowsRemoteHelperProblem(environment: NodeJS.ProcessEnv = process.env): string | null {
  const override = environment.DSH_SPEECH_REMOTE_HELPER?.trim()
  if (override !== undefined && override.length > 0 && !existsSync(override)) {
    return `the Windows remote helper set by DSH_SPEECH_REMOTE_HELPER was not found at ${override}`
  }
  if (windowsRemoteHelperPath(environment) === null) {
    return 'the Windows remote helper is not built; run the Windows package build or set DSH_SPEECH_REMOTE_HELPER'
  }
  return null
}

function invocation(environment: NodeJS.ProcessEnv, args: readonly string[]): { command: string; argv: string[] } {
  const helper = windowsRemoteHelperPath(environment)
  if (helper === null) throw new Error(windowsRemoteHelperProblem(environment) ?? 'the Windows remote helper is unavailable')
  const prefix = environment.DSH_SPEECH_REMOTE_HELPER_PREFIX?.trim()
  if (prefix === undefined || prefix.length === 0) return { command: helper, argv: [...args] }
  return { command: prefix, argv: [helper, ...args] }
}

/**
 * Run the one-shot `list` mode and return its raw candidate lines.
 * @returns every candidate the helper saw, without filtering by policy.
 */
export async function listWindowsCandidates(environment: NodeJS.ProcessEnv = process.env): Promise<WindowsCandidate[]> {
  const problem = windowsRemoteHelperProblem(environment)
  if (problem !== null) return []
  const run = invocation(environment, ['list'])
  const stdout = await new Promise<string>((resolve, reject) => {
    execFile(
      run.command,
      run.argv,
      { encoding: 'utf8', timeout: 15_000, maxBuffer: 4 * 1024 * 1024 },
      (error, text) => {
        if (error !== null) reject(error)
        else resolve(String(text))
      },
    )
  })
  return parseWindowsCandidateLines(stdout)
}

/**
 * Ask the helper which firmware the remote reports (the DIS firmware string).
 * @param address - the remote's Bluetooth address.
 * @returns the firmware string, or null when the device information is unreadable.
 */
export async function readWindowsFirmware(address: string, environment: NodeJS.ProcessEnv = process.env): Promise<string | null> {
  if (windowsRemoteHelperProblem(environment) !== null) return null
  const run = invocation(environment, ['firmware', address])
  const stdout = await new Promise<string>((resolve, reject) => {
    execFile(
      run.command,
      run.argv,
      { encoding: 'utf8', timeout: 15_000, maxBuffer: 1024 * 1024 },
      (error, text) => {
        if (error !== null) reject(error)
        else resolve(String(text))
      },
    )
  }).catch(() => '')
  for (const line of stdout.split(/\r?\n/u)) {
    if (line.trim() === '') continue
    try {
      const value = JSON.parse(line) as Record<string, unknown>
      if (value.event !== 'firmware') continue
      if (typeof value.value !== 'string') return null
      const firmware = value.value.trim()
      return firmware === '' ? null : firmware
    } catch {
      /* skip a malformed line */
    }
  }
  return null
}

/**
 * Read the helper's candidate lines, tolerating a malformed line the same way
 * the line protocol does: skip it rather than lose the other devices.
 * @param text - the helper's stdout.
 * @returns the candidates it named.
 */
export function parseWindowsCandidateLines(text: string): WindowsCandidate[] {
  const candidates: WindowsCandidate[] = []
  for (const line of text.split(/\r?\n/u)) {
    if (line.trim() === '') continue
    try {
      const value = JSON.parse(line) as Record<string, unknown>
      if (value.event !== 'candidate') continue
      if (
        typeof value.address !== 'string' ||
        typeof value.path !== 'string' ||
        typeof value.name !== 'string' ||
        typeof value.usagePage !== 'number' ||
        typeof value.usage !== 'number' ||
        typeof value.inputLength !== 'number'
      )
        continue
      candidates.push({
        address: value.address,
        path: value.path,
        name: value.name,
        usagePage: value.usagePage,
        usage: value.usage,
        inputLength: value.inputLength,
      })
    } catch {
      /* one bad line does not invalidate the scan */
    }
  }
  return candidates
}

/**
 * Start the long-lived helper for one transport.
 * @param mode - voice or keys.
 * @param args - the remote's address.
 * @param onMessage - every event after ready.
 * @param onEnd - called if the child goes away after becoming ready.
 */
export async function startHelper(
  mode: 'voice' | 'keys',
  args: readonly string[],
  onMessage: (message: HelperMessage) => void,
  onEnd?: () => void,
  environment: NodeJS.ProcessEnv = process.env,
): Promise<ChildTransport> {
  const problem = windowsRemoteHelperProblem(environment)
  if (problem !== null) throw new Error(problem)
  const run = invocation(environment, [mode, ...args])
  return await startChildTransport({
    command: run.command,
    args: run.argv,
    label: 'the Windows helper',
    readyTimeoutMs: 25_000,
    onMessage,
    ...(onEnd === undefined ? {} : { onEnd }),
    quitCommand: 'quit',
  })
}
