/* Unified DSH Voice IME & Remote settings page. Served strictly on 127.0.0.1. */
const token = new URLSearchParams(location.search).get('token') ?? ''

const KEY_LABELS = {
  power: '电源',
  up: '上',
  down: '下',
  left: '左',
  right: '右',
  ok: 'OK',
  back: '返回',
  home: 'Home',
  mute: '静音',
  volume_up: '音量 +',
  volume_down: '音量 −',
  youtube: 'YouTube',
  netflix: 'Netflix',
  input: '输入源',
  voice: '麦克风',
  ring: '方向环',
}

const HID_KEYS = [
  'power', 'up', 'down', 'left', 'right', 'ok', 'back', 'home', 'mute',
  'volume_up', 'volume_down', 'youtube', 'netflix', 'input',
]

const DEFAULT_ACTION_FOR_KEY = {
  up: { kind: 'shortcut', chord: 'ArrowUp' },
  down: { kind: 'shortcut', chord: 'ArrowDown' },
  left: { kind: 'shortcut', chord: 'ArrowLeft' },
  right: { kind: 'shortcut', chord: 'ArrowRight' },
  ok: { kind: 'shortcut', chord: 'Enter' },
  back: { kind: 'shortcut', chord: 'Backspace' },
  volume_up: { kind: 'media', media: 'volume-up' },
  volume_down: { kind: 'media', media: 'volume-down' },
  mute: { kind: 'media', media: 'mute' },
  youtube: { kind: 'shortcut', chord: 'Backspace' },
  netflix: { kind: 'shortcut', chord: 'Shift+Enter' },
}

const ACTION_LABELS = {
  shortcut: '快捷键组',
  launch: '打开应用 / URL',
  ime: '输入法内部动作',
  command: '执行命令 / 脚本',
  media: '媒体控制 / 音量',
}

const IME_LABELS = {
  'toggle-dictation': '切换系统麦克风听写',
  'cancel-dictation': '取消当前听写',
  'confirm-dictation': '确认预览文字',
  'prepare-provider': '准备当前语音模型',
  'open-settings': '打开语音输入法设置',
}

const MEDIA_LABELS = {
  'play-pause': '播放 / 暂停',
  next: '下一曲',
  previous: '上一曲',
  'volume-up': '音量 +',
  'volume-down': '音量 −',
  mute: '静音',
}

const VIEW = { width: 220, height: 520 }
const RING = { cx: 110, cy: 108, outer: 88, inner: 52, centre: 26 }
const BUTTONS = [
  { key: 'back', cx: 66, cy: 238, r: 25 },
  { key: 'voice', cx: 154, cy: 238, r: 25 },
  { key: 'home', cx: 66, cy: 300, r: 25 },
  { key: 'mute', cx: 154, cy: 300, r: 25 },
  { key: 'youtube', cx: 66, cy: 362, r: 25, label: 'YouTube' },
  { key: 'netflix', cx: 154, cy: 362, r: 25, label: 'NETFLIX' },
]
const BOTTOM = { cy: 428, r: 20, left: 62, right: 158 }
const ROCKER = { x: 210, top: 214, width: 9, height: 76 }
const ARROWS = [
  ['up', 110, 34, 'M110 26 L122 44 L98 44 Z'],
  ['down', 110, 182, 'M110 190 L122 172 L98 172 Z'],
  ['left', 36, 108, 'M28 108 L46 96 L46 120 Z'],
  ['right', 184, 108, 'M192 108 L174 96 L174 120 Z'],
]
const GLYPHS = {
  back: 'M9 -6 L0 0 L9 6 Z',
  home: 'M-8 1 L0 -7 L8 1 L8 7 L-8 7 Z',
  mute: 'M-8 -3 L-3 -3 L2 -7 L2 7 L-3 3 L-8 3 Z M4 -4 L9 4 M9 -4 L4 4',
  voice: 'M0 -6 A3 3 0 0 1 3 -3 L3 2 A3 3 0 0 1 -3 2 L-3 -3 A3 3 0 0 1 0 -6 Z M-6 2 A6 6 0 0 0 6 2',
  power: 'M0 -7 L0 -2 M-5 -4 A6 6 0 1 0 5 -4',
  input: 'M-7 -6 L-7 6 L7 6 L7 -6 L-7 -6 M-8 0 L2 0 M-1 -3 L2 0 L-1 3',
}

const qs = id => document.getElementById(id)

let state = null
let pending = null
let selectedKey = 'voice'
let dirty = false
let saving = false
let notice = ''
let fatal = ''
let capturingKey = null
let captureListener = null
let imeView = null
let imePending = null
let imeDirty = false
let imeHotkeyRecording = false
let imeHotkeyListener = null
let prepPollTimer = null
let lockConfirmName = null

function el(tag, props = {}, ...children) {
  const node = document.createElement(tag)
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue
    if (key === 'class') node.className = value
    else if (key === 'text') node.textContent = value
    else if (key === 'onclick' || key === 'onchange' || key === 'oninput') {
      node.addEventListener(key.slice(2), value)
    } else if (key === 'value') node.value = value
    else if (key === 'checked' || key === 'disabled' || key === 'hidden') node[key] = Boolean(value)
    else node.setAttribute(key, value === true ? '' : String(value))
  }
  for (const child of children.flat()) {
    if (child === undefined || child === null || child === false) continue
    node.append(child instanceof Node ? child : document.createTextNode(String(child)))
  }
  return node
}

function svg(tag, props = {}, ...children) {
  const NS = 'http://www.w3.org/2000/svg'
  const node = document.createElementNS(NS, tag)
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue
    if (key === 'onclick') node.addEventListener('click', value)
    else node.setAttribute(key, value === true ? '' : String(value))
  }
  for (const child of children.flat()) {
    if (child === undefined || child === null || child === false) continue
    node.append(child instanceof Node ? child : document.createTextNode(String(child)))
  }
  return node
}

function clone(value) {
  return JSON.parse(JSON.stringify(value))
}

