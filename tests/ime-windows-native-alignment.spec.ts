/**
 * Contract tests for the Windows native IME shell (G001-T03, W-01..W-11).
 *
 * The acceptance referee under .tasks/G001-three-platform-ime-alignment/G001-T03-* proves that the
 * required statements exist in the sources. This suite proves the cross-file contracts the referee
 * does not cover: the JSON protocol decoder, the embedded Per-Monitor DPI manifest, the installer's
 * privilege/uninstall flags, and that every colour and metric in ime/shared/ui-spec.json really is
 * baked into the GDI+ renderer. The host has no MSVC or wineg++, so a structural C++ sanity check
 * stands in for a real compile; the native build still has to run on a Windows host.
 */
import { describe, expect, it } from 'vitest'
import { existsSync, readFileSync } from 'node:fs'

interface FloatingMicStateSpec {
  readonly bg: string
  readonly opacity: number
}

interface UiSpec {
  readonly floatingMic: {
    readonly cornerRadiusRatio: number
    readonly sizeMin: number
    readonly sizeMax: number
    readonly sizeDefault: number
    readonly edgeMargin: number
    readonly dragThresholdPx: number
    readonly states: Readonly<Record<string, FloatingMicStateSpec>>
  }
  readonly statusHud: {
    readonly bg: string
    readonly bgAlpha: number
    readonly border: string
    readonly borderAlpha: number
    readonly borderWidth: number
    readonly cornerRadius: number
    readonly paddingY: number
    readonly paddingX: number
    readonly minWidth: number
    readonly maxWidth: number
    readonly errorDisplayMs: number
    readonly states: Readonly<Record<string, { readonly accent: string }>>
  }
}

const repoFile = (relativePath: string): string => readFileSync(new URL('../' + relativePath, import.meta.url), 'utf8')
const repoHas = (relativePath: string): boolean => existsSync(new URL('../' + relativePath, import.meta.url))

const traySource = repoFile('ime/windows/src/tray-helper.cpp')
const tsfSource = repoFile('ime/windows/tsf/tsf-service.cpp')
const appResource = repoFile('ime/windows/app.rc')
const manifest = repoFile('ime/windows/app.manifest')
const installer = repoFile('ime/windows/installer.iss')
const cmake = repoFile('ime/windows/CMakeLists.txt')
const compileCheck = repoFile('ime/windows/compile-check.sh')
const uiSpec = JSON.parse(repoFile('ime/shared/ui-spec.json')) as UiSpec

/** Slice a source region between two marker strings; fails loudly when a marker disappears. */
const sliceBetween = (source: string, start: string, end: string): string => {
  const from = source.indexOf(start)
  expect(from, 'missing start marker: ' + start).toBeGreaterThanOrEqual(0)
  const to = source.indexOf(end, from + start.length)
  expect(to, 'missing end marker: ' + end).toBeGreaterThan(from)
  return source.slice(from, to)
}

/** Read "constexpr <type> <name> = <number>;" out of the tray source. */
const constantValue = (name: string): number => {
  const pattern = new RegExp('constexpr\\s+\\w+\\s+' + name + '\\s*=\\s*(-?[0-9.]+)f?;')
  const match = pattern.exec(traySource)
  expect(match, 'missing constant ' + name).not.toBeNull()
  return Number(match === null ? Number.NaN : match[1])
}

const hexToRgb = (hex: string): number[] => {
  const value = hex.replace('#', '')
  return [parseInt(value.slice(0, 2), 16), parseInt(value.slice(2, 4), 16), parseInt(value.slice(4, 6), 16)]
}

/** The GDI+ renderer spells colours as "r, g, b" triples; require that exact separator form. */
const hasRgbTriple = (source: string, rgb: readonly number[]): boolean =>
  source.includes(String(rgb[0]) + ', ' + String(rgb[1]) + ', ' + String(rgb[2]))

