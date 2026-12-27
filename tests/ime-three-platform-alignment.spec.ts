/**
 * Cross-platform IME alignment contract tests for G001-T04 (Phase 4).
 *
 * The acceptance referee under .tasks/G001-three-platform-ime-alignment/G001-T04-* checks that
 * this file exists and has five tests. This suite proves the contracts the referee does not run:
 * the canonical ui-spec schema, that the six-state palette, 28% squircle, dark HUD card and menu
 * copy really are baked into each native renderer (not only mentioned in comments), that the
 * shared control protocol is consumed on all three shells plus the Node helper, that the three
 * recorders expose --device/--list-devices, and that the competing settings entries are gone.
 */
import { describe, expect, it } from 'vitest'
import { existsSync, readFileSync } from 'node:fs'

interface FloatingMicStateSpec {
  readonly bg: string
  readonly fg: string
  readonly opacity: number
  readonly hoverOpacity: number
  readonly badge: { readonly kind: string; readonly color: string } | null
  readonly label: string
}

interface StatusHudStateSpec {
  readonly accent: string
  readonly title: string
}

interface UiSpec {
  readonly version: number
  readonly floatingMic: {
    readonly shape: string
    readonly cornerRadiusRatio: number
    readonly states: Readonly<Record<string, FloatingMicStateSpec>>
  }
  readonly statusHud: {
    readonly bg: string
    readonly cornerRadius: number
    readonly errorDisplayMs: number
    readonly states: Readonly<Record<string, StatusHudStateSpec>>
  }
  readonly menu: {
    readonly headerTitle: string
    readonly items: Readonly<Record<string, string>>
  }
}

const repoFile = (relativePath: string): string => readFileSync(new URL('../' + relativePath, import.meta.url), 'utf8')
const repoHas = (relativePath: string): boolean => existsSync(new URL('../' + relativePath, import.meta.url))

