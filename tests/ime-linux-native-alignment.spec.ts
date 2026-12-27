/**
 * G001-T02 boundary tests for the Linux native shell.
 *
 * These cover the parts the immutable referee script does not: the IBus frontend must
 * compile and derive its hotkey from the shared linuxHotkeySpec, the Qt menu/HUD/floating
 * mic tokens must stay identical to ime/shared/ui-spec.json, and the PKGBUILD must declare
 * the real runtime/compile dependencies.
 */
import { spawnSync } from 'node:child_process'
import { readFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const linuxDir = join(repoRoot, 'ime', 'linux')

const readLinux = (relativePath: string): Promise<string> => readFile(join(linuxDir, relativePath), 'utf8')

const readUiSpec = async (): Promise<{
  floatingMic: { cornerRadiusRatio: number; states: Record<string, { bg: string; opacity: number }> }
  statusHud: { bg: string; border: string; borderWidth: number; cornerRadius: number; minWidth: number; maxWidth: number; states: Record<string, { accent: string }> }
  menu: { items: Record<string, string> }
}> => JSON.parse(await readFile(join(repoRoot, 'ime', 'shared', 'ui-spec.json'), 'utf8'))

/** Format "#FF9E94" as the "0xff, 0x9e, 0x94" byte sequence Qt sources use. */
const qtBytes = (hex: string): string => {
  const value = hex.replace('#', '')
  const bytes = [value.slice(0, 2), value.slice(2, 4), value.slice(4, 6)]
  return bytes.map((byte) => `0x${byte.toLowerCase()}`).join(', ')
}

describe('IBus engine consumes the shared linuxHotkeySpec', () => {
  it('reads linuxHotkeySpec instead of hardcoding Ctrl+Alt+Space', async () => {
    const engine = await readLinux('ibus/dsh_speech_ime.py')
    expect(engine).toContain('linuxHotkeySpec')
    expect(engine).toContain('keysym')
    expect(engine).not.toContain('Gdk.KEY_space')
    expect(engine).toContain('CONTROL_MASK')
    expect(engine).toContain('MOD1_MASK')
  })

  it('matches the keysym the Rust helper produces for the default chord', async () => {
    const fixture = JSON.parse(await readFile(join(repoRoot, 'rust', 'fixtures', 'remote_chords_and_hotkeys.json'), 'utf8')) as {
      platformSpecs: { linux: { input: string; spec: { keysym: number; ctrl: boolean; alt: boolean; shift: boolean; meta: boolean } }[] }
    }
    const entry = fixture.platformSpecs.linux.find((item) => item.input === 'Ctrl+Alt+Space')
    expect(entry).toBeDefined()
    expect(entry?.spec.keysym).toBe(0x20)
    expect(entry?.spec.ctrl).toBe(true)
    expect(entry?.spec.alt).toBe(true)
    expect(entry?.spec.shift).toBe(false)
    expect(entry?.spec.meta).toBe(false)
    const rustSpec = await readFile(join(repoRoot, 'rust', 'crates', 'ime-helper', 'src', 'hotkey_spec.rs'), 'utf8')
    expect(rustSpec).toContain('linux_hotkey_spec')
    expect(rustSpec).toContain('LINUX_X11_KEYSYMS')
  })

  it('uses the IBus modifier vocabulary, never the nonexistent Gdk release mask', async () => {
    const engine = await readLinux('ibus/dsh_speech_ime.py')
    // Gdk.ModifierType has no RELEASE_MASK; the original code raised AttributeError on
    // the first hotkey press because of that.
    expect(engine).not.toContain('Gdk.ModifierType.RELEASE_MASK')
    expect(engine).not.toContain('from gi.repository import Gdk')
    expect(engine).toContain('IBus.ModifierType.RELEASE_MASK')
    for (const mask of ['CONTROL_MASK', 'MOD1_MASK', 'SHIFT_MASK', 'SUPER_MASK']) {
      expect(engine, `engine is missing IBus ${mask}`).toContain(`modifiers.${mask}`)
    }
    for (const key of ['IBus.KEY_Return', 'IBus.KEY_KP_Enter', 'IBus.KEY_Escape']) {
      expect(engine, `engine is missing ${key}`).toContain(key)
    }
  })

  it('releases the hotkey on the keysym alone so a stuck release cannot happen', async () => {
    const engine = await readLinux('ibus/dsh_speech_ime.py')
    // The release branch must not reuse _matches_hotkey(): the user usually lets go of
    // Ctrl/Alt before the main key, which left _hotkey_down permanently true.
    const releaseBlock = engine.slice(engine.indexOf('if release:'), engine.indexOf('plain = not'))
    expect(releaseBlock).toContain('self._hotkey_down = False')
    expect(releaseBlock).toContain('release')
    expect(releaseBlock).not.toContain('_matches_hotkey')
  })

  it('passes a python syntax check without writing bytecode into the tree', async () => {
    const path = join(linuxDir, 'ibus', 'dsh_speech_ime.py')
    const result = spawnSync(
      'python3',
      ['-c', `compile(open(${JSON.stringify(path)}).read(), 'dsh_speech_ime.py', 'exec')`],
      { encoding: 'utf8' },
    )
    if (result.error !== undefined && result.error !== null) {
      // python3 is not installed on this host; the syntax guard is best effort here.
      return
    }
    expect(result.status, result.stderr).toBe(0)
  })
})

describe('Linux menu, HUD and floating mic tokens match ime/shared/ui-spec.json', () => {
  it('renders the canonical unified menu labels', async () => {
    const menu = await readLinux('overlay/overlaymenu.cpp')
    const spec = await readUiSpec()
    // 权限与授权… is macOS-only ("平台需要时" in the shared spec); the Linux menu from
    // the task contract is: 状态 / 引擎 / 最近错误 / state actions / 打开设置… /
    // 隐藏|显示麦克风悬浮窗 / 打开配置目录 / 退出.
    const linuxItems = [
      spec.menu.items.openSettings,
      spec.menu.items.toggleFloatingMicHide,
      spec.menu.items.toggleFloatingMicShow,
      spec.menu.items.openConfigDir,
      spec.menu.items.quit,
    ]
    for (const label of linuxItems) {
      expect(menu, `menu is missing "${label}"`).toContain(label)
    }
    expect(menu).toContain('状态：')
    expect(menu).toContain('引擎：')
    expect(menu).toContain('最近错误：')
    expect(menu).toContain('disabled')
  })

  it('uses the spec status HUD colours, metrics and accents', async () => {
    const hud = await readLinux('overlay/overlayhudwindow.cpp')
    const spec = await readUiSpec()
    expect(hud).toContain(qtBytes(spec.statusHud.bg))
    expect(hud).toContain(qtBytes(spec.statusHud.border))
    expect(hud).toContain(String(spec.statusHud.cornerRadius))
    expect(hud).toContain(String(spec.statusHud.minWidth))
    expect(hud).toContain(String(spec.statusHud.maxWidth))
    for (const [state, tokens] of Object.entries(spec.statusHud.states)) {
      expect(hud, `status HUD is missing the ${state} accent`).toContain(qtBytes(tokens.accent))
    }
  })

  it('paints the floating mic with the 28% squircle and every state colour', async () => {
    const painter = await readLinux('overlay/iconpainter.cpp')
    const spec = await readUiSpec()
    expect(painter).toContain('0.28')
    expect(painter).not.toContain('0.41')
    for (const [state, tokens] of Object.entries(spec.floatingMic.states)) {
      expect(painter, `floating mic is missing the ${state} background`).toContain(qtBytes(tokens.bg))
      expect(painter, `floating mic is missing the ${state} opacity`).toContain(tokens.opacity.toFixed(2))
    }
  })
})

describe('Linux overlay HUD and tray menu regressions', () => {
  it('does not let dismissIdle swallow a non-preserved idle', async () => {
    const hud = await readLinux('overlay/overlayhudwindow.cpp')
    const start = hud.indexOf('void OverlayHudWindow::dismissIdle')
    expect(start, 'dismissIdle must exist').toBeGreaterThan(-1)
    const body = hud.slice(start, hud.indexOf('void OverlayHudWindow::hideHud'))
    // The original body returned on any active error, so preserveError=false never
    // closed the card; only the preserved branch may return early.
    expect(body).toContain('if (preserveError && errorActive_) return;')
    expect(body).not.toMatch(/if\s*\(preserveError[^)]*\)\s*return;\s*if\s*\(errorActive_\)\s*return;/)
    expect(body).toContain('errorActive_ = false;')
    expect(body).toContain('hideHud();')
  })

  it('clears the transient error on every live state and keeps preserveError', async () => {
    const main = await readLinux('overlay/main.cpp')
    // A new utterance inside the 5 s window must drop the stale error state.
    expect(main).toContain('clearError();')
    expect(main).toContain('preserveError && errorActive')
    // The tray menu must expose the same state actions as the floating menu.
    const refresh = main.slice(main.indexOf('refreshMenu = [&]()'), main.indexOf('auto updateUi'))
    expect(refresh).toContain('makeMenuContext(true)')
  })
})