const section = (source: string, name: string): string => {
  const start = source.indexOf('[' + name + ']')
  expect(start, 'missing installer section [' + name + ']').toBeGreaterThanOrEqual(0)
  const next = source.indexOf('\n[', start + name.length + 2)
  return next === -1 ? source.slice(start) : source.slice(start, next)
}

/** Strip C/C++ comments and string/character literals so delimiter counting sees code only. */
const stripCpp = (source: string): string => {
  let out = ''
  let index = 0
  while (index < source.length) {
    const ch = source[index]
    const next = source[index + 1]
    if (ch === '/' && next === '/') {
      while (index < source.length && source[index] !== '\n') index += 1
      continue
    }
    if (ch === '/' && next === '*') {
      index += 2
      while (index < source.length && !(source[index] === '*' && source[index + 1] === '/')) index += 1
      index += 2
      continue
    }
    if (ch === '"' || ch === "'") {
      const quote = ch
      index += 1
      while (index < source.length) {
        if (source[index] === '\\') {
          index += 2
          continue
        }
        if (source[index] === quote) {
          index += 1
          break
        }
        index += 1
      }
      out += ' '
      continue
    }
    out += ch
    index += 1
  }
  return out
}

/**
 * Delimiters must nest and close in order. This is exactly the class of mistake a host without a
 * compiler would otherwise discover only on Windows (a stray brace in a 1900-line rewrite).
 */
const assertBalancedDelimiters = (source: string, label: string): void => {
  const pairs: Record<string, string> = { ')': '(', ']': '[', '}': '{' }
  const stack: string[] = []
  for (const ch of stripCpp(source)) {
    if (ch === '(' || ch === '[' || ch === '{') {
      stack.push(ch)
      continue
    }
    const expected = pairs[ch]
    if (expected === undefined) continue
    const open = stack.pop()
    if (open !== expected) {
      throw new Error(label + ': expected "' + expected + '" before "' + ch + '", found "' + String(open) + '"')
    }
  }
  if (stack.length !== 0) {
    throw new Error(label + ': unclosed "' + String(stack[stack.length - 1]) + '"')
  }
}

/** Minimal well-formedness check for the single-root manifest document (no XML library is allowed). */
const assertWellFormedXml = (xml: string, label: string): void => {
  const stack: string[] = []
  let roots = 0
  let index = 0
  while (index < xml.length) {
    const lt = xml.indexOf('<', index)
    if (lt === -1) break
    if (xml.startsWith('<!--', lt)) {
      const end = xml.indexOf('-->', lt)
      if (end === -1) throw new Error(label + ': unterminated XML comment')
      index = end + 3
      continue
    }
    if (xml.startsWith('<?', lt)) {
      const end = xml.indexOf('?>', lt)
      if (end === -1) throw new Error(label + ': unterminated XML declaration')
      index = end + 2
      continue
    }
    let cursor = lt + 1
    let closing = false
    if (xml[cursor] === '/') {
      closing = true
      cursor += 1
    }
    const nameStart = cursor
    while (cursor < xml.length && /[A-Za-z0-9_:.\-]/.test(xml[cursor] ?? '')) cursor += 1
    const name = xml.slice(nameStart, cursor)
    if (name.length === 0) throw new Error(label + ': malformed tag at offset ' + String(lt))
    let quote = ''
    let selfClosing = false
    let closed = false
    while (cursor < xml.length) {
      const ch = xml[cursor] ?? ''
      if (quote !== '') {
        if (ch === quote) quote = ''
      } else if (ch === '"' || ch === "'") {
        quote = ch
      } else if (ch === '>') {
        selfClosing = xml[cursor - 1] === '/'
        closed = true
        break
      }
      cursor += 1
    }
    if (!closed) throw new Error(label + ': unterminated tag <' + name + '>')
    index = cursor + 1
    if (closing) {
      const open = stack.pop()
      if (open !== name) {
        throw new Error(label + ': mismatched tags, </' + name + '> closes <' + String(open) + '>')
      }
    } else if (!selfClosing) {
      if (stack.length === 0) roots += 1
      stack.push(name)
    } else if (stack.length === 0) {
      roots += 1
    }
  }
  if (stack.length !== 0) throw new Error(label + ': unclosed <' + String(stack[stack.length - 1]) + '>')
  if (roots !== 1) throw new Error(label + ': expected exactly one root element, found ' + String(roots))
}