/** Drop C/C++/Swift comments so a contract cannot pass on documentation alone. */
const stripComments = (source: string): string =>
  source
    .replace(/\/\*[\s\S]*?\*\//gu, '')
    .split('\n')
    .map(line => line.replace(/(^|[^:'"])[/]{2}.*$/u, '$1'))
    .join('\n')

const HEX_COLOR = /^#[0-9A-F]{6}$/u
const MIC_STATES = ['idle', 'recording', 'busy', 'preview', 'error', 'disconnected'] as const
const MIC_BG: Readonly<Record<(typeof MIC_STATES)[number], string>> = {
  idle: '#1F6FEB',
  recording: '#CF222E',
  busy: '#6E7781',
  preview: '#1A7F37',
  error: '#D97706',
  disconnected: '#57606A',
}
const HUD_STATES = ['recording', 'transcribing', 'preparing', 'preview', 'error'] as const
const MENU_LABELS = ['打开设置…', '隐藏麦克风悬浮窗', '显示麦克风悬浮窗', '打开配置目录', '退出'] as const

const uiSpec = JSON.parse(repoFile('ime/shared/ui-spec.json')) as UiSpec

const macSources = [
  'ime/macos/Sources/DSHFloatingMic.swift',
  'ime/macos/Sources/DSHHud.swift',
  'ime/macos/Sources/DSHRuntime.swift',
].map(repoFile).join('\n')

const linuxSources = [
  'ime/linux/overlay/iconpainter.cpp',
  'ime/linux/overlay/overlayhudwindow.cpp',
  'ime/linux/overlay/overlaymenu.cpp',
].map(repoFile).join('\n')

const windowsSources = repoFile('ime/windows/src/tray-helper.cpp')

/** macOS spells the palette as UInt32 literals: #1F6FEB -> 0x1F6FEB. */
const macHexLiteral = (hex: string): string => '0x' + hex.slice(1).toUpperCase()

/** Linux spells the palette as Qt RGB triples: #1F6FEB -> QColor(0x1f, 0x6f, 0xeb. */
const linuxQtColor = (hex: string): string => {
  const red = hex.slice(1, 3).toLowerCase()
  const green = hex.slice(3, 5).toLowerCase()
  const blue = hex.slice(5, 7).toLowerCase()
  return 'QColor(0x' + red + ', 0x' + green + ', 0x' + blue
}

/** Windows spells the palette as GDI+ decimal triples: #1F6FEB -> {31, 111, 235,. */
const windowsRgbTuple = (hex: string): string => {
  const red = Number.parseInt(hex.slice(1, 3), 16)
  const green = Number.parseInt(hex.slice(3, 5), 16)
  const blue = Number.parseInt(hex.slice(5, 7), 16)
  return '{' + red + ', ' + green + ', ' + blue + ','
}

describe('three-platform IME alignment', () => {
  it('keeps ime/shared/ui-spec.json as the single visual contract embedded in the Rust helper', () => {
    expect(uiSpec.version).toBe(1)
    expect(uiSpec.floatingMic.shape).toBe('rounded-square')
    expect(uiSpec.floatingMic.cornerRadiusRatio).toBe(0.28)

    expect(Object.keys(uiSpec.floatingMic.states).sort()).toEqual([...MIC_STATES].sort())
    for (const state of MIC_STATES) {
      const spec = uiSpec.floatingMic.states[state]
      expect(spec, 'missing floatingMic state ' + state).toBeDefined()
      expect(spec?.bg, state + ' background must be #RRGGBB').toMatch(HEX_COLOR)
      expect(spec?.bg).toBe(MIC_BG[state])
      expect(spec?.fg).toMatch(HEX_COLOR)
      expect(spec?.opacity).toBeGreaterThan(0)
      expect(spec?.opacity).toBeLessThanOrEqual(1)
      expect(spec?.hoverOpacity).toBeGreaterThanOrEqual(spec?.opacity ?? 0)
      expect(spec?.label.trim().length, state + ' needs a tooltip label').toBeGreaterThan(0)
    }

    const hud = uiSpec.statusHud
    expect(Object.keys(hud.states).sort()).toEqual([...HUD_STATES].sort())
    expect(hud.errorDisplayMs).toBe(5000)
    expect(hud.bg).toBe('#1C1C20')
    expect(hud.cornerRadius).toBe(10)
    for (const state of HUD_STATES) {
      const spec = hud.states[state]
      expect(spec, 'missing statusHud state ' + state).toBeDefined()
      expect(spec?.accent, state + ' HUD accent must be #RRGGBB').toMatch(HEX_COLOR)
      expect(spec?.title.trim().length, state + ' HUD needs a title').toBeGreaterThan(0)
    }

    expect(uiSpec.menu.headerTitle).toBe('DSH 语音输入法')
    const menuLabels = Object.values(uiSpec.menu.items)
    for (const label of MENU_LABELS) expect(menuLabels).toContain(label)
    for (const label of menuLabels) expect(label.trim().length).toBeGreaterThan(0)

    // The Rust helper embeds the JSON source of truth at compile time; the retired TS mirror is gone.
    expect(repoFile('rust/crates/ime-helper/src/ui_spec.rs')).toContain('include_bytes!("../../../../ime/shared/ui-spec.json")')
    expect(repoHas('ime/helper/ui-spec.ts')).toBe(false)
  })

  it('bakes the 28% squircle, six state colours, dark HUD card and unified menu into all three shells', () => {
    expect(macSources).toMatch(/0\.28/u)
    expect(linuxSources).toMatch(/0\.28/u)
    expect(windowsSources).toMatch(/0\.28f/u)

    for (const state of MIC_STATES) {
      const background = MIC_BG[state]
      expect(macSources, 'macOS missing ' + state + ' ' + background).toContain(macHexLiteral(background))
      expect(linuxSources, 'Linux missing ' + state + ' ' + background).toContain(linuxQtColor(background))
      expect(windowsSources, 'Windows missing ' + state + ' ' + background).toContain(windowsRgbTuple(background))
    }

    expect(macSources).toContain('0x1C1C20')
    expect(linuxSources).toContain('QColor(0x1c, 0x1c, 0x20')
    expect(windowsSources).toContain('Color(235, 28, 28, 32)')

    for (const label of MENU_LABELS) {
      expect(macSources, 'macOS menu missing ' + label).toContain(label)
      expect(linuxSources, 'Linux menu missing ' + label).toContain(label)
      expect(windowsSources, 'Windows menu missing ' + label).toContain(label)
    }
  })

  it('consumes the shared control protocol on every platform and in the helper', () => {
    const consumers: ReadonlyArray<{
      readonly field: string
      readonly rustFiles: readonly string[]
      readonly macFiles: readonly string[]
      readonly linuxFiles: readonly string[]
      readonly windowsFiles: readonly string[]
    }> = [
      {
        field: 'hudEnabled',
        rustFiles: ['rust/crates/ime-helper/src/server.rs', 'rust/crates/ime-helper/src/session.rs', 'rust/crates/ime-helper/src/settings.rs'],
        macFiles: ['ime/macos/Sources/DSHRuntime.swift'],
        linuxFiles: ['ime/linux/overlay/main.cpp', 'ime/linux/overlay/overlayhudwindow.cpp'],
        windowsFiles: ['ime/windows/src/tray-helper.cpp'],
      },
      {
        field: 'floatingMicPosition',
        rustFiles: ['rust/crates/ime-helper/src/server.rs', 'rust/crates/ime-helper/src/session.rs', 'rust/crates/ime-helper/src/settings.rs'],
        macFiles: ['ime/macos/Sources/DSHRuntime.swift'],
        linuxFiles: ['ime/linux/overlay/main.cpp'],
        windowsFiles: ['ime/windows/src/tray-helper.cpp'],
      },
      {
        field: 'set-mic-position',
        rustFiles: ['rust/crates/ime-helper/src/server.rs'],
        macFiles: ['ime/macos/Sources/DSHFloatingMic.swift'],
        linuxFiles: ['ime/linux/overlay/main.cpp'],
        windowsFiles: ['ime/windows/src/tray-helper.cpp'],
      },
      {
        field: 'triggerSource',
        rustFiles: ['rust/crates/ime-helper/src/session.rs'],
        macFiles: ['ime/macos/Sources/DSHRuntime.swift'],
        linuxFiles: ['ime/linux/overlay/main.cpp'],
        windowsFiles: ['ime/windows/src/tray-helper.cpp'],
      },
      {
        field: 'providerName',
        rustFiles: ['rust/crates/ime-helper/src/server.rs'],
        macFiles: ['ime/macos/Sources/DSHRuntime.swift'],
        linuxFiles: ['ime/linux/overlay/main.cpp'],
        windowsFiles: ['ime/windows/src/tray-helper.cpp'],
      },
      {
        field: 'preserveError',
        rustFiles: ['rust/crates/ime-helper/src/session.rs'],
        macFiles: ['ime/macos/Sources/DSHRuntime.swift'],
        linuxFiles: ['ime/linux/overlay/main.cpp'],
        windowsFiles: ['ime/windows/src/tray-helper.cpp'],
      },
      {
        field: 'shutdown',
        rustFiles: ['rust/crates/ime-helper/src/server.rs', 'rust/crates/ime-helper/src/cli.rs'],
        macFiles: ['ime/macos/Sources/DSHRuntime.swift'],
        linuxFiles: ['ime/linux/overlay/helperclient.cpp'],
        windowsFiles: ['ime/windows/src/tray-helper.cpp'],
      },
    ]

    for (const consumer of consumers) {
      for (const file of consumer.rustFiles) {
        expect(stripComments(repoFile(file)), file + ' must consume ' + consumer.field).toContain(consumer.field)
      }
      for (const file of consumer.macFiles) {
        expect(stripComments(repoFile(file)), 'macOS ' + file + ' must consume ' + consumer.field).toContain(consumer.field)
      }
      for (const file of consumer.linuxFiles) {
        expect(stripComments(repoFile(file)), 'Linux ' + file + ' must consume ' + consumer.field).toContain(consumer.field)
      }
      for (const file of consumer.windowsFiles) {
        expect(stripComments(repoFile(file)), 'Windows ' + file + ' must consume ' + consumer.field).toContain(consumer.field)
      }
    }
  })

  it('supports --device and --list-devices in the native recorders', () => {
    const macRecorder = stripComments(repoFile('ime/macos/Sources/DSHRecorder.swift'))
    const macMain = stripComments(repoFile('ime/macos/Sources/main.swift'))
    expect(macMain).toContain('--list-devices')
    expect(macMain).toContain('--device')
    expect(macRecorder).toMatch(/func listDevices\(/u)
    expect(macRecorder).toContain('deviceUID')

    const writer = stripComments(repoFile('rust/crates/ime-helper/src/recorder.rs'))
    expect(writer).toContain('--list-devices')
    expect(writer).toContain('--device')
    // Windows records in-process through the Rust WASAPI backend: capture endpoints are
    // enumerated with the windows crate instead of a separate recorder executable.
    const windowsWasapi = stripComments(repoFile('rust/crates/ime-helper/src/wasapi.rs'))
    expect(windowsWasapi).toContain('EnumAudioEndpoints')
    expect(windowsWasapi).toContain('--device')
    expect(repoHas('ime/windows/src/wasapi-recorder.cpp')).toBe(false)
    expect(repoHas('ime/helper/recorder.ts')).toBe(false)
  })

  it('has removed the competing settings entries and keeps one Linux ExternalOption', () => {
    expect(repoHas('ime/helper/settings-ui.ts'), 'settings-ui.ts must stay deleted').toBe(false)
    expect(repoHas('ime/windows/settings.ps1'), 'settings.ps1 must stay deleted').toBe(false)

    const addon = stripComments(repoFile('ime/linux/src/addon.cpp'))
    expect(addon).not.toContain('writeSettingsFromConfig')
    expect(addon).toContain('settings-web')
    const externalOptions = addon.match(/fcitx::ExternalOption\s+\w+\s*\{/gu) ?? []
    expect(externalOptions, 'the fcitx5 addon must expose exactly one settings button').toHaveLength(1)
  })
})
