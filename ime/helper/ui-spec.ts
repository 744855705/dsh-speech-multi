/**
 * Canonical cross-platform IME UI specification (floating mic, status HUD, menu labels).
 *
 * The JSON source of truth lives in `ime/shared/ui-spec.json` so native Linux (Qt6),
 * Windows (Win32/GDI+), macOS (AppKit/Swift), and the Web settings page all consume one
 * visual contract without color, geometry, or copy drift.
 */
import { existsSync, readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

export type FloatingMicVisualState =
  | 'idle'
  | 'recording'
  | 'busy'
  | 'preview'
  | 'error'
  | 'disconnected'

export interface FloatingMicBadgeSpec {
  readonly kind: 'dot' | 'ellipsis' | 'check' | 'exclamation' | 'slash'
  readonly color: string
}

export interface FloatingMicStateSpec {
  readonly bg: string
  readonly fg: string
  readonly opacity: number
  readonly hoverOpacity: number
  readonly badge: FloatingMicBadgeSpec | null
  readonly label: string
}

export interface StatusHudStateSpec {
  readonly accent: string
  readonly title: string
  readonly subtitle?: string | undefined
  readonly subtitleHold?: string | undefined
  readonly subtitleToggle?: string | undefined
}

export interface ImeUiSpec {
  readonly version: 1
  readonly floatingMic: {
    readonly shape: 'rounded-square'
    readonly cornerRadiusRatio: number
    readonly sizeMin: number
    readonly sizeMax: number
    readonly sizeDefault: number
    readonly edgeMargin: number
    readonly dragThresholdPx: number
    readonly states: Readonly<Record<FloatingMicVisualState, FloatingMicStateSpec>>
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
    readonly titleFontPx: number
    readonly subtitleFontPx: number
    readonly errorDisplayMs: number
    readonly offsetFromMicPx: number
    readonly states: {
      readonly recording: StatusHudStateSpec
      readonly transcribing: StatusHudStateSpec
      readonly preparing: StatusHudStateSpec
      readonly preview: StatusHudStateSpec
      readonly error: StatusHudStateSpec
    }
  }
  readonly menu: {
    readonly headerTitle: string
    readonly items: {
      readonly openSettings: string
      readonly toggleFloatingMicHide: string
      readonly toggleFloatingMicShow: string
      readonly openConfigDir: string
      readonly permissions: string
      readonly restartHelper: string
      readonly quit: string
    }
  }
}

export const DEFAULT_UI_SPEC: ImeUiSpec = {
  version: 1,
  floatingMic: {
    shape: 'rounded-square',
    cornerRadiusRatio: 0.28,
    sizeMin: 20,
    sizeMax: 64,
    sizeDefault: 30,
    edgeMargin: 24,
    dragThresholdPx: 4,
    states: {
      idle: { bg: '#1F6FEB', fg: '#FFFFFF', opacity: 0.90, hoverOpacity: 1.0, badge: null, label: '待机 — 点击开始语音输入' },
      recording: { bg: '#CF222E', fg: '#FFFFFF', opacity: 0.96, hoverOpacity: 1.0, badge: { kind: 'dot', color: '#FF9E94' }, label: '录音中 — 点击结束' },
      busy: { bg: '#6E7781', fg: '#FFFFFF', opacity: 0.92, hoverOpacity: 1.0, badge: { kind: 'ellipsis', color: '#FFFFFF' }, label: '处理中…' },
      preview: { bg: '#1A7F37', fg: '#FFFFFF', opacity: 0.96, hoverOpacity: 1.0, badge: { kind: 'check', color: '#FFFFFF' }, label: '识别完成 — 点击确认上屏' },
      error: { bg: '#D97706', fg: '#FFFFFF', opacity: 0.96, hoverOpacity: 1.0, badge: { kind: 'exclamation', color: '#FFFFFF' }, label: '语音输入失败' },
      disconnected: { bg: '#57606A', fg: '#FFFFFF', opacity: 0.55, hoverOpacity: 0.75, badge: { kind: 'slash', color: '#FFFFFF' }, label: '助手未连接' },
    },
  },
  statusHud: {
    bg: '#1C1C20',
    bgAlpha: 0.92,
    border: '#FFFFFF',
    borderAlpha: 0.14,
    borderWidth: 1,
    cornerRadius: 10,
    paddingY: 12,
    paddingX: 14,
    minWidth: 220,
    maxWidth: 420,
    titleFontPx: 14,
    subtitleFontPx: 12,
    errorDisplayMs: 5000,
    offsetFromMicPx: 8,
    states: {
      recording: { accent: '#FF9E94', title: '● 录音中…', subtitleHold: '松开快捷键结束', subtitleToggle: '再次点击或按键结束' },
      transcribing: { accent: '#FFD88A', title: '… 识别中', subtitle: '正在调用本地语音引擎' },
      preparing: { accent: '#B6CCFF', title: '… 准备模型中', subtitle: '正在检查或下载模型资源' },
      preview: { accent: '#F5F5F5', title: '识别结果预览', subtitle: 'Enter/点击 确认上屏 · Esc 取消' },
      error: { accent: '#FF8A80', title: '⚠ 语音输入失败', subtitle: '' },
    },
  },
  menu: {
    headerTitle: 'DSH 语音输入法',
    items: {
      openSettings: '打开设置…',
      toggleFloatingMicHide: '隐藏麦克风悬浮窗',
      toggleFloatingMicShow: '显示麦克风悬浮窗',
      openConfigDir: '打开配置目录',
      permissions: '权限与授权…',
      restartHelper: '重启输入法助手',
      quit: '退出',
    },
  },
}

let cachedSpec: ImeUiSpec | undefined

/** Load `ime/shared/ui-spec.json` when available, falling back to the embedded copy. */
export function loadImeUiSpec(): ImeUiSpec {
  if (cachedSpec !== undefined) return cachedSpec
  const candidates = [
    new URL('../shared/ui-spec.json', import.meta.url),
    new URL('../../shared/ui-spec.json', import.meta.url),
    new URL('../../../ime/shared/ui-spec.json', import.meta.url),
  ]
  for (const url of candidates) {
    try {
      const file = fileURLToPath(url)
      if (!existsSync(file)) continue
      const parsed = JSON.parse(readFileSync(file, 'utf8')) as ImeUiSpec
      if (parsed !== null && typeof parsed === 'object' && parsed.version === 1) {
        cachedSpec = parsed
        return cachedSpec
      }
    } catch {
      // fall through to the next candidate or the embedded spec
    }
  }
  cachedSpec = DEFAULT_UI_SPEC
  return cachedSpec
}