describe('Windows protocol JSON contract', () => {
  it('recombines a UTF-16 surrogate pair instead of decoding each half separately', () => {
    const decode = sliceBetween(traySource, "case 'u': {", "default: out.push_back(escaped)")
    expect(decode).toContain('0xD800')
    expect(decode).toContain('0xDBFF')
    expect(decode).toContain('0xDC00')
    expect(decode).toContain('0xDFFF')
    // The low half is appended to the same wide string, and the cursor steps over the second
    // escape only after it has been validated as a low surrogate.
    expect(decode).toContain('combined.push_back(static_cast<wchar_t>(low))')
    expect(decode).toContain('cursor += 6')
    expect(decode).toContain("line[cursor] == '\\\\'")
  })

  it('handles every JSON string escape the helper can emit', () => {
    const decode = sliceBetween(traySource, 'std::string jsonString(', 'bool jsonNumber(')
    expect(decode).toContain("case 'n':")
    expect(decode).toContain("case 'r':")
    expect(decode).toContain("case 't':")
    expect(decode).toContain("case '\"':")
    expect(decode).toContain("case '\\\\':")
    expect(decode).toContain("case '/':")
    expect(decode).toContain("case 'u': {")
  })

  it('collapses CRLF so a transcript line break types exactly one Enter', () => {
    const body = sliceBetween(traySource, 'void sendUnicodeText(', 'std::string jsonString(')
    expect(body).toContain("text[index + 1] == L'\\n'")
    expect(body).toContain('++index;')
    // One Enter emission only: the old loop sent WM_KEYDOWN for both halves of CRLF.
    expect((body.match(/sendKeyTap\(VK_RETURN\)/g) ?? []).length).toBe(1)
  })

  it('never swallows a modified Enter/Escape while a preview is pending', () => {
    expect(traySource).toMatch(
      /plainKey && \(event->vkCode == VK_RETURN \|\| event->vkCode == VK_ESCAPE\)/,
    )
    expect(traySource).toContain('(GetAsyncKeyState(VK_MENU) & 0x8000) == 0')
  })

  it('reuses a live helper and launches the native helper executable', () => {
    const body = sliceBetween(traySource, 'void startHelper(', 'void superviseHelper()')
    const wait = body.indexOf('WaitNamedPipeW(kPipeName, 50)')
    const spawn = body.indexOf('CreateProcessW(')
    expect(wait).toBeGreaterThanOrEqual(0)
    expect(spawn).toBeGreaterThan(wait)
    // A mutable std::wstring buffer, never a cast-away const literal.
    expect(body).toContain('command.data()')
    expect(body).not.toContain('const_cast')
    expect(body).toContain('dsh-speech-ime-helper.exe')
    expect(body).toContain('dsh-speech-engine.exe')
    expect(body).toContain('DSH_SPEECH_ENGINE_BIN')
    expect(body).not.toContain('node.exe')
    expect(body).not.toContain('entry.js')
    expect(body).not.toContain('wasapi-recorder.exe')
  })

  it('records through the in-process Rust WASAPI backend', () => {
    const wasapi = repoFile('rust/crates/ime-helper/src/wasapi.rs')
    expect(wasapi).toContain('EnumAudioEndpoints')
    expect(wasapi).toContain('IAudioCaptureClient')
    expect(wasapi).toContain('--device')
    expect(repoHas('ime/windows/src/wasapi-recorder.cpp')).toBe(false)
    expect(repoHas('ime/windows/src/install-cleanup.cpp')).toBe(false)
  })
})

