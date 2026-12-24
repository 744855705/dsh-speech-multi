/**
 * Shared IME packaging utilities for Linux, Windows, and macOS staging builders.
 *
 * Centralizes clean `imelib` rebuilds, Node dependency closure copying, shared UI spec/web
 * asset staging, platform-gated macOS profile bundling, and payload integrity verification so
 * the three builders never drift apart.
 */
import { cp, mkdir, readFile, realpath, rm } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { dirname, join, relative } from 'node:path'

/** Runtime packages copied into every platform's bundled IME Node runtime. */
export const DEFAULT_RUNTIME_PACKAGES = [
  '@deepseek-ai/schemastery',
  'zod',
  'onnxruntime-web',
  'sherpa-onnx-node',
  'tokenizers',
]

/** Files that must exist under `<appDir>/lib/` in every packaged IME payload. */
export const REQUIRED_IME_ENGINE_FILES = [
  'src/engine/backend-entry.js',
  'src/engine/backend.js',
  'src/engine/provider-factory.js',
  'src/engine/standalone-subprocess.js',
  'src/gpu/provider.js',
  'src/gpu/server.js',
  'src/gpu/registry.js',
  'src/gpu/run.js',
  'src/mimo/provider.js',
  'src/mimo/server.js',
  'src/worker/entry.js',
  'ime/helper/entry.js',
  'runtime/assets.json',
]

export async function resolvePackageDirectory(name, fromDirectory) {
  let directory = fromDirectory
  for (;;) {
    const candidate = join(directory, 'node_modules', name)
    if (existsSync(candidate)) return await realpath(candidate)
    const parent = dirname(directory)
    if (parent === directory) throw new Error(`cannot resolve runtime package ${name} from ${fromDirectory}`)
    directory = parent
  }
}

/**
 * Copy the full production dependency closure for `names` into `<targetAppDir>/node_modules`.
 */
export async function copyPackageClosure(targetAppDir, repoRoot, names = DEFAULT_RUNTIME_PACKAGES) {
  const target = join(targetAppDir, 'node_modules')
  const seen = new Set()
  const missing = []
  const visit = async (name, fromDirectory, optional) => {
    if (seen.has(name)) return
    let source
    try {
      source = await resolvePackageDirectory(name, fromDirectory)
    } catch (error) {
      if (optional) {
        missing.push(name)
        return
      }
      throw error
    }
    seen.add(name)
    const destination = join(target, ...name.split('/'))
    await mkdir(dirname(destination), { recursive: true })
    await cp(source, destination, {
      recursive: true,
      dereference: true,
      filter: (path) => !relative(source, path).split(/[\\/]/).includes('node_modules'),
    })
    const manifest = JSON.parse(await readFile(join(source, 'package.json'), 'utf8'))
    for (const dependency of Object.keys(manifest.dependencies ?? {})) {
      await visit(dependency, source, false)
    }
    for (const dependency of Object.keys(manifest.optionalDependencies ?? {})) {
      await visit(dependency, source, true)
    }
  }
  for (const name of names) await visit(name, repoRoot, false)
  return { packages: [...seen].sort(), missing }
}

/** Remove stale compiled `ime/dist/imelib` output before a fresh `pnpm build:ime`. */
export async function cleanImelib(repoRoot) {
  await rm(join(repoRoot, 'ime', 'dist', 'imelib'), { recursive: true, force: true })
}

/**
 * Copy shared JS helper output, Web settings center, UI spec, runtime manifest, and docs into
 * `<appDir>`, then validate that every required engine entry file is present.
 */
export async function stageCommonImePayload(appDir, repoRoot, options = {}) {
  const { includeDarwinProfiles = false, extraRequiredLibFiles = [] } = options
  await mkdir(appDir, { recursive: true })
  await cp(join(repoRoot, 'ime', 'dist', 'imelib'), join(appDir, 'lib'), { recursive: true, dereference: true })

  // Compiled src/runtime/assets.js resolves ../../runtime/assets.json, which lands at
  // app/lib/runtime/assets.json in the installed layout (not app/runtime/assets.json).
  await mkdir(join(appDir, 'lib', 'runtime'), { recursive: true })
  await cp(join(repoRoot, 'runtime', 'assets.json'), join(appDir, 'lib', 'runtime', 'assets.json'))
  await cp(join(repoRoot, 'runtime'), join(appDir, 'runtime'), { recursive: true, dereference: true })

  // Ship the unified Web settings center and canonical UI spec JSON.
  await cp(join(repoRoot, 'ime', 'settings-web'), join(appDir, 'ime', 'settings-web'), { recursive: true, dereference: true })
  await mkdir(join(appDir, 'ime', 'shared'), { recursive: true })
  await cp(join(repoRoot, 'ime', 'shared', 'ui-spec.json'), join(appDir, 'ime', 'shared', 'ui-spec.json'))
  await mkdir(join(appDir, 'lib', 'ime', 'shared'), { recursive: true })
  await cp(join(repoRoot, 'ime', 'shared', 'ui-spec.json'), join(appDir, 'lib', 'ime', 'shared', 'ui-spec.json'))

  // Only bundle macOS Bluetooth logging `.mobileconfig` on macOS.
  if (includeDarwinProfiles) {
    await cp(
      join(repoRoot, 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
      join(appDir, 'lib', 'ime', 'remote', 'host', 'platform', 'darwin', 'profiles'),
      { recursive: true, dereference: true },
    )
  }

  await cp(join(repoRoot, 'package.json'), join(appDir, 'package.json'))
  for (const doc of ['LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md', 'README.md']) {
    if (existsSync(join(repoRoot, doc))) await cp(join(repoRoot, doc), join(appDir, doc))
  }

  const required = [...REQUIRED_IME_ENGINE_FILES, ...extraRequiredLibFiles]
  for (const rel of required) {
    if (!existsSync(join(appDir, 'lib', rel))) {
      throw new Error(`incomplete IME payload: missing app/lib/${rel}`)
    }
  }
}
