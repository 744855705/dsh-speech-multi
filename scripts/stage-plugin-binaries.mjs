#!/usr/bin/env node
/**
 * Stage the native engine binaries the plugin ships in `bin/<platform>-<arch>/`.
 *
 * Linux targets are compiled with `cargo zigbuild` against glibc 2.31 and verified with
 * `readelf --version-info` so the package runs on older distributions and Android PRoot.
 * The sherpa-onnx / ONNX Runtime shared libraries come from the `sherpa-onnx-linux-x64` package;
 * point `--lib-dir` or `DSH_SHERPA_LIB_DIR` at an unpacked copy when it is not in node_modules.
 */
import { chmodSync, copyFileSync, existsSync, mkdirSync, readdirSync, statSync } from 'node:fs'
import { execFileSync, spawnSync } from 'node:child_process'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const rustRoot = join(repoRoot, 'rust')
const GLIBC_MAX = [2, 31]
const SHERPA_PACKAGE = 'sherpa-onnx-linux-x64'
const SHERPA_VERSION = '1.13.8'
const REQUIRED_LIBRARIES = ['libsherpa-onnx-c-api.so', 'libonnxruntime.so']
const TARGETS = {
  'linux-x64': { triple: 'x86_64-unknown-linux-gnu', zigTarget: 'x86_64-unknown-linux-gnu.2.31', libraries: true },
  'linux-arm64': { triple: 'aarch64-unknown-linux-gnu', zigTarget: 'aarch64-unknown-linux-gnu.2.31', libraries: false },
}

function usage() {
  console.log([
    'usage: node scripts/stage-plugin-binaries.mjs [--targets linux-x64,linux-arm64] [--lib-dir <dir>]',
    '',
    '  --targets   comma-separated targets; defaults to the current Linux host architecture',
    '  --lib-dir   directory holding libsherpa-onnx-c-api.so and libonnxruntime.so',
    '              (defaults to DSH_SHERPA_LIB_DIR, then node_modules caches)',
  ].join('\n'))
}

function parseArgs(argv) {
  let targets
  let libDir
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index]
    if (arg === '--help' || arg === '-h') {
      usage()
      process.exit(0)
    }
    if (arg === '--targets') {
      const value = argv[++index]
      targets = value === undefined ? [] : value.split(',').map((item) => item.trim()).filter(Boolean)
      continue
    }
    if (arg === '--lib-dir') {
      libDir = argv[++index]
      continue
    }
    throw new Error(`unknown argument: ${arg}`)
  }
  return { targets, libDir }
}

function hostTarget() {
  if (process.platform !== 'linux') return undefined
  if (process.arch === 'x64') return 'linux-x64'
  if (process.arch === 'arm64') return 'linux-arm64'
  return undefined
}

function ensureTooling() {
  const zigbuild = spawnSync('cargo', ['zigbuild', '--help'], { encoding: 'utf8' })
  if (zigbuild.status !== 0) {
    throw new Error([
      'cargo-zigbuild is required to build low-glibc Linux binaries but is not installed.',
      'Install it with one of:',
      '  python3 -m pip install --user --break-system-packages cargo-zigbuild',
      '  cargo install --locked cargo-zigbuild',
      '  pipx install cargo-zigbuild',
      'and make sure `zig` is available on PATH.',
    ].join('\n'))
  }
  const zig = spawnSync('zig', ['version'], { encoding: 'utf8' })
  if (zig.status !== 0) throw new Error('zig is required by cargo-zigbuild but is not available on PATH.')
}

function candidateLibraryDirs(explicit) {
  const dirs = []
  if (explicit !== undefined) dirs.push(resolve(explicit))
  const fromEnv = process.env.DSH_SHERPA_LIB_DIR?.trim()
  if (fromEnv !== undefined && fromEnv.length > 0) dirs.push(resolve(fromEnv))
  const layouts = (root) => [
    join(root, 'node_modules', SHERPA_PACKAGE),
    join(root, 'node_modules', '.pnpm', `${SHERPA_PACKAGE}@${SHERPA_VERSION}`, 'node_modules', SHERPA_PACKAGE),
  ]
  dirs.push(...layouts(repoRoot))
  // A worktree usually resolves development dependencies from the main checkout above it.
  let current = repoRoot
  for (let depth = 0; depth < 5; depth += 1) {
    current = dirname(current)
    dirs.push(...layouts(current))
  }
  const pnpmRoot = join(repoRoot, 'node_modules', '.pnpm')
  if (existsSync(pnpmRoot)) {
    for (const entry of readdirSync(pnpmRoot)) {
      if (entry.startsWith(`${SHERPA_PACKAGE}@`)) {
        dirs.push(join(pnpmRoot, entry, 'node_modules', SHERPA_PACKAGE))
      }
    }
  }
  return dirs
}