describe('Linux packaging declares the real dependencies', () => {
  const dependencies = async (): Promise<{ depends: string; optdepends: string; makedepends: string; whole: string }> => {
    const whole = await readLinux('PKGBUILD')
    const line = (name: string): string => {
      const block = whole.split(`${name}=(`)[1] ?? ''
      return block.split(')')[0] ?? ''
    }
    return { depends: line('depends'), optdepends: line('optdepends'), makedepends: line('makedepends'), whole }
  }

  it('moves the header-only nlohmann-json into makedepends', async () => {
    const { depends, makedepends } = await dependencies()
    expect(makedepends).toContain('nlohmann-json')
    expect(depends).not.toContain('nlohmann-json')
  })

  it('declares xdg-utils and libnotify at runtime, drops the python dependency and keeps optional backends', async () => {
    const { depends, optdepends } = await dependencies()
    for (const name of ['xdg-utils', 'libnotify']) {
      expect(depends, `depends is missing ${name}`).toContain(name)
    }
    expect(depends, 'python must not be a hard runtime dependency').not.toContain('python')
    for (const name of ['pipewire', 'pulseaudio', 'alsa-utils', 'ibus', 'python', 'layer-shell-qt']) {
      expect(optdepends, `optdepends is missing ${name}`).toContain(name)
    }
  })

  it('drops the removed zenity/kdialog helpers', async () => {
    const { whole } = await dependencies()
    expect(whole).not.toContain('zenity')
    expect(whole).not.toContain('kdialog')
  })
})