describe('Windows HUD caret anchoring', () => {
  it('refreshes UIA snapshots proactively without expiring same-window cache to mouse', () => {
    expect(traySource).not.toContain('kUiaSnapshotMaxAgeMs')
    const snapshot = sliceBetween(traySource, 'bool uiaSnapshotForWindow(', 'bool snapshotIntersectsWindow(')
    expect(snapshot).toContain('gUiaSnapshot.hasRect')
    expect(snapshot).toContain('gUiaSnapshot.foregroundHwnd != foreground')
    expect(snapshot).toContain('gUiaSnapshot.foregroundPid != pid')
    expect(snapshot).not.toContain('GetTickCount64()')

    const anchor = sliceBetween(traySource, 'CaretAnchor caretAnchorPoint()', 'struct HudContent')
    const hitIndex = anchor.indexOf('uiaSnapshotForWindow(foreground, processId')
    const refreshIndex = anchor.indexOf('requestCaretUpdate(foreground, processId)', hitIndex)
    const waitIndex = anchor.indexOf('anchor.holdPrevious = true')
    expect(hitIndex).toBeGreaterThanOrEqual(0)
    expect(refreshIndex).toBeGreaterThan(hitIndex)
    expect(waitIndex).toBeGreaterThan(refreshIndex)
    expect(anchor).toContain('anchor.deferShow = true')
  })

  it('binds UIA worker results to the foreground window and never downgrades TextCaret to ElementBox', () => {
    const patterns = sliceBetween(traySource, 'bool caretRectFromPatterns(', 'bool uiaElementMatchesTarget(')
    expect(patterns).toContain('UiaCaretQuality::TextCaret')
    expect(patterns).toContain('UiaCaretQuality::ElementBox')

    const worker = sliceBetween(traySource, 'bool uiaElementMatchesTarget(', 'void requestCaretUpdate(')
    expect(worker).toContain('GetForegroundWindow() == target.hwnd')
    expect(worker).toContain('uiaElementMatchesTarget(focused, target.hwnd, target.pid)')
    expect(worker).toContain('gUiaSnapshot.quality != UiaCaretQuality::TextCaret')
    expect(worker).toContain('PostMessageW(gWindow, kCaretReadyMessage, 0, 0)')
    expect(worker).toContain('gUiaLastCompleted')

    const windowProc = sliceBetween(traySource, 'LRESULT CALLBACK windowProc(', 'int WINAPI wWinMain(')
    expect(windowProc).toContain('message == kCaretReadyMessage')
  })

  it('presents the layered HUD before showing it and bridges first-show/window-switch frames', () => {
    const update = sliceBetween(traySource, 'void updatePreviewWindow()', 'std::wstring executableDirectory()')
    expect(update).toContain('if (anchor.deferShow) return;')
    expect(update).toContain('anchor.holdPrevious && gHudLastRenderValid')
    const presentIndex = update.indexOf('presentLayeredWindow(gHudWindow, surface.dc, x, y, width, height)')
    const showIndex = update.indexOf('ShowWindow(gHudWindow, SW_SHOWNOACTIVATE)', presentIndex)
    expect(presentIndex).toBeGreaterThanOrEqual(0)
    expect(showIndex).toBeGreaterThan(presentIndex)
  })
})

describe('Per-Monitor DPI v2 manifest', () => {
  it('is well-formed XML with a PerMonitorV2 DPI awareness declaration', () => {
    expect(() => assertWellFormedXml(manifest, 'app.manifest')).not.toThrow()
    expect(manifest).toContain('manifestVersion="1.0"')
    expect(manifest).toContain('true/pm')
    expect(manifest).toMatch(/dpiAwareness[^>]*>PerMonitorV2/)
    expect(manifest).toContain('asInvoker')
  })

  it('declares a legal four-part assembly version', () => {
    // A placeholder or a two-part version makes the SxS loader reject the manifest with error
    // 14001, i.e. the tray would not start at all on Windows.
    expect(manifest).toMatch(/<assemblyIdentity[^>]*\sversion="[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+"/)
  })

  it('is embedded into the executable through app.rc', () => {
    expect(appResource).toMatch(/CREATEPROCESS_MANIFEST_RESOURCE_ID\s+RT_MANIFEST\s+"app\.manifest"/)
    expect(appResource).toContain('#define RT_MANIFEST 24')
    expect(appResource).toContain('#define CREATEPROCESS_MANIFEST_RESOURCE_ID 1')
  })

  it('rejects malformed or multiple-root manifests (bad-sample reverse proof)', () => {
    expect(() => assertWellFormedXml('<assembly><dpi></assembly>', 'bad')).toThrow(/mismatched tags/)
    expect(() => assertWellFormedXml('<assembly>', 'bad')).toThrow(/unclosed/)
    expect(() => assertWellFormedXml('<a/><b/>', 'bad')).toThrow(/exactly one root/)
  })
})

