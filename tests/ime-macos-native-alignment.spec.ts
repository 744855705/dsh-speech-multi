import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const sourcesDir = join(repoRoot, 'ime', 'macos', 'Sources')
const swiftcProbe = spawnSync('xcrun', ['--find', 'swiftc'], { encoding: 'utf8' })
const hasSwiftc = process.platform === 'darwin' && swiftcProbe.status === 0

const tempDirs: string[] = []
afterAll(async () => {
  await Promise.all(tempDirs.splice(0).map(dir => rm(dir, { recursive: true, force: true })))
})

async function tempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), prefix))
  tempDirs.push(dir)
  return dir
}

async function readSource(name: string): Promise<string> {
  return await readFile(join(sourcesDir, name), 'utf8')
}

/** Swift source without comments, so a contract assertion cannot pass on commented-out code. */
function withoutComments(text: string): string {
  return text
    .split('\n')
    .map(line => line.replace(/(^|[^:])\/\/.*$/u, '$1'))
    .join('\n')
    .replace(/\/\*[\s\S]*?\*\//gu, '')
}

async function swiftSources(): Promise<string[]> {
  const names = (await readdir(sourcesDir)).filter(name => name.endsWith('.swift')).sort()
  return names.map(name => join(sourcesDir, name))
}

/** True when every token occurs after the previous one. */
function ordered(text: string, tokens: readonly string[]): boolean {
  let index = -1
  for (const token of tokens) {
    const next = text.indexOf(token, index + 1)
    if (next < 0) return false
    index = next
  }
  return true
}

const frameworks = [
  '-framework', 'InputMethodKit',
  '-framework', 'AppKit',
  '-framework', 'Foundation',
  '-framework', 'AVFoundation',
  '-framework', 'CoreAudio',
  '-framework', 'ApplicationServices',
  '-framework', 'CoreGraphics',
  '-framework', 'CoreBluetooth',
]

describe('macOS native shell source contracts', () => {
  it('keeps the canonical key codes and the delete/backspace split', async () => {
    const hotKey = withoutComments(await readSource('DSHHotKey.swift'))
    expect(hotKey).toContain('"backspace": 51')
    expect(hotKey).toContain('"delete": 117')
    expect(hotKey).toContain('"forwarddelete": 117')
    expect(hotKey).toContain('"insert": 114')
    for (const name of ['f13', 'f16', 'f20', 'numpad0', 'numpad9', 'numpadadd', 'numpadenter']) {
      expect(hotKey).toContain(`"${name}"`)
    }
    expect(hotKey).toContain('parts.count == 1')
  })

  it('cancels recording on unmodified Esc in both key paths', async () => {
    const tap = withoutComments(await readSource('DSHHotKeyTap.swift'))
    const controller = withoutComments(await readSource('DSHMacInputController.swift'))
    expect(ordered(tap, ['state == "recording"', 'keyCode == 53', 'cancel'])).toBe(true)
    expect(ordered(controller, ['state == "recording"', 'keyCode == 53', 'cancel'])).toBe(true)
    expect(tap).toContain('maskControl')
    expect(controller).toContain('hasModifier')
  })

  it('streams the WAV to disk and supports device enumeration and selection', async () => {
    const recorder = withoutComments(await readSource('DSHRecorder.swift'))
    const main = withoutComments(await readSource('main.swift'))
    expect(recorder).toContain('kAudioHardwarePropertyDevices')
    expect(recorder).toContain('kAudioDevicePropertyDeviceUID')
    expect(recorder).toContain('kAudioOutputUnitProperty_CurrentDevice')
    expect(recorder).toContain('kAudioHardwarePropertyDefaultInputDevice')
    expect(recorder).toContain('seek(toFileOffset: 4)')
    expect(recorder).toContain('seek(toFileOffset: 40)')
    expect(recorder).not.toContain('private var pcm = Data()')
    expect(main).toContain('--list-devices')
    expect(main).toContain('--device')
  })

  it('aligns the floating mic, HUD, socket writer and injector with the shared spec', async () => {
    const mic = withoutComments(await readSource('DSHFloatingMic.swift'))
    const hud = withoutComments(await readSource('DSHHud.swift'))
    const client = withoutComments(await readSource('DSHControlClient.swift'))
    const injector = withoutComments(await readSource('DSHInjector.swift'))
    expect(mic).toContain('0.28')
    expect(mic).not.toContain('bounds.width / 2')
    expect(mic).toContain('pointingHand')
    expect(mic).toContain('set-mic-position')
    expect(mic).toContain('didChangeScreenParametersNotification')
    expect(hud).toContain('AXUIElementSetMessagingTimeout')
    expect(hud).toContain('DispatchQueue(')
    expect(client).toContain('DispatchQueue(')
    expect(client).toContain('EINTR')
    expect(injector).toContain('"MediaStop"')
    expect(injector).toContain('virtualKey: 36')
  })

  it('serializes sendTrigger on one trigger DispatchQueue with a sticky socket', async () => {
    const runtime = withoutComments(await readSource('DSHRuntime.swift'))
    expect(runtime).toMatch(/DispatchQueue\([^)]*trigger/u)
    expect(runtime).toMatch(/func sendTrigger\([^)]*\)[^{]*\{[\s\S]*?triggerQueue\.sync/u)
    expect(runtime).toContain('triggerUsesClient')
  })

  it('renders an upright exclamation badge and keeps the mic context-menu header', async () => {
    const mic = withoutComments(await readSource('DSHFloatingMic.swift'))
    // The mic view uses AppKit's bottom-left origin, so an upright "!" needs the
    // bar above the dot; the old order rendered an inverted "¡".
    const start = mic.indexOf('case .exclamation:')
    const end = mic.indexOf('case .slash:')
    expect(start).toBeGreaterThan(-1)
    expect(end).toBeGreaterThan(start)
    const exclamation = mic.slice(start, end)

    const barMatch = /let bar = NSRect\([\s\S]*?y: badgeRect\.maxY - diameter \* ([\d.]+) - diameter \* ([\d.]+)[\s\S]*?height: diameter \* ([\d.]+)/u.exec(exclamation)
    expect(barMatch, 'exclamation bar must be anchored to badgeRect.maxY (top)').not.toBeNull()
    const barBottom = 1 - Number(barMatch![1]) - Number(barMatch![3])
    const barTop = 1 - Number(barMatch![1])

    const dotMatch = /let dot = diameter \* ([\d.]+)[\s\S]*?y: badgeRect\.minY \+ diameter \* ([\d.]+)/u.exec(exclamation)
    expect(dotMatch, 'exclamation dot must be anchored to badgeRect.minY (bottom)').not.toBeNull()
    const dotBottom = Number(dotMatch![2])
    const dotTop = dotBottom + Number(dotMatch![1])

    expect(barBottom, 'bar must start above the dot so the glyph reads "!" not "¡"').toBeGreaterThan(dotTop)
    expect(barTop).toBeLessThanOrEqual(1)
    expect(dotBottom).toBeGreaterThan(0)

    // The floating mic context menu is the same unified menu as the menu bar.
    expect(mic).not.toContain('includeStatus: false')
    expect(mic).toContain('buildUnifiedMenu(into: menu)')
  })

  it('keeps the shared menu and helper-settings protocol in the runtime', async () => {
    const runtime = withoutComments(await readSource('DSHRuntime.swift'))
    const statusBar = withoutComments(await readSource('DSHStatusBar.swift'))
    const controller = withoutComments(await readSource('DSHMacInputController.swift'))
    for (const token of ['buildUnifiedMenu', 'XDG_CONFIG_HOME', 'providerName', 'triggerSource', 'hudEnabled', 'floatingMicPosition']) {
      expect(runtime).toContain(token)
    }
    expect(runtime).toContain('打开设置…')
    // Canonical labels shared with Linux/Windows and ui-spec.json.
    expect(runtime).toContain('待机')
    expect(runtime).toContain('… 准备模型中')
    expect(statusBar).toContain('buildUnifiedMenu')
    expect(controller).toContain('buildUnifiedMenu')
  })

  it('launches the native Rust helper directly and points it at the sibling engine', async () => {
    const runtime = withoutComments(await readSource('DSHRuntime.swift'))
    expect(runtime).toContain('dsh-speech-ime-helper')
    expect(runtime).toContain('DSH_SPEECH_ENGINE_BIN')
    expect(runtime).toContain('dsh-speech-engine')
    expect(runtime).toContain('G9N9N_HELPER_PATH')
    expect(runtime).not.toContain('lib/ime/helper/entry.js')
    expect(runtime).not.toContain('nodeExecutable')
    expect(runtime).not.toContain('node-x64')
    expect(runtime).not.toContain('node-arm64')
  })
})

describe('macOS universal build scripts', () => {
  it('compiles slices per target and merges them with lipo', async () => {
    const packageBuilder = await readFile(join(repoRoot, 'ime', 'build-macos-package.mjs'), 'utf8')
    const helperBuilder = await readFile(join(repoRoot, 'ime', 'scripts', 'build-darwin-helper.mjs'), 'utf8')
    expect(packageBuilder).not.toContain("['-arch', 'x86_64', '-arch', 'arm64']")
    expect(helperBuilder).not.toContain("'-arch', 'x86_64', '-arch', 'arm64'")
    expect(packageBuilder).toContain('lipo')
    expect(packageBuilder).toContain('x86_64-apple-macos11.0')
    expect(packageBuilder).toContain('arm64-apple-macos11.0')
    expect(packageBuilder).toContain('x86_64-apple-darwin')
    expect(packageBuilder).toContain('aarch64-apple-darwin')
    expect(packageBuilder).toContain('dsh-speech-ime-helper')
    expect(packageBuilder).toContain('dsh-speech-engine')
    expect(packageBuilder).toContain('stageCommonImePayload')
    expect(packageBuilder).not.toContain('node-x64')
    expect(packageBuilder).not.toContain('node-arm64')
    expect(packageBuilder).not.toContain('copyPackageClosure')
    expect(packageBuilder).not.toContain("'--deep'")
    expect(helperBuilder).toContain('lipo')
  })

  it.runIf(process.platform === 'darwin')('rejects an unknown architecture before compiling', () => {
    const helper = spawnSync(process.execPath, [join(repoRoot, 'ime', 'scripts', 'build-darwin-helper.mjs'), '--arch', 'ppc'], { encoding: 'utf8' })
    expect(helper.status).toBe(1)
    expect(`${helper.stderr}${helper.stdout}`).toContain('architecture must be')
    const pkg = spawnSync(process.execPath, [join(repoRoot, 'ime', 'build-macos-package.mjs'), '--arch', 'ppc', '--skip-build'], { encoding: 'utf8' })
    expect(pkg.status).toBe(1)
    expect(`${pkg.stderr}${pkg.stdout}`).toContain('--arch must be')
  })
})

describe.runIf(hasSwiftc)('macOS hotkey parser', () => {
  let output = ''

  beforeAll(async () => {
    const dir = await tempDir('dsh-t01-hotkey-')
    const harness = join(dir, 'main.swift')
    const binary = join(dir, 'hotkey-parser')
    const body = [
      'import AppKit',
      '',
      'func describe(_ text: String) -> String {',
      '    guard let key = DSHHotKey.parse(text) else { return "nil" }',
      '    let flags = String(key.ctrl ? 1 : 0) + String(key.alt ? 1 : 0) + String(key.shift ? 1 : 0) + String(key.meta ? 1 : 0)',
      '    return String(key.keyCode) + ":" + flags',
      '}',
      '',
      'let samples = ["F5", "Ctrl+Alt+Space", "Space", "F25", "Shift+F5", "Ctrl+Delete", "Ctrl+Backspace", "Ctrl+Alt+Shift+Cmd+F20"]',
      'for line in samples {',
      '    print(line + "=" + describe(line))',
      '}',
      '',
    ].join('\n')
    await writeFile(harness, body)
    execFileSync('xcrun', [
      'swiftc', '-swift-version', '5', '-Onone',
      '-module-cache-path', join(dir, 'module-cache'),
      join(sourcesDir, 'DSHHotKey.swift'),
      harness,
      '-o', binary,
    ], { stdio: 'pipe', env: { ...process.env, MACOSX_DEPLOYMENT_TARGET: '11.0' } })
    output = execFileSync(binary, [], { encoding: 'utf8' })
  }, 120_000)

  it('accepts a bare function key but rejects single ordinary keys', () => {
    expect(output).toContain('F5=96:0000')
    expect(output).toContain('Space=nil')
    expect(output).toContain('F25=nil')
    expect(output).toContain('Ctrl+Alt+Space=49:1100')
    expect(output).toContain('Shift+F5=96:0010')
  })

  it('maps delete to forward delete (117) and backspace to 51', () => {
    expect(output).toContain('Ctrl+Delete=117:1000')
    expect(output).toContain('Ctrl+Backspace=51:1000')
    expect(output).toContain('Ctrl+Alt+Shift+Cmd+F20=90:1111')
  })
})

describe.runIf(hasSwiftc)('macOS recorder CLI protocol', () => {
  let binary = ''
  let dir = ''

  beforeAll(async () => {
    dir = await tempDir('dsh-t01-cli-')
    binary = join(dir, 'dsh-ime-test')
    execFileSync('xcrun', [
      'swiftc', '-swift-version', '5', '-Onone',
      '-module-cache-path', join(dir, 'module-cache'),
      ...(await swiftSources()),
      '-o', binary,
      ...frameworks,
    ], { stdio: 'pipe', env: { ...process.env, MACOSX_DEPLOYMENT_TARGET: '11.0' } })
  }, 240_000)

  it('prints a JSON array of input devices for --list-devices', () => {
    const stdout = execFileSync(binary, ['--list-devices'], { encoding: 'utf8', timeout: 10_000 })
    const devices = JSON.parse(stdout) as { id?: unknown; label?: unknown; isDefault?: unknown }[]
    expect(Array.isArray(devices)).toBe(true)
    for (const device of devices) {
      expect(typeof device.id).toBe('string')
      expect(typeof device.label).toBe('string')
      if (device.isDefault !== undefined) expect(typeof device.isDefault).toBe('boolean')
    }
  }, 30_000)

  it('fails with a clear error for an unknown --device in both argument orders', () => {
    const wav = join(dir, 'recording.wav')
    for (const argv of [
      ['--record', wav, '--device', 'dsh-no-such-device-uid'],
      ['--device', 'dsh-no-such-device-uid', '--record', wav],
    ]) {
      const result = spawnSync(binary, argv, { encoding: 'utf8', timeout: 15_000 })
      expect(result.status).not.toBe(0)
      expect(`${result.stderr}${result.stdout}`).toContain('not found')
    }
  }, 60_000)
})

describe('macOS commit preserves a queued recording state', () => {
  it('restores the recording mark after committing the previous transcript', async () => {
    const controller = withoutComments(await readSource('DSHMacInputController.swift'))
    const start = controller.indexOf('func commit(_ text: String) {')
    const end = controller.indexOf('func caretRect()', start)
    expect(start).toBeGreaterThan(-1)
    expect(end).toBeGreaterThan(start)
    const block = controller.slice(start, end)
    expect(block).toContain('"recording"')
    expect(block).toContain('"transcribing"')
    expect(block).toContain('showState(previousState)')
    expect(block).toContain('insertText')
  })
})