describe('Linux build wiring keeps LayerShellQt optional', () => {
  it('compiles the HUD and gates LayerShellQt behind HAVE_LAYERSHELLQT', async () => {
    const cmake = await readLinux('CMakeLists.txt')
    const overlayWindow = await readLinux('overlay/overlaywindow.cpp')
    expect(cmake).toContain('overlay/overlayhudwindow.cpp')
    expect(cmake).toMatch(/find_package\(LayerShellQt\s+QUIET\)/)
    expect(cmake).toContain('HAVE_LAYERSHELLQT')
    expect(overlayWindow).toContain('HAVE_LAYERSHELLQT')
  })

  it('loads the addon eagerly and keeps the single ExternalOption settings entry', async () => {
    const conf = await readLinux('data/dshspeechime.conf')
    const addon = await readLinux('src/addon.cpp')
    expect(conf).toMatch(/^OnDemand=False$/m)
    expect(addon).toContain('ExternalOption')
    expect(addon).not.toContain('writeSettingsFromConfig')
  })
})

describe('Linux shells launch the native Rust helper', () => {
  it('spawns dsh-speech-ime-helper and points it at the installed engine', async () => {
    const addon = await readFile(join(linuxDir, 'src', 'addon.cpp'), 'utf8')
    expect(addon).toContain('dsh-speech-ime-helper')
    expect(addon).toContain('DSH_SPEECH_ENGINE_BIN')
    expect(addon).toContain('dsh-speech-engine')
    expect(addon).not.toContain('entry.js')
    expect(addon).not.toContain('node.exe')
    const overlay = await readFile(join(linuxDir, 'overlay', 'helperclient.cpp'), 'utf8')
    expect(overlay).toContain('DSH_SPEECH_ENGINE_BIN')
    expect(overlay).toContain('dsh-speech-engine')
    expect(overlay).not.toContain('entry.js')
  })
})

describe('recording state survives queued transcript commits', () => {
  it('keeps the fcitx5 addon recording state when a queued commit arrives', async () => {
    const addon = await readFile(join(linuxDir, 'src', 'addon.cpp'), 'utf8')
    const start = addon.indexOf('if (type == "commit") {')
    const end = addon.indexOf('if (type == "error") {', start)
    expect(start).toBeGreaterThan(-1)
    expect(end).toBeGreaterThan(start)
    const block = addon.slice(start, end)
    expect(block).toContain('state_ != "recording"')
    expect(block).toContain('state_ != "transcribing"')
  })

  it('keeps the IBus recording state when a queued commit arrives', async () => {
    const engine = await readLinux('ibus/dsh_speech_ime.py')
    const start = engine.indexOf('elif kind == "commit":')
    const end = engine.indexOf('elif kind == "error":', start)
    expect(start).toBeGreaterThan(-1)
    expect(end).toBeGreaterThan(start)
    const block = engine.slice(start, end)
    expect(block).toContain('"recording"')
    expect(block).toContain('"transcribing"')
    expect(block).toContain('if self._state not in ("recording", "transcribing"):')
  })
})