describe('installer privileges and uninstall safety', () => {
  it('launches the tray as the original user with the settings shortcut', () => {
    const run = section(installer, 'Run')
    const trayLine = run.split('\n').find((line) => line.includes('dsh-speech-ime-windows.exe'))
    expect(trayLine, 'installer [Run] must start the tray').toBeDefined()
    expect(trayLine ?? '').toContain('runasoriginaluser')
    expect(trayLine ?? '').toContain('postinstall')
    const icons = section(installer, 'Icons')
    const settingsLine = icons.split('\n').find((line) => line.includes('DSH'))
    expect(settingsLine ?? '').toContain('--open-settings')
    expect(settingsLine ?? '').toContain('dsh-speech-ime-windows.exe')
    // No icon entry may launch node.exe again: its console subsystem flashed a black window.
    const iconEntries = icons.split('\n').filter((line) => !line.trimStart().startsWith(';'))
    expect(iconEntries.join('\n')).not.toContain('node.exe')
  })

  it('stops only its own processes via stop-self on uninstall and removes legacy hashed TSF DLLs', () => {
    const uninstall = section(installer, 'UninstallRun')
    const stopLine = uninstall.split('\n').find((line) => line.includes('dsh-speech-ime-helper.exe'))
    expect(stopLine ?? '').toContain('stop-self')
    expect(stopLine ?? '').toContain('--app-dir')
    expect(stopLine ?? '').toContain('waituntilterminated')
    expect(stopLine ?? '').toContain('skipifdoesntexist')
    expect(installer.toLowerCase()).not.toContain('taskkill')
    expect(installer).not.toContain('dsh-speech-ime-install-cleanup.exe')
    expect(installer).not.toContain('ExtractTemporaryFile')
    expect(installer).toContain('SolidCompression=no')
    // Restart Manager must never touch unrelated applications (DeepSeek Harness included).
    expect(installer).toContain('CloseApplications=no')
    expect(installer).toContain('RestartApplications=no')
    const code = section(installer, 'Code')
    expect(code).toContain('FileExists')
    expect(code).toContain('stop-self --app-dir')
    const deletes = section(installer, 'UninstallDelete')
    expect(deletes).toContain('{app}\\dsh-speech-ime-tsf-*.dll')
  })

  it('opens the settings page without spawning a console window', () => {
    const main = sliceBetween(traySource, 'int WINAPI wWinMain(', 'const std::wstring directory = executableDirectory();')
    const settings = main.indexOf('--open-settings')
    const mutex = main.indexOf('CreateMutexW')
    expect(settings).toBeGreaterThanOrEqual(0)
    // --open-settings must short-circuit before the single-instance mutex, or it counts as a
    // second tray instance and silently does nothing.
    expect(mutex).toBeGreaterThan(settings)
  })
})