function resolveLibraryDir(explicit) {
  for (const dir of candidateLibraryDirs(explicit)) {
    if (REQUIRED_LIBRARIES.every((name) => existsSync(join(dir, name)))) return dir
  }
  throw new Error([
    'could not find libsherpa-onnx-c-api.so and libonnxruntime.so for linux-x64.',
    `Pass --lib-dir <dir>, set DSH_SHERPA_LIB_DIR, or unpack ${SHERPA_PACKAGE}@${SHERPA_VERSION} into node_modules.`,
  ].join('\n'))
}

function requiredGlibc(binary) {
  let output
  try {
    output = execFileSync('readelf', ['--version-info', binary], { encoding: 'utf8' })
  } catch {
    output = execFileSync('objdump', ['-T', binary], { encoding: 'utf8' })
  }
  let highest = null
  for (const match of output.matchAll(/GLIBC_(\d+)\.(\d+)/gu)) {
    const version = [Number(match[1]), Number(match[2])]
    if (highest === null || version[0] > highest[0] || (version[0] === highest[0] && version[1] > highest[1])) {
      highest = version
    }
  }
  return highest
}

function assertGlibc(binary, label) {
  const highest = requiredGlibc(binary)
  if (highest === null) {
    console.warn(`[glibc] ${label}: no GLIBC version symbols found`)
    return
  }
  if (highest[0] > GLIBC_MAX[0] || (highest[0] === GLIBC_MAX[0] && highest[1] > GLIBC_MAX[1])) {
    throw new Error(`${label} requires GLIBC_${highest[0]}.${highest[1]}, newer than ${GLIBC_MAX[0]}.${GLIBC_MAX[1]}`)
  }
  console.log(`[glibc] ${label}: max GLIBC_${highest[0]}.${highest[1]} <= ${GLIBC_MAX[0]}.${GLIBC_MAX[1]}`)
}

function main() {
  const { targets: requested, libDir } = parseArgs(process.argv.slice(2))
  const detected = hostTarget()
  const targets = requested ?? (detected === undefined ? [] : [detected])
  if (targets.length === 0) {
    throw new Error('no default target for this host; pass --targets linux-x64,linux-arm64')
  }
  for (const target of targets) {
    if (!(target in TARGETS)) {
      throw new Error(`unsupported target ${target}; supported: ${Object.keys(TARGETS).join(', ')}`)
    }
  }
  ensureTooling()
  const libraryDir = targets.includes('linux-x64') ? resolveLibraryDir(libDir) : undefined
  for (const target of targets) {
    const spec = TARGETS[target]
    console.log(`[build] ${target}: cargo zigbuild --release --target ${spec.zigTarget}`)
    execFileSync('cargo', [
      'zigbuild', '--release', '--manifest-path', join(rustRoot, 'Cargo.toml'),
      '--target', spec.zigTarget, '-p', 'dsh-speech-engine', '--bin', 'dsh-speech-engine',
    ], { cwd: rustRoot, stdio: 'inherit' })
    const candidates = [
      join(rustRoot, 'target', spec.triple, 'release', 'dsh-speech-engine'),
      join(rustRoot, 'target', spec.zigTarget, 'release', 'dsh-speech-engine'),
    ]
    const built = candidates.find((candidate) => existsSync(candidate))
    if (built === undefined) throw new Error(`built engine binary not found in ${candidates.join(' or ')}`)
    const outputDir = join(repoRoot, 'bin', target)
    mkdirSync(outputDir, { recursive: true })
    const destination = join(outputDir, 'dsh-speech-engine')
    copyFileSync(built, destination)
    chmodSync(destination, 0o755)
    console.log(`[stage] ${built} -> ${destination}`)
    if (spec.libraries) {
      for (const name of REQUIRED_LIBRARIES) {
        const from = join(libraryDir, name)
        const to = join(outputDir, name)
        copyFileSync(from, to)
        chmodSync(to, statSync(from).mode & 0o777)
        console.log(`[stage] ${from} -> ${to}`)
      }
    }
    assertGlibc(destination, `${target}/dsh-speech-engine`)
  }
  console.log('plugin binaries staged with GLIBC <= 2.31')
}

try {
  main()
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error))
  process.exit(1)
}