async function api(path, options = {}) {
  const headers = { ...(options.headers ?? {}) }
  if (token.length > 0) headers['x-dsh-settings-token'] = token
  if (options.body !== undefined) headers['content-type'] = 'application/json'
  const response = await fetch(path, { ...options, headers, credentials: 'same-origin' })
  let data = null
  try {
    data = await response.json()
  } catch {
    // Non-JSON responses still surface their HTTP status below.
  }
  if (!response.ok) throw new Error(data?.error ?? `HTTP ${response.status}`)
  return data
}

function currentBinding(key) {
  return pending?.keys?.[key] ?? { takeover: false }
}

function setBinding(key, binding) {
  if (pending === null) return
  const hasAction = binding.action !== undefined
  if (!binding.takeover && !hasAction) delete pending.keys[key]
  else pending.keys[key] = binding
}

function markDirty() {
  dirty = true
  notice = ''
  render()
}

function touch() {
  dirty = true
  notice = ''
  updateSaveState()
}

function updateSaveState() {
  const button = qs('save')
  if (button === null) return
  button.disabled = saving || (!dirty && !imeDirty)
  button.textContent = saving ? '保存中…' : '保存设置'
  qs('save-status').textContent = notice
}

function showFatal(message) {
  fatal = message
  const box = qs('load-error')
  if (box !== null) {
    box.hidden = message === ''
    box.textContent = message
  }
}

function accessLabel(access) {
  switch (access?.state) {
    case 'ready':
      return '就绪'
    case 'needs':
      return '需要权限'
    case 'unsupported':
      return '不支持'
    case 'unknown':
      return '未知'
    default:
      return String(access?.state ?? '未知')
  }
}

function phaseLabel(phase) {
  switch (phase) {
    case 'ready':
      return '已就绪'
    case 'standby':
      return '已就绪（待机）'
    case 'checking':
      return '检查中…'
    case 'downloading':
      return '下载中…'
    case 'loading':
      return '加载 / 编译中…'
    case 'waking':
      return '唤醒中…'
    case 'cancelling':
      return '取消中…'
    case 'failed':
      return '准备失败'
    case 'unprepared':
    default:
      return '未准备'
  }
}

function isPreparingPhase(phase) {
  return phase === 'checking' || phase === 'downloading' || phase === 'loading' || phase === 'waking' || phase === 'cancelling'
}