describe('GDI+ rendering follows ime/shared/ui-spec.json', () => {
  it('uses the squircle ratio and the six floating microphone colours and alphas', () => {
    expect(constantValue('kMicCornerRadiusRatio')).toBe(uiSpec.floatingMic.cornerRadiusRatio)
    expect(constantValue('kMicSizeMin')).toBe(uiSpec.floatingMic.sizeMin)
    expect(constantValue('kMicSizeMax')).toBe(uiSpec.floatingMic.sizeMax)
    expect(constantValue('kMicSizeDefault')).toBe(uiSpec.floatingMic.sizeDefault)
    expect(constantValue('kMicEdgeMargin')).toBe(uiSpec.floatingMic.edgeMargin)
    expect(constantValue('kMicDragThresholdPx')).toBe(uiSpec.floatingMic.dragThresholdPx)
    for (const state of Object.values(uiSpec.floatingMic.states)) {
      expect(hasRgbTriple(traySource, hexToRgb(state.bg)), 'missing colour ' + state.bg).toBe(true)
      expect(traySource).toContain(state.opacity.toFixed(2) + 'f')
    }
    expect(traySource).not.toContain('CreateRoundRectRgn')
  })

  it('draws the HUD card with the spec geometry, opacity and accent colours', () => {
    expect(constantValue('kHudCornerRadius')).toBe(uiSpec.statusHud.cornerRadius)
    expect(constantValue('kHudPaddingX')).toBe(uiSpec.statusHud.paddingX)
    expect(constantValue('kHudPaddingY')).toBe(uiSpec.statusHud.paddingY)
    expect(constantValue('kHudMinWidth')).toBe(uiSpec.statusHud.minWidth)
    expect(constantValue('kHudMaxWidth')).toBe(uiSpec.statusHud.maxWidth)
    expect(constantValue('kHudBorderWidth')).toBe(uiSpec.statusHud.borderWidth)
    expect(constantValue('kErrorDisplayMs')).toBe(uiSpec.statusHud.errorDisplayMs)
    const bgAlpha = Math.round(uiSpec.statusHud.bgAlpha * 255)
    const borderAlpha = Math.round(uiSpec.statusHud.borderAlpha * 255)
    const bg = hexToRgb(uiSpec.statusHud.bg)
    expect(traySource).toContain('Gdiplus::Color(' + String(bgAlpha) + ', ' + String(bg[0]) + ', ' + String(bg[1]) + ', ' + String(bg[2]) + ')')
    expect(traySource).toContain('Gdiplus::Color(' + String(borderAlpha) + ', 255, 255, 255)')
    for (const state of Object.values(uiSpec.statusHud.states)) {
      expect(hasRgbTriple(traySource, hexToRgb(state.accent)), 'missing accent ' + state.accent).toBe(true)
    }
  })

  it('presents both windows through UpdateLayeredWindow with real click-through HUD', () => {
    expect(traySource).toContain('#include <gdiplus.h>')
    expect(traySource).toContain('UpdateLayeredWindow(')
    expect(traySource).toMatch(/WS_EX_LAYERED[^;]*WS_EX_TRANSPARENT[^;]*WS_EX_TOPMOST/)
    expect(traySource).toMatch(/WS_EX_LAYERED \| WS_EX_TOPMOST \| WS_EX_TOOLWINDOW \| WS_EX_NOACTIVATE/)
    // Every Shell_NotifyIconW call lives behind the UI thread; the pipe reader only posts messages.
    const reader = sliceBetween(traySource, 'void pipeReader()', 'LRESULT CALLBACK keyboardHook(')
    expect(reader).not.toContain('Shell_NotifyIconW')
    expect(traySource).toContain('TaskbarCreated')
  })

  it('clears the stale error window as soon as a new utterance starts', () => {
    // micVisualFor() and buildHudContent() both rank errorActive first, so an error window that
    // outlived its cause pinned the button orange and the card on "语音输入失败" for the whole
    // retry. Every active state must therefore drop gErrorUntil.
    const handler = sliceBetween(traySource, 'if (type == "state") {', 'if (type == "preview") {')
    const activeBlock = /const bool activeState = ([\s\S]{0,240})if \(activeState\) gErrorUntil = 0;/.exec(handler)
    expect(activeBlock, 'active states must clear gErrorUntil').not.toBeNull()
    const condition = activeBlock === null ? '' : activeBlock[1]
    for (const state of ['recording', 'transcribing', 'preparing', 'loading', 'preview']) {
      expect(condition).toContain('state == "' + state + '"')
    }
    // A finished transcript also ends the error window, even if no idle event follows it.
    const previewBranch = sliceBetween(traySource, 'if (type == "preview") {', 'if (type == "commit") {')
    expect(previewBranch).toContain('gErrorUntil = 0;')
    // The preserveError handshake itself must survive: idle + preserveError still keeps the card.
    expect(handler).toContain('preserveError && GetTickCount64() < gErrorUntil')
  })

  it('keeps the five-second error window and the preserveError handshake', () => {
    const handler = sliceBetween(traySource, 'if (type == "state") {', 'if (type == "preview") {')
    expect(handler).toContain('preserveError')
    expect(handler).toContain('gErrorUntil = 0')
    const errorBranch = sliceBetween(traySource, 'if (type == "error") {', 'void pipeReader()')
    expect(errorBranch).toContain('expiresMs')
    expect(errorBranch).toContain('gErrorUntil = GetTickCount64()')
  })
})

