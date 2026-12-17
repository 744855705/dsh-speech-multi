#!/usr/bin/env node
/**
 * Normalize permissions of a staged IME payload.
 *
 * Files written by editors or tools can carry 0600; copied into a package with
 * their source modes, installed files under /usr/share become unreadable by the
 * desktop user (fcitx5 would then not see its input-method configuration and
 * the settings page could not be served). Directories stay 0755, executable
 * files keep an executable mode, and everything else becomes world-readable.
 */
import { chmod, readdir, stat } from 'node:fs/promises'
import { join } from 'node:path'

/**
 * Walk one staged tree and fix its modes.
 * @param directory - staged payload directory.
 * @param platform - build platform; Windows uses ACLs rather than POSIX modes.
 */
export async function normalizeTreeModes(directory, platform = process.platform) {
  if (platform === 'win32') return
  await chmod(directory, 0o755)
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name)
    if (entry.isDirectory()) {
      await chmod(path, 0o755)
      await normalizeTreeModes(path, platform)
    } else if (entry.isFile()) {
      const mode = (await stat(path)).mode
      await chmod(path, (mode & 0o111) !== 0 ? 0o755 : 0o644)
    }
  }
}
