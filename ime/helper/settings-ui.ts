/**
 * Small settings dialog for the IME.
 *
 * It uses the desktop's existing kdialog/zenity instead of linking a UI toolkit. The same
 * dialogs are reachable from the tray menu or `ime-helper settings-ui`; they edit only the IME's
 * own settings and the preparation-lock list. Clearing a lock always asks twice here.
 */
import { spawn } from 'node:child_process'
import { defaultDataRoot } from '../../src/config.ts'
import { resolveVisibleProviders } from '../../src/engine/catalog.ts'
import { readSharedConfig, sharedToConfig } from '../../src/engine/shared-config.ts'
import { clearPrepareLock, listPrepareLocks } from '../../src/engine/prepare-lock.ts'
import { findOnPath } from './recorder.ts'
import { readImeSettings, writeImeSettings, type ImeSettings } from './settings.ts'

interface DialogRunner {
  menu(title: string, items: readonly { readonly tag: string; readonly label: string }[]): Promise<string | undefined>
  input(title: string, initial: string): Promise<string | undefined>
  choose(title: string, items: readonly string[], initial?: string): Promise<string | undefined>
  confirm(title: string): Promise<boolean>
}

function run(tool: string, args: readonly string[], environment: NodeJS.ProcessEnv): Promise<{ readonly code: number; readonly stdout: string }> {
  return new Promise((resolve, reject) => {
    const child = spawn(tool, [...args], { stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true, env: environment })
    let stdout = ''
    child.stdout.on('data', (chunk: Buffer) => {
      stdout += chunk.toString('utf8')
    })
    child.once('error', reject)
    child.once('close', (code) => {
      resolve({ code: code ?? 1, stdout })
    })
  })
}

function createRunner(environment: NodeJS.ProcessEnv): DialogRunner {
  const preferred = process.env.XDG_CURRENT_DESKTOP?.toUpperCase().includes('KDE') === true ? 'kdialog' : 'zenity'
  const explicit = environment.DSH_SPEECH_IME_DIALOG?.trim()
  const kdialog = explicit === 'kdialog' ? findOnPath('kdialog', environment) : undefined
  const zenity = explicit === 'zenity' ? findOnPath('zenity', environment) : undefined
  const tool = kdialog ?? zenity
    ?? (preferred === 'kdialog' ? findOnPath('kdialog', environment) : undefined)
    ?? findOnPath('zenity', environment)
    ?? findOnPath('kdialog', environment)
  if (tool === undefined) throw new Error('speech-multi IME settings need kdialog or zenity')
  const kdialogs = tool.endsWith('kdialog')
  return {
    async menu(title, items) {
      if (kdialogs) {
        const args = ['--menu', title, '40', '16', ...items.flatMap((item) => [item.tag, item.label])]
        const result = await run(tool, args, environment)
        return result.code === 0 ? result.stdout.trim() : undefined
      }
      const args = ['--list', '--hide-header', '--column=操作', '--column=说明', '--text', title,
        ...items.flatMap((item) => [item.tag, item.label])]
      const result = await run(tool, args, environment)
      return result.code === 0 ? result.stdout.split('|')[0]?.trim() : undefined
    },
    async input(title, initial) {
      const args = kdialogs ? ['--inputbox', title, initial] : ['--entry', '--text', title, '--entry-text', initial]
      const result = await run(tool, args, environment)
      return result.code === 0 ? result.stdout.replace(/\r?\n$/u, '') : undefined
    },
    async choose(title, items, initial) {
      if (kdialogs) {
        const args = ['--combobox', title, ...items, ...initial === undefined ? [] : ['--default', initial]]
        const result = await run(tool, args, environment)
        return result.code === 0 ? result.stdout.trim() : undefined
      }
      const args = ['--list', '--hide-header', '--column=选项', '--text', title, ...items]
      const result = await run(tool, args, environment)
      return result.code === 0 ? result.stdout.trim() : undefined
    },
    async confirm(title) {
      const args = kdialogs ? ['--warningyesno', title] : ['--question', '--text', title]
      const result = await run(tool, args, environment)
      return result.code === 0
    },
  }
}