describe('Windows shell build parity (W-11)', () => {
  it('exposes min/max to <gdiplus.h> before that header is included', () => {
    // <gdiplustypes.h> uses unqualified min/max as soon as <gdiplus.h> pulls it in, while
    // NOMINMAX has already removed the macros. Declaring the using-declarations afterwards is an
    // MSVC/MinGW C3861 at compile time, so order is the contract here, not mere presence.
    const gdiplusInclude = traySource.indexOf('#include <gdiplus.h>')
    const algorithmInclude = traySource.indexOf('#include <algorithm>')
    const maxUsing = traySource.indexOf('using std::max;')
    const minUsing = traySource.indexOf('using std::min;')
    expect(gdiplusInclude).toBeGreaterThanOrEqual(0)
    expect(algorithmInclude).toBeGreaterThanOrEqual(0)
    expect(maxUsing).toBeGreaterThanOrEqual(0)
    expect(minUsing).toBeGreaterThanOrEqual(0)
    expect(algorithmInclude).toBeLessThan(gdiplusInclude)
    expect(maxUsing).toBeLessThan(gdiplusInclude)
    expect(minUsing).toBeLessThan(gdiplusInclude)
    // NOMINMAX alone is not enough: the Gdiplus-scope declarations must sit inside that namespace.
    const namespaceAt = traySource.lastIndexOf('namespace Gdiplus {', gdiplusInclude)
    expect(namespaceAt).toBeGreaterThanOrEqual(0)
    expect(namespaceAt).toBeLessThan(gdiplusInclude)
    // Windows 10 APIs (WM_DPICHANGED, GetTickCount64, CancelSynchronousIo) need this floor.
    expect(traySource).toContain('#define _WIN32_WINNT 0x0A00')
  })

  it('embeds the manifest exactly once (no CVT1100 duplicate RT_MANIFEST)', () => {
    const trayTarget = /add_executable\(dsh-speech-ime-windows[^)]*\)/.exec(cmake)
    expect(trayTarget, 'missing dsh-speech-ime-windows target').not.toBeNull()
    const sources = trayTarget === null ? '' : trayTarget[0]
    expect(sources).toContain('app.rc')
    // Listing app.manifest as a source makes MSVC add a second id-1 RT_MANIFEST next to the one
    // app.rc compiles, which fails the link with CVTRES CVT1100.
    expect(sources).not.toContain('app.manifest')
    expect(cmake).toMatch(/set_source_files_properties\(app\.rc[^)]*OBJECT_DEPENDS[^)]*app\.manifest/)
    expect(cmake).toMatch(/if\(MSVC\)[\s\S]{0,400}\/MANIFEST:NO/)
    expect(appResource).toMatch(/CREATEPROCESS_MANIFEST_RESOURCE_ID\s+RT_MANIFEST\s+"app\.manifest"/)
  })

  it('links the same system libraries from CMake and the Wine check script', () => {
    for (const library of ['user32', 'shell32', 'gdi32', 'gdiplus', 'advapi32', 'ole32', 'oleaut32', 'uuid']) {
      expect(cmake).toContain(library)
      expect(compileCheck).toContain('-l' + library)
    }
    expect(cmake).not.toMatch(/\bwinmm\b/)
    expect(compileCheck).not.toContain('-lwinmm')
    expect(cmake).not.toContain('wasapi-recorder')
    expect(cmake).not.toContain('install-cleanup')
    expect(compileCheck).not.toContain('wasapi-recorder')
    expect(compileCheck).not.toContain('install-cleanup')
    expect(cmake).toContain('version-tsf.rc')
    expect(cmake).toContain('version-remote.rc')
  })

  it('embeds PE VERSIONINFO resources into every C++ and Rust executable', () => {
    for (const name of ['ime/windows/app.rc', 'ime/windows/version-tsf.rc', 'ime/windows/version-remote.rc']) {
      const source = repoFile(name)
      expect(source, name + ' must carry VERSIONINFO').toContain('VERSIONINFO')
      for (const field of ['ProductName', 'FileDescription', 'FileVersion', 'LegalCopyright']) {
        expect(source, name + ' is missing ' + field).toContain(field)
      }
    }
    for (const name of ['rust/bins/dsh-speech-engine/build.rs', 'rust/bins/dsh-speech-ime-helper/build.rs']) {
      const source = repoFile(name)
      expect(source).toContain('VERSIONINFO')
      for (const field of ['ProductName', 'FileDescription', 'FileVersion', 'LegalCopyright']) {
        expect(source).toContain(field)
      }
      expect(source).toContain('rc.exe')
    }
  })

  it('sends shutdown before forcing the helper and unblocks the reader before joining', () => {
    expect(traySource).toContain('WaitForSingleObject(gHelperProcess.hProcess, 2000)')
    const cancel = traySource.indexOf('CancelSynchronousIo(gReaderThread)')
    const join = traySource.indexOf('reader.join()')
    expect(cancel).toBeGreaterThanOrEqual(0)
    expect(join).toBeGreaterThan(cancel)
  })

  it('keeps tryConnect from recursing through refreshFocus', () => {
    const connect = sliceBetween(tsfSource, 'void tryConnect()', 'void closePipe()')
    expect(connect).toContain('connecting_')
    const write = sliceBetween(tsfSource, 'void writeLine(const std::string &line)', 'void sendFocus(bool focused)')
    expect(write).not.toContain('tryConnect()')
    expect(tsfSource).toContain('context->SetSelection(ec, 1, &selection)')
    expect(tsfSource).toContain('0x13a016df')
    expect(tsfSource).toContain('0x25504fb4')
  })
})

