/** The settings page exposes one primary save button for both configuration sections. */
import { describe, expect, it } from 'vitest'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

const settingsDir = join(import.meta.dirname, '..', 'ime', 'settings-web')

describe('unified settings page save', () => {
  it('keeps only the footer primary save button', async () => {
    const html = await readFile(join(settingsDir, 'index.html'), 'utf8')
    const buttons = [...html.matchAll(/<button\b[^>]*\bid="([^"]+)"[^>]*>/g)].map(match => ({ id: match[1], tag: match[0] }))
    expect(buttons.filter(button => button.id === 'save')).toHaveLength(1)
    expect(buttons.some(button => button.id === 'ime-save')).toBe(false)
    expect(buttons.filter(button => /\bclass="[^"]*\bprimary\b/.test(button.tag)).map(button => button.id)).toEqual(['save'])
    expect(html).not.toContain('保存语音输入设置')
    expect(html).not.toContain('ime-save-status')
  })

  it('labels the floating microphone size for both Windows and Linux', async () => {
    const html = await readFile(join(settingsDir, 'index.html'), 'utf8')
    expect(html).toContain('悬浮球大小（Windows / Linux / macOS）')
    expect(html).not.toContain('悬浮球大小（仅 Windows）')
  })

  it('wires the single save handler to both remote and IME settings endpoints', async () => {
    const app = await readFile(join(settingsDir, 'app.js'), 'utf8')
    expect(app).not.toContain('ime-save')
    expect(app).not.toContain('saveImeSettings')
    expect(app).toContain("qs('save').onclick = () => { void save() }")
    const saveBody = app.match(/async function save\(\) \{[\s\S]*?\n\}/)?.[0] ?? ''
    expect(saveBody).toContain("'/api/remote'")
    expect(saveBody).toContain("'/api/ime-settings'")
    expect(saveBody).toContain('failures.join')
  })

  it('offers click-to-record hotkey binding with platform labels and a conflict hint', async () => {
    const html = await readFile(join(settingsDir, 'index.html'), 'utf8')
    expect(html).toContain('id="ime-hotkey-record"')
    expect(html).toContain('type="button"')
    expect(html).toContain('id="ime-hotkey-warning"')
    const app = await readFile(join(settingsDir, 'app.js'), 'utf8')
    expect(app).toContain("qs('ime-hotkey-record')")
    expect(app).toContain('function startImeHotkeyRecording')
    expect(app).toContain('function platformHotkeyText')
    expect(app).toContain('imeView?.hotkeyConflict')
    expect(app).toContain('isModifierKeyCode')
  })
})
