import { describe, expect, it } from 'vitest'
import { join } from 'node:path'
import { currentPlatform, processCommandLine } from '../src/gpu/platform.ts'
import { engineEndpoint } from '../src/engine/protocol.ts'

describe('Phase 0 engine and platform regression checks', () => {
  it('reads live process command lines without hardcoding llama-server (E-04)', () => {
    const cmd = processCommandLine(process.pid)
    expect(cmd).toBeDefined()
    expect(cmd!.toLowerCase()).toContain('node')
    const darwin = currentPlatform('darwin')
    expect(darwin.commandLine(process.pid)).not.toBe('llama-server')
  })

  it('keeps runtimePreference distinct from runtimeSource so Linux/Windows Vulkan is not blocked (E-01)', () => {
    const linux = currentPlatform('linux')
    const windows = currentPlatform('win32')
    expect(linux.runtimeSource).toBe('build')
    expect(linux.runtimePreference).toBe('supplied-first')
    expect(windows.runtimeSource).toBe('build')
    expect(windows.runtimePreference).toBe('supplied-first')
  })

  it('falls back to a short Unix socket path when dataRoot exceeds sun_path limits (E-15)', () => {
    const deepRoot = join('/tmp', 'a'.repeat(40), 'b'.repeat(40), 'c'.repeat(40))
    const endpoint = engineEndpoint(deepRoot, 'multi-xasr', 'darwin')
    expect(Buffer.byteLength(endpoint.address)).toBeLessThanOrEqual(96)
    expect(endpoint.address.endsWith('.sock')).toBe(true)

    const shortEndpoint = engineEndpoint('/tmp/dsh', 'multi-xasr', 'darwin')
    expect(shortEndpoint.address).toBe(join('/tmp/dsh', 'run', `${shortEndpoint.hash}.sock`))
  })
})