async function editProvider(dialog: DialogRunner, environment: NodeJS.ProcessEnv, settings: ImeSettings): Promise<ImeSettings> {
  const dataRoot = environment.DSH_SPEECH_IME_DATA_ROOT?.trim() || defaultDataRoot(environment)
  const shared = await readSharedConfig(dataRoot)
  const visible = resolveVisibleProviders(sharedToConfig(shared), { platform: process.platform, logger: { info: () => {}, warn: () => {} } })
  const ids = visible.all.map((provider) => provider.descriptor.id)
  const choice = await dialog.choose('选择语音识别 Provider', ids, settings.providerId ?? undefined)
  if (choice === undefined || !ids.includes(choice)) return settings
  return { ...settings, providerId: choice }
}

async function editLocks(dialog: DialogRunner, environment: NodeJS.ProcessEnv): Promise<void> {
  const dataRoot = environment.DSH_SPEECH_IME_DATA_ROOT?.trim() || defaultDataRoot(environment)
  const locks = await listPrepareLocks(dataRoot)
  if (locks.length === 0) {
    await dialog.confirm('没有正在使用或残留的准备锁。')
    return
  }
  const tag = await dialog.menu('准备锁', locks.map((lock, index) => ({
    tag: String(index),
    label: `${lock.name} — ${lock.stale ? '僵死' : '使用中'}（pid ${lock.owner?.pid ?? '未知'}）`,
  })))
  if (tag === undefined) return
  const lock = locks[Number(tag)]
  if (lock === undefined) return
  if (!(await dialog.confirm(`准备锁 ${lock.name}：${lock.stale ? '已判定为僵死' : '持有者进程仍存活'}（pid ${lock.owner?.pid ?? '未知'}）。\n如果另一个进程仍在准备，清除锁可能导致重复下载或编译。\n确认清除？`))) return
  if (!(await dialog.confirm(`再次确认：确定删除准备锁 ${lock.name}？`))) return
  await clearPrepareLock(dataRoot, lock.name)
}

/** Run the interactive settings UI until the user closes it. */
export async function runSettingsUi(environment: NodeJS.ProcessEnv = process.env): Promise<void> {
  const dialog = createRunner(environment)
  let settings = await readImeSettings(environment)
  for (;;) {
    const choice = await dialog.menu('DSH 语音输入设置', [
      { tag: 'provider', label: `Provider：${settings.providerId ?? '自动（可见目录中占用最小的 CPU）'}` },
      { tag: 'language', label: `语言：${settings.language}` },
      { tag: 'hotkey', label: `热键：${settings.hotkey}` },
      { tag: 'mode', label: `触发模式：${settings.triggerMode === 'hold' ? '按住说话' : '按一下开始/停止'}` },
      { tag: 'commit', label: `上屏方式：${settings.autoCommit ? '自动上屏' : '预览后确认'}` },
      { tag: 'hotwords', label: `追加热词：${settings.hotwords.length} 个` },
      { tag: 'vad', label: `静音自动停止：${settings.vadAutoStop ? '开' : '关'}` },
      { tag: 'locks', label: '准备锁（可识别僵死锁，清除需两次确认）' },
      { tag: 'close', label: '关闭' },
    ])
    if (choice === undefined || choice === 'close') break
    switch (choice) {
      case 'provider':
        settings = await editProvider(dialog, environment, settings)
        break
      case 'language': {
        const value = await dialog.input('语言（auto / zh / en）', settings.language)
        if (value !== undefined && value.length > 0) settings = { ...settings, language: value }
        break
      }
      case 'hotkey': {
        const value = await dialog.input('热键（例如 Ctrl+Alt+Space）', settings.hotkey)
        if (value !== undefined && value.length > 0) settings = { ...settings, hotkey: value }
        break
      }
      case 'mode': {
        const value = await dialog.choose('触发模式', ['hold', 'toggle'], settings.triggerMode)
        if (value === 'hold' || value === 'toggle') settings = { ...settings, triggerMode: value }
        break
      }
      case 'commit': {
        const value = await dialog.choose('上屏方式', ['自动上屏', '预览后确认'], settings.autoCommit ? '自动上屏' : '预览后确认')
        if (value !== undefined) settings = { ...settings, autoCommit: value === '自动上屏' }
        break
      }
      case 'hotwords': {
        const value = await dialog.input('追加热词（逗号分隔，留空清空）', settings.hotwords.join(', '))
        if (value !== undefined) {
          settings = { ...settings, hotwords: value.split(',').map((term) => term.trim()).filter((term) => term.length > 0) }
        }
        break
      }
      case 'vad':
        settings = { ...settings, vadAutoStop: !settings.vadAutoStop }
        break
      case 'locks':
        await editLocks(dialog, environment)
        break
      default:
        break
    }
    await writeImeSettings(settings, environment)
  }
}
