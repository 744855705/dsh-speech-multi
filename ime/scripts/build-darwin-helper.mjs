#!/usr/bin/env node
/**
 * Compile the macOS remote helper (Swift/CoreBluetooth/IOHID).
 *
 * Kept as a separate optional build: a machine without Xcode still typechecks
 * the TypeScript platform layer, and the macOS platform reports the helper as
 * missing instead of pretending the remote is disconnected.
 */
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, statSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const scriptDirectory = dirname(fileURLToPath(import.meta.url))
const repoRoot = join(scriptDirectory, '..', '..')
const source = join(repoRoot, 'ime', 'remote', 'host', 'platform', 'darwin', 'helper', 'main.swift')
const outputDirectory = join(repoRoot, 'build', 'darwin')
const output = join(outputDirectory, 'g9n9n-helper')
const args = process.argv.slice(2)
let arch = 'host'
for (let index = 0; index < args.length; index += 1) {
  if (args[index] === '--universal') arch = 'universal'
  else if (args[index] === '--arch' && args[index + 1] !== undefined) {
    arch = args[index + 1]
    index += 1
  }
}
if (!['host', 'x64', 'arm64', 'universal'].includes(arch)) {
  console.error('build-darwin-helper: architecture must be x64, arm64 or universal')
  process.exit(1)
}

if (process.platform !== 'darwin') {
  console.log('build-darwin-helper: not macOS; the helper is only built there')
  process.exit(0)
}
if (!existsSync(source)) {
  console.error(`build-darwin-helper: ${source} is missing`)
  process.exit(1)
}
mkdirSync(outputDirectory, { recursive: true })
const common = ['-O']
if (arch === 'universal') {
  common.push('-arch', 'x86_64', '-arch', 'arm64')
} else if (arch === 'x64') {
  common.push('-target', 'x86_64-apple-macos11.0')
} else if (arch === 'arm64') {
  common.push('-target', 'arm64-apple-macos11.0')
} else if (process.platform === 'darwin') {
  common.push('-target', `${process.arch === 'arm64' ? 'arm64' : 'x86_64'}-apple-macos11.0`)
}
try {
  execFileSync('xcrun', ['swiftc', ...common, '-o', output, source], {
    stdio: 'inherit',
    env: { ...process.env, MACOSX_DEPLOYMENT_TARGET: process.env.MACOSX_DEPLOYMENT_TARGET ?? '11.0' },
  })
  console.log(`build-darwin-helper: ok (${statSync(output).size} bytes -> build/darwin/g9n9n-helper)`)
} catch {
  console.error('build-darwin-helper: swiftc failed; install the Xcode command line tools (xcode-select --install)')
  process.exit(1)
}
