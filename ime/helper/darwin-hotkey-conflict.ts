/**
 * macOS system shortcut conflicts for the IME voice hotkey.
 *
 * macOS handles its symbolic shortcuts (System Settings → Keyboard →
 * Keyboard Shortcuts, stored in `com.apple.symbolichotkeys`) before an event
 * tap or an active InputMethodKit controller sees the key. The app cannot
 * override them, so it detects a matching enabled shortcut and guides the user
 * to disable it instead of silently failing.
 */
import { execFileSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { darwinHotkeySpec } from './hotkey-spec.ts'

/** One enabled keyboard symbolic shortcut from macOS. */
export interface DarwinSystemHotkey {
  readonly id: number
  readonly name: string
  readonly keyCode: number
  readonly shift: boolean
  readonly ctrl: boolean
  readonly alt: boolean
  readonly meta: boolean
}

/** A configured IME hotkey that macOS consumes before the IME can see it. */
export interface DarwinHotkeyConflict {
  readonly id: number
  readonly name: string
  readonly chord: string
}

const SHIFT = 0x0002_0000
const CTRL = 0x0004_0000
const ALT = 0x0008_0000
const META = 0x0010_0000
const MODIFIER_MASK = SHIFT | CTRL | ALT | META

/** Human-readable names for the symbolic shortcuts relevant to dictation. */
export function symbolicHotkeyName(id: number): string {
  switch (id) {
    case 60:
      return '选择上一个输入源'
    case 61:
      return '在输入菜单中切换到下一个输入源'
    case 64:
    case 65:
      return '显示聚焦搜索'
    default:
      return `系统快捷键 #${id}`
  }
}

/**
 * Extract the enabled symbolic keyboard shortcuts from the parsed
 * `com.apple.symbolichotkeys` plist.
 */
export function parseDarwinSymbolicHotkeys(value: unknown): DarwinSystemHotkey[] {
  if (typeof value !== 'object' || value === null) return []
  const root = value as Record<string, unknown>
  const rawEntries = typeof root.AppleSymbolicHotKeys === 'object' && root.AppleSymbolicHotKeys !== null
    ? root.AppleSymbolicHotKeys
    : root
  if (typeof rawEntries !== 'object' || rawEntries === null || Array.isArray(rawEntries)) return []
  const entries: DarwinSystemHotkey[] = []
  for (const [rawID, rawEntry] of Object.entries(rawEntries as Record<string, unknown>)) {
    const id = Number(rawID)
    if (!Number.isInteger(id) || typeof rawEntry !== 'object' || rawEntry === null) continue
    const entry = rawEntry as Record<string, unknown>
    if (entry.enabled !== true && entry.enabled !== 1) continue
    const value = entry.value
    if (typeof value !== 'object' || value === null) continue
    const parameters = (value as Record<string, unknown>).parameters
    if (!Array.isArray(parameters) || parameters.length < 3) continue
    const keyCode = Number(parameters[1])
    const flags = Number(parameters[2])
    if (!Number.isInteger(keyCode) || !Number.isFinite(flags)) continue
    entries.push({
      id,
      name: symbolicHotkeyName(id),
      keyCode,
      shift: (flags & SHIFT) !== 0,
      ctrl: (flags & CTRL) !== 0,
      alt: (flags & ALT) !== 0,
      meta: (flags & META) !== 0,
    })
  }
  return entries
}

/**
 * Read the current user's symbolic shortcuts. Returns null when the plist is
 * unavailable or unreadable; callers treat that as "no conflict information".
 */
export function readDarwinSymbolicHotkeys(environment: NodeJS.ProcessEnv = process.env): unknown {
  if (process.platform !== 'darwin') return null
  const home = environment.HOME?.trim() || homedir()
  const file = join(home, 'Library/Preferences/com.apple.symbolichotkeys.plist')
  if (!existsSync(file)) return null
  try {
    const output = execFileSync('plutil', ['-convert', 'json', '-o', '-', file], {
      encoding: 'utf8',
      timeout: 2_000,
      stdio: ['ignore', 'pipe', 'ignore'],
    })
    return JSON.parse(output) as unknown
  } catch {
    return null
  }
}

/** Return the enabled system shortcut that consumes the configured chord, if any. */
export function darwinSystemHotkeyConflict(hotkey: string, symbolic: unknown): DarwinHotkeyConflict | null {
  const spec = darwinHotkeySpec(hotkey)
  if (spec === null) return null
  const wantedFlags = (spec.shift ? SHIFT : 0) | (spec.ctrl ? CTRL : 0) | (spec.alt ? ALT : 0) | (spec.meta ? META : 0)
  for (const entry of parseDarwinSymbolicHotkeys(symbolic)) {
    if (entry.keyCode !== spec.keyCode) continue
    const flags = (entry.shift ? SHIFT : 0) | (entry.ctrl ? CTRL : 0) | (entry.alt ? ALT : 0) | (entry.meta ? META : 0)
    if ((flags & MODIFIER_MASK) !== wantedFlags) continue
    return { id: entry.id, name: entry.name, chord: hotkey.trim() }
  }
  return null
}