function formatBytes(bytes) {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes <= 0) return ''
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`
  if (bytes >= 1e6) return `${(bytes / 1e6).toFixed(0)} MB`
  return `${Math.round(bytes / 1024)} KB`
}

function renderAccessPanel(target, title, access) {
  if (target === null) return
  target.replaceChildren()
  const head = el(
    'div',
    { class: 'access-head' },
    el('strong', {}, title),
    el('span', { class: `badge ${access?.state ?? 'unknown'}` }, accessLabel(access)),
  )
  target.append(head)
  if (access?.detail) target.append(el('p', { class: 'hint' }, access.detail))
  for (const step of access?.steps ?? []) {
    const block = el('div', { class: 'access-step' }, el('strong', {}, step.label))
    if (step.command) {
      block.append(el('pre', {}, step.command))
      const copy = el('button', {
        type: 'button',
        class: 'outline small',
        onclick: async () => {
          try {
            await navigator.clipboard.writeText(step.command)
            copy.textContent = '已复制'
            setTimeout(() => { copy.textContent = '复制命令' }, 1200)
          } catch {
            copy.textContent = '请手动复制'
          }
        },
      }, '复制命令')
      block.append(el('div', { class: 'row' }, copy))
    }
    if (step.file) {
      block.append(el('p', { class: 'hint' }, `${step.file.name}：${step.file.hint}`))
      if (typeof step.file.href === 'string' && step.file.href.startsWith('/')) {
        block.append(el('div', { class: 'row' },
          el('a', {
            class: 'outline small',
            href: step.file.href,
            download: step.file.name,
          }, '下载描述文件（.mobileconfig）')))
      }
    }
    target.append(block)
  }
}

function renderSystemDiagnostics() {
  const envBox = qs('env-diagnostics')
  if (envBox !== null) {
    envBox.replaceChildren()
    const diag = imeView?.diagnostics
    const recorders = diag?.recorders ?? {}
    const foundRecorders = Object.entries(recorders).filter(([, value]) => typeof value === 'string' && value.length > 0)
    const recorderReady = diag == null ? 'unknown' : (foundRecorders.length > 0 ? 'ready' : 'needs')
    envBox.append(el(
      'div',
      { class: 'access-head' },
      el('strong', {}, '本地录音与共享引擎环境'),
      el('span', { class: `badge ${recorderReady}` }, recorderReady === 'ready' ? '就绪' : recorderReady === 'needs' ? '缺少录音工具' : '未检测'),
    ))
    if (diag) {
      const recSummary = foundRecorders.length > 0
        ? foundRecorders.map(([k, v]) => `${k} (${v})`).join('；')
        : '未检测到录音后端（Linux 需要 pw-record/parecord/arecord，Windows 需要 wasapi-recorder.exe，macOS 需通过输入法应用启动）'
      envBox.append(el('p', { class: 'hint small' }, `平台：${diag.platform} · 共享数据目录：${diag.dataRoot}`))
      envBox.append(el('p', { class: 'hint small' }, `录音后端：${recSummary}`))
    } else {
      envBox.append(el('p', { class: 'hint small' }, '仅遥控器独立模式运行，未连接本地输入法诊断。'))
    }
  }
  renderAccessPanel(qs('system-keyboard-access'), '全局热键 / 辅助功能与按键注入权限', state?.keyboardAccess ?? { state: 'unknown' })
}

function renderMap() {
  const root = qs('remote-map')
  const styles = getComputedStyle(document.documentElement)
  const color = name => styles.getPropertyValue(name).trim()
  const body = color('--card')
  const edge = color('--line')
  const button = color('--bg')
  const ink = color('--text')
  const selected = color('--accent')
  const white = '#ffffff'
  const rootSvg = svg('svg', {
    viewBox: `0 0 ${VIEW.width} ${VIEW.height}`,
    role: 'group',
    'aria-label': '遥控器示意图',
  })

  const pick = key => () => {
    stopShortcutCapture()
    selectedKey = key
    render()
  }

  rootSvg.append(
    svg('rect', { x: 8, y: 8, width: 204, height: 504, rx: 102, fill: body, stroke: edge, 'stroke-width': 2 }),
    svg('circle', { cx: RING.cx, cy: RING.cy, r: RING.outer, fill: button, stroke: edge, 'stroke-width': 2 }),
    svg('circle', {
      cx: RING.cx,
      cy: RING.cy,
      r: RING.inner,
      fill: 'none',
      stroke: selectedKey === 'ring' ? selected : edge,
      'stroke-width': selectedKey === 'ring' ? 3 : 1.5,
      'data-key': 'ring',
      style: 'cursor:pointer',
      onclick: pick('ring'),
    }),
  )
  for (const [key, , , path] of ARROWS) {
    rootSvg.append(svg('path', {
      d: path,
      fill: selectedKey === key ? selected : ink,
      'data-key': key,
      style: 'cursor:pointer',
      onclick: pick(key),
    }))
  }
  rootSvg.append(svg('circle', {
    cx: RING.cx,
    cy: RING.cy,
    r: RING.centre,
    fill: button,
    stroke: selectedKey === 'ok' ? selected : edge,
    'stroke-width': selectedKey === 'ok' ? 3 : 1.5,
    'data-key': 'ok',
    style: 'cursor:pointer',
    onclick: pick('ok'),
  }))
  const addCircle = (key, cx, cy, r, fill) => {
    const group = svg('g', { 'data-key': key, style: 'cursor:pointer', onclick: pick(key) },
      svg('circle', {
        cx, cy, r,
        fill: fill ?? button,
        stroke: selectedKey === key ? selected : edge,
        'stroke-width': selectedKey === key ? 3 : 1.5,
      }))
    const glyph = GLYPHS[key]
    if (glyph) {
      group.append(svg('path', {
        d: glyph,
        transform: `translate(${cx} ${cy})`,
        fill: 'none',
        stroke: key === 'voice' ? white : ink,
        'stroke-width': 1.8,
        'stroke-linecap': 'round',
        'stroke-linejoin': 'round',
        style: 'pointer-events:none',
      }))
    }
    rootSvg.append(group)
  }
  for (const box of BUTTONS) {
    addCircle(box.key, box.cx, box.cy, box.r, box.key === 'voice' ? '#1f1f1f' : undefined)
    if (box.label) {
      rootSvg.append(svg('text', {
        x: box.cx,
        y: box.cy + 3,
        'font-size': box.label.length > 4 ? 7 : 9,
        'font-weight': 700,
        fill: box.key === 'voice' ? white : ink,
        'text-anchor': 'middle',
        style: 'pointer-events:none; user-select:none',
      }, box.label))
    }
  }
  addCircle('power', BOTTOM.left, BOTTOM.cy, BOTTOM.r)
  rootSvg.append(svg('rect', {
    x: BOTTOM.left + 26,
    y: BOTTOM.cy - 2,
    width: 44,
    height: 4,
    rx: 2,
    fill: edge,
  }))
  addCircle('input', BOTTOM.right, BOTTOM.cy, BOTTOM.r)
  for (const [key, y, height] of [['volume_up', ROCKER.top, ROCKER.height / 2], ['volume_down', ROCKER.top + ROCKER.height / 2, ROCKER.height / 2]]) {
    rootSvg.append(svg('rect', {
      x: ROCKER.x,
      y,
      width: ROCKER.width,
      height,
      rx: 4.5,
      fill: selectedKey === key ? selected : button,
      stroke: edge,
      'stroke-width': 1.5,
      'data-key': key,
      style: 'cursor:pointer',
      onclick: pick(key),
    }))
  }
  rootSvg.append(svg('text', {
    x: ROCKER.x + 4,
    y: ROCKER.top - 6,
    'font-size': 9,
    fill: edge,
    'text-anchor': 'middle',
  }, 'VOL'))
  root.replaceChildren(rootSvg)
}

function stopShortcutCapture() {
  if (captureListener !== null) window.removeEventListener('keydown', captureListener, true)
  captureListener = null
  capturingKey = null
}

function expressionFromEvent(event) {
  if (['ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight', 'AltLeft', 'AltRight', 'MetaLeft', 'MetaRight'].includes(event.code)) return null
  if (event.code === '') return null
  const tokens = []
  if (event.ctrlKey) tokens.push('Ctrl')
  if (event.altKey) tokens.push('Alt')
  if (event.shiftKey) tokens.push('Shift')
  if (event.metaKey) tokens.push('Meta')
  const code = event.code.startsWith('Key')
    ? event.code.slice(3)
    : event.code.startsWith('Digit')
      ? event.code.slice(5)
      : event.code
  tokens.push(code)
  return tokens.join('+')
}

function startShortcutCapture(key, action) {
  stopShortcutCapture()
  capturingKey = key
  captureListener = event => {
    if (event.code === 'Escape' && !event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey) {
      event.preventDefault()
      event.stopPropagation()
      stopShortcutCapture()
      render()
      return
    }
    const expression = expressionFromEvent(event)
    if (expression === null) return
    event.preventDefault()
    event.stopPropagation()
    action.chord = expression
    stopShortcutCapture()
    dirty = true
    notice = ''
    render()
  }
  window.addEventListener('keydown', captureListener, true)
  render()
}

function isModifierKeyCode(code) {
  return ['ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight', 'AltLeft', 'AltRight', 'MetaLeft', 'MetaRight'].includes(code)
}

function platformHotkeyText(expression) {
  const text = String(expression ?? '').trim()
  if (text === '') return ''
  if ((imeView?.platform ?? '') !== 'darwin') return text
  const modifiers = {
    ctrl: 'Control',
    control: 'Control',
    alt: 'Option',
    option: 'Option',
    shift: 'Shift',
    meta: 'Command',
    cmd: 'Command',
    command: 'Command',
    super: 'Command',
  }
  const parts = text.split('+').map(part => part.trim()).filter(part => part.length > 0)
  return parts.map((part, index) => (
    index === parts.length - 1 ? part : (modifiers[part.toLowerCase()] ?? part)
  )).join('+')
}

function updateImeHotkeyMeta() {
  const display = qs('ime-hotkey-display')
  const warning = qs('ime-hotkey-warning')
  if (display === null || warning === null || imePending === null) return
  const value = String(imePending.hotkey ?? '').trim()
  display.textContent = value === '' ? '' : `当前按键：${platformHotkeyText(value)}`
  const saved = String(imeView?.settings?.hotkey ?? '').trim()
  const conflict = imeView?.hotkeyConflict ?? null
  if (conflict !== null && value === saved) {
    warning.hidden = false
    warning.textContent = `快捷键冲突：macOS 当前把 ${platformHotkeyText(conflict.chord)} 用于「${conflict.name}」。请到 系统设置 → 键盘 → 键盘快捷键 → 输入源 取消该快捷键，保存后会自动生效。`
  } else {
    warning.hidden = true
    warning.textContent = ''
  }
}

function stopImeHotkeyRecording() {
  if (imeHotkeyListener !== null) window.removeEventListener('keydown', imeHotkeyListener, true)
  imeHotkeyListener = null
  if (imeHotkeyRecording) {
    imeHotkeyRecording = false
    renderImeSettings()
  }
}

function startImeHotkeyRecording() {
  if (imeHotkeyRecording) return
  imeHotkeyRecording = true
  notice = ''
  renderImeSettings()
  imeHotkeyListener = event => {
    if (isModifierKeyCode(event.code)) return
    if (event.code === 'Escape' && !event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey) {
      event.preventDefault()
      event.stopPropagation()
      stopImeHotkeyRecording()
      return
    }
    const hasModifier = event.ctrlKey || event.altKey || event.shiftKey || event.metaKey
    const isFunctionKey = /^F([1-9]|1[0-9]|2[0-4])$/.test(event.code)
    if (!hasModifier && !isFunctionKey) {
      event.preventDefault()
      event.stopPropagation()
      return
    }
    const expression = expressionFromEvent(event)
    if (expression === null) return
    event.preventDefault()
    event.stopPropagation()
    if (imePending === null) return
    imePending.hotkey = expression
    stopImeHotkeyRecording()
    markImeDirty()
  }
  window.addEventListener('keydown', imeHotkeyListener, true)
}

function defaultActionFor(key, kind) {
  const preferred = DEFAULT_ACTION_FOR_KEY[key]
  if (kind === 'shortcut') {
    return { kind, chord: preferred?.kind === 'shortcut' ? preferred.chord : 'Ctrl+Shift+Space' }
  }
  if (kind === 'media') {
    return { kind, media: preferred?.kind === 'media' ? preferred.media : 'play-pause' }
  }
  if (kind === 'launch') return { kind, target: '' }
  if (kind === 'ime') return { kind, command: 'open-settings' }
  if (kind === 'command') return { kind, command: '' }
  return null
}

function actionEditor(key, binding, action) {
  const wrap = el('div', {})
  wrap.append(el('div', { class: 'field' },
    el('label', { for: `action-kind-${key}` }, '动作类型'),
    (() => {
      const select = el('select', {
        id: `action-kind-${key}`,
        onchange: event => {
          const next = defaultActionFor(key, event.target.value)
          if (next === null) return
          setBinding(key, { ...binding, takeover: true, action: next })
          markDirty()
        },
      })
      if (action === undefined) select.append(el('option', { value: '' }, '请选择动作…'))
      for (const [kind, label] of Object.entries(ACTION_LABELS)) {
        select.append(el('option', { value: kind }, label))
      }
      select.value = action?.kind ?? ''
      return select
    })(),
  ))
  if (action === undefined) {
    wrap.append(el('p', { class: 'hint' }, '接管后必须选择一个动作。'))
    return wrap
  }
  const update = patch => {
    const next = { ...action, ...patch }
    setBinding(key, { ...binding, takeover: true, action: next })
    touch()
  }
  if (action.kind === 'shortcut') {
    const input = el('input', {
      type: 'text',
      class: 'mono',
      value: action.chord,
      placeholder: '例如 Ctrl+Shift+Space',
      oninput: event => update({ chord: event.target.value }),
    })
    wrap.append(el('div', { class: 'field' }, el('label', {}, '快捷键组合'), input))
    const capturing = capturingKey === key
    wrap.append(el('div', { class: 'row' },
      el('button', {
        type: 'button',
        class: capturing ? 'outline active' : 'outline',
        onclick: () => {
          if (capturing) {
            stopShortcutCapture()
            render()
          } else {
            startShortcutCapture(key, action)
          }
        },
      }, capturing ? '取消录制' : '录制快捷键'),
      el('span', { class: 'hint small' }, capturing
        ? '按下要发送的组合键（Esc 取消录制）。'
        : '字母、数字和符号需要配合修饰键；方向键、Enter、Backspace、媒体键可单独使用。'),
    ))
  } else if (action.kind === 'launch') {
    wrap.append(el('div', { class: 'field' },
      el('label', {}, '应用、桌面文件、URL 或路径'),
      el('input', {
        type: 'text',
        value: action.target,
        placeholder: '例如 /usr/bin/kate、https://example.com 或 kate.desktop',
        oninput: event => update({ target: event.target.value }),
      }),
    ))
  } else if (action.kind === 'ime') {
    const select = el('select', {
      onchange: event => {
        action.command = event.target.value
        touch()
      },
    })
    for (const [command, label] of Object.entries(IME_LABELS)) {
      select.append(el('option', { value: command }, label))
    }
    select.value = action.command
    wrap.append(el('div', { class: 'field' }, el('label', {}, '输入法动作'), select))
    if (action.command === 'toggle-dictation') {
      wrap.append(el('p', { class: 'hint small' }, '这是系统麦克风听写；遥控器麦克风只由麦克风键使用。'))
    }
  } else if (action.kind === 'command') {
    wrap.append(el('div', { class: 'field' },
      el('label', {}, '命令（由系统 shell 执行）'),
      el('textarea', {
        oninput: event => update({ command: event.target.value }),
      }, action.command),
    ))
    wrap.append(el('p', { class: 'hint small' },
      '只有你在本机保存的命令才会执行；遥控器发送的数据不会进入命令。请只使用你信任的内容。'))
  } else if (action.kind === 'media') {
    const select = el('select', {
      onchange: event => {
        action.media = event.target.value
        touch()
      },
    })
    for (const [media, label] of Object.entries(MEDIA_LABELS)) {
      select.append(el('option', { value: media }, label))
    }
    select.value = action.media
    wrap.append(el('div', { class: 'field' }, el('label', {}, '媒体动作'), select))
  }
  return wrap
}

function renderInspector() {
  const root = qs('key-inspector')
  root.replaceChildren()
  if (selectedKey === 'voice') {
    root.append(
      el('h3', {}, '麦克风键'),
      el('p', { class: 'state' }, '始终接管'),
      el('p', {}, '按下麦克风键时使用遥控器自己的麦克风；松开后交给当前语音模型识别。'),
      el('p', { class: 'hint' }, '这一项不可关闭。遥控器上的其它按键不会触发遥控器麦克风。'),
    )
    return
  }
  if (selectedKey === 'ring') {
    root.append(
      el('h3', {}, '方向环'),
      el('p', { class: 'state' }, '不是独立按键'),
      el('p', {}, '方向环本身不能绑定。请分别选择上、下、左、右四个方向按钮。'),
    )
    return
  }
  if (!HID_KEYS.includes(selectedKey)) {
    root.append(el('p', { class: 'hint' }, '请选择遥控器上的一个按键。'))
    return
  }
  const binding = currentBinding(selectedKey)
  const action = binding.action
  root.append(el('h3', {}, KEY_LABELS[selectedKey] ?? selectedKey))
  root.append(el('p', { class: 'state' }, binding.takeover ? '接管这个按键' : '不接管，交给系统或其他程序'))
  const check = el('input', {
    type: 'checkbox',
    checked: binding.takeover === true,
    onchange: event => {
      const takeover = event.target.checked
      if (takeover) {
        setBinding(selectedKey, {
          ...binding,
          takeover: true,
          action: action ?? DEFAULT_ACTION_FOR_KEY[selectedKey],
        })
      } else {
        setBinding(selectedKey, { ...binding, takeover: false })
      }
      markDirty()
    },
  })
  root.append(el('label', { class: 'check' }, check, el('span', {}, '接管此按键')))
  if (!binding.takeover) {
    root.append(el('p', { class: 'hint' },
      '此按键不执行本插件的动作，也不会被本插件消费。系统或其他程序能否收到它，取决于操作系统对该遥控器的解析。'))
    return
  }
  if (action === undefined) {
    root.append(el('p', { class: 'hint' }, '请选择动作。'))
  }
  root.append(actionEditor(selectedKey, binding, action))
  if (capturingKey === selectedKey) {
    root.append(el('p', { class: 'hint small' }, '正在录制快捷键…'))
  }
}

function renderDetails() {
  const details = qs('remote-details')
  details.hidden = !pending.enabled
  qs('disabled-note').hidden = pending.enabled
  const select = qs('device-select')
  select.replaceChildren(el('option', { value: '' }, '未选择（必须手动选择）'))
  for (const device of state.devices ?? []) {
    select.append(el('option', { value: device.address }, `${device.name} · ${device.address}`))
  }
  if (pending.address && !(state.devices ?? []).some(device => device.address === pending.address)) {
    select.append(el('option', { value: pending.address }, `${pending.address}（当前未发现）`))
  }
  select.value = pending.address ?? ''
  select.onchange = () => {
    pending.address = select.value === '' ? null : select.value
    markDirty()
  }
  const selected = (state.devices ?? []).find(device => device.address === pending.address)
  qs('device-help').textContent = pending.address === null
    ? '未选择遥控器。启用状态下保存前必须选择一只。'
    : selected
      ? `已选择：${selected.name}（${selected.address}）`
      : `已保存的选择 ${pending.address} 当前未被发现；不会自动改用其它遥控器。`
  const status = state.status ?? {}
  qs('connection-status').textContent =
    `语音链路：${status.voiceConnected ? '已连接' : '未连接'} · 按键链路：${status.keysConnected ? '已连接' : '未连接'}` +
    `${status.keyPath ? ` · 按键来源：${status.keyPath}` : ''}` +
    `${status.lastError ? ` · ${status.lastError}` : ''}` +
    `${status.lastActionError ? ` · 最近动作失败：${status.lastActionError}` : ''}`
  renderAccessPanel(qs('remote-access'), '遥控器访问权限', state.access ?? { state: 'unknown' })
  renderAccessPanel(qs('keyboard-access'), '快捷键 / 媒体键注入权限', state.keyboardAccess ?? { state: 'unknown' })
  renderSystemDiagnostics()
  renderMap()
  renderInspector()
}

function render() {
  if (state === null || pending === null) return
  qs('enabled-toggle').checked = pending.enabled
  qs('enabled-toggle').onchange = event => {
    pending.enabled = event.target.checked
    if (!pending.enabled) stopShortcutCapture()
    markDirty()
  }
  const pill = qs('status-pill')
  if (!pending.enabled) {
    pill.textContent = '遥控器未启用'
  } else if (state.status?.active) {
    pill.textContent = state.status?.voiceConnected || state.status?.keysConnected ? '遥控器已启用' : '等待连接'
  } else {
    pill.textContent = '遥控器已启用（未连接）'
  }
  renderDetails()
  updateSaveState()
}

function validatePending() {
  if (!pending.enabled) return null
  if (pending.address === null || pending.address === '') return '请先手动选择一只遥控器，再保存启用状态。'
  for (const [key, binding] of Object.entries(pending.keys ?? {})) {
    if (!binding?.takeover) continue
    const action = binding.action
    const label = KEY_LABELS[key] ?? key
    if (action === undefined) return `请为「${label}」选择动作。`
    if (action.kind === 'shortcut' && (action.chord ?? '').trim() === '') return `请为「${label}」录制或填写快捷键。`
    if (action.kind === 'launch' && (action.target ?? '').trim() === '') return `请为「${label}」填写要打开的应用或 URL。`
    if (action.kind === 'command' && (action.command ?? '').trim() === '') return `请为「${label}」填写要执行的命令。`
  }
  return null
}

async function save() {
  if (saving || (!dirty && !imeDirty)) return
  if (imeHotkeyRecording) stopImeHotkeyRecording()
  const problem = dirty ? validatePending() : null
  if (problem !== null) {
    notice = problem
    updateSaveState()
    return
  }
  if (imeDirty && imePending !== null && String(imePending.hotkey ?? '').trim() === '') {
    notice = '请填写语音热键。'
    updateSaveState()
    return
  }
  saving = true
  notice = ''
  render()
  renderImeSettings()
  const failures = []
  if (dirty && pending !== null) {
    try {
      const next = await api('/api/remote', {
        method: 'POST',
        body: JSON.stringify({ settings: pending }),
      })
      state = next
      pending = clone(state.settings)
      dirty = false
    } catch (error) {
      failures.push(error instanceof Error ? error.message : String(error))
    }
  }
  if (imeDirty && imePending !== null && imeView !== null) {
    try {
      imeView = await api('/api/ime-settings', {
        method: 'POST',
        body: JSON.stringify({ settings: imePending }),
      })
      imePending = clone(imeView.settings)
      imeDirty = false
    } catch (error) {
      failures.push(error instanceof Error ? error.message : String(error))
    }
  }
  notice = failures.length === 0 ? '已保存并应用。' : failures.join('；')
  saving = false
  render()
  renderImeSettings()
}

async function refresh() {
  try {
    const next = await api('/api/refresh', { method: 'POST', body: '{}' })
    state.devices = next.devices
    state.access = next.access
    state.keyboardAccess = next.keyboardAccess
    state.status = next.status
    if (imeView !== null) {
      const refreshedIme = await api('/api/ime-settings').catch(() => null)
      if (refreshedIme !== null) {
        imeView = refreshedIme
        if (!imeDirty) imePending = clone(imeView.settings)
      }
    }
    render()
    renderImeSettings()
  } catch (error) {
    notice = error instanceof Error ? error.message : String(error)
    updateSaveState()
  }
}

function selectedProviderObject() {
  const providers = imeView?.providers ?? []
  const wanted = imePending?.providerId || imeView?.selectedProviderId || null
  if (wanted) {
    const found = providers.find(item => item.id === wanted)
    if (found) return found
  }
  return providers[0] ?? null
}

function schedulePrepPoll(shouldPoll) {
  if (shouldPoll && prepPollTimer === null) {
    prepPollTimer = setInterval(() => {
      void (async () => {
        try {
          const refreshed = await api('/api/ime-settings')
          imeView = refreshed
          renderImeSettings()
        } catch {
          // ignore transient poll failures
        }
      })()
    }, 1500)
  } else if (!shouldPoll && prepPollTimer !== null) {
    clearInterval(prepPollTimer)
    prepPollTimer = null
  }
}

function renderMicPreview(sizePx) {
  const preview = qs('ime-mic-preview')
  if (preview === null) return
  const spec = imeView?.uiSpec?.floatingMic
  const bg = spec?.states?.idle?.bg ?? '#1F6FEB'
  const ratio = spec?.cornerRadiusRatio ?? 0.28
  const clamped = Math.max(20, Math.min(64, Number(sizePx) || 30))
  preview.style.width = `${clamped}px`
  preview.style.height = `${clamped}px`
  preview.style.borderRadius = `${Math.round(clamped * ratio)}px`
  preview.style.background = bg
}

function renderLocks() {
  const list = qs('ime-locks-list')
  const count = qs('ime-locks-count')
  if (list === null || count === null) return
  const locks = imeView?.locks ?? []
  count.textContent = String(locks.length)
  list.replaceChildren()
  if (locks.length === 0) {
    list.append(el('p', { class: 'hint small' }, '当前没有活动或遗留的准备锁。'))
    return
  }
  for (const lock of locks) {
    const row = el('div', { class: 'lock-item' })
    const meta = el('div', { class: 'lock-meta' },
      el('strong', { class: 'mono' }, lock.name),
      el('span', { class: `badge ${lock.stale ? 'needs' : 'ready'}` }, lock.stale ? '已僵死' : '持有者存活'),
      el('span', { class: 'hint small' }, `PID ${lock.owner?.pid ?? '未知'}${lock.purpose ? ` · ${lock.purpose}` : ''}`),
    )
    row.append(meta)
    if (lockConfirmName === lock.name) {
      const input = el('input', {
        type: 'text',
        class: 'mono lock-confirm-input',
        placeholder: `再次输入 ${lock.name} 确认删除`,
      })
      const confirmBtn = el('button', {
        type: 'button',
        class: 'outline small',
        onclick: async () => {
          if (input.value.trim() !== lock.name) {
            notice = `请输入完整锁名「${lock.name}」后再确认删除。`
            updateSaveState()
            return
          }
          try {
            const res = await api('/api/locks/clear', {
              method: 'POST',
              body: JSON.stringify({ name: lock.name, confirmed: true, confirmName: input.value.trim() }),
            })
            lockConfirmName = null
            imeView.locks = res.locks ?? []
            notice = res.removed ? `已清除准备锁 ${lock.name}。` : `准备锁 ${lock.name} 已不存在。`
            renderLocks()
            updateSaveState()
          } catch (error) {
            notice = error instanceof Error ? error.message : String(error)
            updateSaveState()
          }
        },
      }, '确认删除')
      const cancelBtn = el('button', {
        type: 'button',
        class: 'outline small',
        onclick: () => {
          lockConfirmName = null
          renderLocks()
        },
      }, '取消')
      row.append(el('div', { class: 'row' }, input, confirmBtn, cancelBtn))
    } else {
      row.append(el('button', {
        type: 'button',
        class: 'outline small',
        onclick: () => {
          lockConfirmName = lock.name
          renderLocks()
        },
      }, '清除锁…'))
    }
    list.append(row)
  }
}

function renderImeSettings() {
  const card = qs('ime-settings-card')
  const imePill = qs('ime-status-pill')
  if (card === null || imeView === null || imePending === null) {
    if (card !== null) card.hidden = true
    if (imePill !== null) imePill.textContent = '仅遥控器模式'
    schedulePrepPoll(false)
    renderSystemDiagnostics()
    return
  }
  card.hidden = false
  const unavailable = qs('ime-unavailable-banner')
  if (unavailable !== null) {
    unavailable.hidden = !imeView.unavailableError
    unavailable.textContent = imeView.unavailableError ?? ''
  }

  const provider = qs('ime-provider')
  provider.replaceChildren(el('option', { value: '' }, '默认（自动选择可见 CPU 引擎）'))
  for (const item of imeView.providers ?? []) {
    const dev = item.device ? `[${String(item.device).toUpperCase()}] ` : ''
    const phase = item.preparation?.phase ? ` · ${phaseLabel(item.preparation.phase)}` : ''
    const mem = item.expectedMemoryBytes ? ` (${formatBytes(item.expectedMemoryBytes)})` : ''
    provider.append(el('option', { value: item.id }, `${dev}${item.name}${mem}${phase}`))
  }
  if (imePending.providerId !== null && imePending.providerId !== '' &&
      !(imeView.providers ?? []).some(item => item.id === imePending.providerId)) {
    provider.append(el('option', { value: imePending.providerId }, imePending.providerId))
  }
  provider.value = imePending.providerId ?? ''
  provider.onchange = () => {
    imePending.providerId = provider.value === '' ? null : provider.value
    markImeDirty()
    renderImeSettings()
  }

  const currentProvider = selectedProviderObject()
  const prep = currentProvider?.preparation ?? null
  const phase = prep?.phase ?? 'unprepared'
  const preparing = isPreparingPhase(phase)
  schedulePrepPoll(preparing)

  if (imePill !== null) {
    imePill.textContent = currentProvider
      ? `${currentProvider.name} · ${phaseLabel(phase)}`
      : '语音引擎就绪'
  }
  const prepBox = qs('ime-prep-box')
  if (prepBox !== null) {
    prepBox.hidden = currentProvider === null
    const prepStatus = qs('ime-prep-status')
    const prepDetail = qs('ime-prep-detail')
    const track = qs('ime-prep-progress-track')
    const bar = qs('ime-prep-progress-bar')
    if (prepStatus !== null) prepStatus.textContent = `当前模型状态：${phaseLabel(phase)}`
    const dl = prep?.download
    if (prepDetail !== null) {
      if (prep?.message) prepDetail.textContent = prep.message
      else if (dl && typeof dl.receivedBytes === 'number' && typeof dl.totalBytes === 'number' && dl.totalBytes > 0) {
        const pct = Math.min(100, Math.round((dl.receivedBytes / dl.totalBytes) * 100))
        prepDetail.textContent = `${formatBytes(dl.receivedBytes)} / ${formatBytes(dl.totalBytes)} (${pct}%)`
      } else if (prep?.step) {
        prepDetail.textContent = `步骤：${prep.step}`
      } else {
        prepDetail.textContent = ''
      }
    }
    if (track !== null && bar !== null) {
      if (dl && typeof dl.receivedBytes === 'number' && typeof dl.totalBytes === 'number' && dl.totalBytes > 0) {
        const pct = Math.min(100, Math.round((dl.receivedBytes / dl.totalBytes) * 100))
        track.hidden = false
        bar.style.width = `${pct}%`
      } else {
        track.hidden = true
      }
    }
  }
  const prepareBtn = qs('ime-prepare-btn')
  const cancelBtn = qs('ime-cancel-prepare-btn')
  if (prepareBtn !== null) {
    prepareBtn.disabled = saving || preparing
    prepareBtn.textContent = preparing ? '准备中…' : (phase === 'ready' || phase === 'standby' ? '重新检查 / 准备' : '立即准备')
    prepareBtn.onclick = async () => {
      try {
        const targetId = imePending.providerId || currentProvider?.id
        const res = await api('/api/prepare', {
          method: 'POST',
          body: JSON.stringify(targetId ? { providerId: targetId } : {}),
        })
        if (res.ime) imeView = res.ime
        notice = '已开始准备语音模型…'
        renderImeSettings()
        updateSaveState()
      } catch (error) {
        notice = error instanceof Error ? error.message : String(error)
        updateSaveState()
      }
    }
  }
  if (cancelBtn !== null) {
    cancelBtn.hidden = !preparing
    cancelBtn.onclick = async () => {
      try {
        const res = await api('/api/cancel-prepare', { method: 'POST', body: '{}' })
        if (res.ime) imeView = res.ime
        notice = '已请求取消准备。'
        renderImeSettings()
        updateSaveState()
      } catch (error) {
        notice = error instanceof Error ? error.message : String(error)
        updateSaveState()
      }
    }
  }
  renderLocks()

  const micSelect = qs('ime-microphone')
  if (micSelect !== null) {
    micSelect.replaceChildren(el('option', { value: '' }, '系统默认麦克风'))
    for (const dev of imeView.microphones ?? []) {
      micSelect.append(el('option', { value: dev.id }, `${dev.label}${dev.isDefault ? '（默认）' : ''}`))
    }
    if (imePending.microphone && !(imeView.microphones ?? []).some(dev => dev.id === imePending.microphone)) {
      micSelect.append(el('option', { value: imePending.microphone }, `${imePending.microphone}（已保存）`))
    }
    micSelect.value = imePending.microphone ?? ''
    micSelect.onchange = () => {
      imePending.microphone = micSelect.value === '' ? null : micSelect.value
      markImeDirty()
    }
  }

  const language = qs('ime-language')
  if (!Array.from(language.options).some(option => option.value === imePending.language)) {
    language.append(el('option', { value: imePending.language }, imePending.language))
  }
  language.value = imePending.language
  language.onchange = () => {
    imePending.language = language.value
    markImeDirty()
  }

  const hotkey = qs('ime-hotkey')
  hotkey.value = imePending.hotkey
  hotkey.oninput = () => {
    imePending.hotkey = hotkey.value
    updateImeHotkeyMeta()
    markImeDirty()
  }
  const hotkeyRecord = qs('ime-hotkey-record')
  if (hotkeyRecord !== null) {
    hotkeyRecord.textContent = imeHotkeyRecording ? '等待按键…（Esc 取消）' : '录制快捷键'
    hotkeyRecord.onclick = () => {
      if (imeHotkeyRecording) stopImeHotkeyRecording()
      else startImeHotkeyRecording()
    }
  }
  updateImeHotkeyMeta()

  const triggerMode = qs('ime-trigger-mode')
  triggerMode.value = imePending.triggerMode
  triggerMode.onchange = () => {
    imePending.triggerMode = triggerMode.value
    markImeDirty()
  }

  const maxRec = qs('ime-max-recording-seconds')
  if (maxRec !== null) {
    maxRec.value = imePending.maxRecordingSeconds === null || imePending.maxRecordingSeconds === undefined
      ? ''
      : String(imePending.maxRecordingSeconds)
    maxRec.oninput = () => {
      const trimmed = maxRec.value.trim()
      if (trimmed === '') {
        imePending.maxRecordingSeconds = null
      } else {
        const parsed = Number(trimmed)
        if (Number.isFinite(parsed) && parsed > 0) imePending.maxRecordingSeconds = parsed
      }
      markImeDirty()
    }
  }

  const floatingMicSize = qs('ime-floating-mic-size')
  const floatingMicSizeValue = qs('ime-floating-mic-size-value')
  floatingMicSize.value = String(imePending.floatingMicSize ?? 30)
  floatingMicSizeValue.textContent = `${floatingMicSize.value} px`
  renderMicPreview(floatingMicSize.value)
  floatingMicSize.oninput = () => {
    imePending.floatingMicSize = Number(floatingMicSize.value)
    floatingMicSizeValue.textContent = `${floatingMicSize.value} px`
    renderMicPreview(floatingMicSize.value)
    markImeDirty()
  }

  const hudEnabled = qs('ime-hud-enabled')
  if (hudEnabled !== null) {
    hudEnabled.checked = imePending.hudEnabled !== false
    hudEnabled.onchange = () => {
      imePending.hudEnabled = hudEnabled.checked
      markImeDirty()
    }
  }

  const resetPos = qs('ime-reset-mic-pos')
  if (resetPos !== null) {
    resetPos.onclick = async () => {
      try {
        imeView = await api('/api/reset-mic-position', { method: 'POST', body: '{}' })
        if (imePending !== null) imePending.floatingMicPosition = null
        notice = '悬浮窗位置已重置到屏幕右下角。'
        updateSaveState()
      } catch (error) {
        notice = error instanceof Error ? error.message : String(error)
        updateSaveState()
      }
    }
  }

  const autoCommit = qs('ime-auto-commit')
  autoCommit.checked = imePending.autoCommit
  autoCommit.onchange = () => {
    imePending.autoCommit = autoCommit.checked
    markImeDirty()
  }
  const queueUtterances = qs('ime-queue-utterances')
  if (queueUtterances !== null) {
    queueUtterances.checked = imePending.queueUtterances !== false
    queueUtterances.onchange = () => {
      imePending.queueUtterances = queueUtterances.checked
      markImeDirty()
    }
  }
  const vadAutoStop = qs('ime-vad-auto-stop')
  vadAutoStop.checked = imePending.vadAutoStop
  vadAutoStop.onchange = () => {
    imePending.vadAutoStop = vadAutoStop.checked
    markImeDirty()
  }
  const hotwordsEnabled = qs('ime-hotwords-enabled')
  hotwordsEnabled.checked = imePending.hotwordsEnabled
  hotwordsEnabled.onchange = () => {
    imePending.hotwordsEnabled = hotwordsEnabled.checked
    markImeDirty()
  }
  const hotwords = qs('ime-hotwords')
  hotwords.value = (imePending.hotwords ?? []).join('\n')
  hotwords.oninput = () => {
    imePending.hotwords = hotwords.value.split('\n').map(term => term.trim()).filter(term => term.length > 0)
    markImeDirty()
  }
  qs('ime-config-path').textContent = imeView.path ? `配置文件：${imeView.path}` : ''
  renderSystemDiagnostics()
  updateSaveState()
}

function markImeDirty() {
  imeDirty = true
  notice = ''
  updateSaveState()
}

async function loadImeSettings() {
  try {
    imeView = await api('/api/ime-settings')
    imePending = clone(imeView.settings)
    imeDirty = false
    renderImeSettings()
  } catch {
    imeView = null
    imePending = null
    renderImeSettings()
  }
}

async function load() {
  try {
    state = await api('/api/state')
    pending = clone(state.settings)
    render()
    await loadImeSettings()
  } catch (error) {
    showFatal(error instanceof Error ? error.message : String(error))
    qs('status-pill').textContent = '无法加载'
  }
}

qs('save').onclick = () => { void save() }
qs('refresh').onclick = () => { void refresh() }
qs('refresh-access').onclick = () => { void refresh() }
const refreshDiag = qs('refresh-diagnostics')
if (refreshDiag !== null) refreshDiag.onclick = () => { void refresh() }
qs('enabled-toggle').onchange = event => {
  pending.enabled = event.target.checked
  if (!pending.enabled) stopShortcutCapture()
  markDirty()
}
qs('device-select').onchange = event => {
  pending.address = event.target.value === '' ? null : event.target.value
  markDirty()
}

void load()