describe('C++ structural sanity (no compiler on this host)', () => {
  it('balances every delimiter in the Windows sources', () => {
    assertBalancedDelimiters(traySource, 'tray-helper.cpp')
    assertBalancedDelimiters(tsfSource, 'tsf-service.cpp')
  })

  it('detects unbalanced code and literals (bad-sample reverse proof)', () => {
    expect(() => assertBalancedDelimiters('int main() { return (0; }', 'bad')).toThrow(/expected/)
    expect(() => assertBalancedDelimiters('int main() { return 0;', 'bad')).toThrow(/unclosed/)
    // Delimiters hidden inside comments and literals must not be counted.
    expect(() => assertBalancedDelimiters('// }\nconst char *s = "}"; /* ) */ int main() { return 0; }', 'ok')).not.toThrow()
  })
})

describe('TSF commit preserves a queued recording state', () => {
  it('keeps the invisible edit target while the next utterance is in flight', () => {
    const start = tsfSource.indexOf('} else if (type == "commit") {')
    const end = tsfSource.indexOf('void pollHelper()', start)
    expect(start).toBeGreaterThan(-1)
    expect(end).toBeGreaterThan(start)
    const block = tsfSource.slice(start, end)
    expect(block).toContain('state_ == "recording"')
    expect(block).toContain('state_ == "transcribing"')
    expect(block).toContain('ensureEmptyComposition()')
  })
})
