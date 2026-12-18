/**
 * Command-line entry for the IME helper.
 *
 * The addon starts `serve`; the other subcommands are the settings/diagnostics side that the
 * future tray UI can call as well. In particular, preparation locks are never cleared by the
 * engine itself: `locks clear` asks twice before removing one, and only the IME exposes it.
 */
import { existsSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline/promises'
import { defaultDataRoot } from '../../src/config.ts'
import { resolveVisibleProviders } from '../../src/engine/catalog.ts'
import { readSharedConfig, sharedToConfig, sharedConfigPath } from '../../src/engine/shared-config.ts'
import { clearPrepareLock, listPrepareLocks } from '../../src/engine/prepare-lock.ts'
import { findOnPath } from './recorder.ts'
import { imeConfigPath, readImeSettings, writeImeSettings, type ImeSettings } from './settings.ts'
import { ImeServer } from './server.ts'
import { ImeSession, type ImeSessionEvent } from './session.ts'
import { ImeStatusNotifier } from './status-notifier.ts'
import { IpcTriggerSource, TriggerHub } from './triggers.ts'
import { runSettingsUi } from './settings-ui.ts'
import {
  openInBrowser,
  pingSettingsWeb,
  readSettingsWebRuntime,
  startSettingsWebServer,
  type SettingsWebServer,
} from './settings-web.ts'
import { RemoteController } from '../remote/controller.ts'

const NO_IME_ACTIONS = {
  toggleDictation: async () => undefined,
  cancelDictation: async () => undefined,
  confirmDictation: async () => undefined,
  prepareProvider: async () => undefined,
  openSettings: async () => undefined,
} as const

function printJson(value: unknown): void {
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`)
}

function dataRootFor(environment: NodeJS.ProcessEnv): string {
  const override = environment.DSH_SPEECH_IME_DATA_ROOT?.trim()
  return override === undefined || override.length === 0 ? defaultDataRoot(environment) : override
}

function readRecorderAvailability(environment: NodeJS.ProcessEnv): Record<string, string | undefined> {
  if (process.platform === 'win32') {
    const explicit = environment.DSH_SPEECH_IME_RECORDER?.trim()
    return {
      'wasapi-recorder.exe': explicit !== undefined && explicit.length > 0 && existsSync(explicit)
        ? explicit
        : findOnPath('wasapi-recorder.exe', environment),
    }
  }
  if (process.platform === 'darwin') {
    return {
      macOSRecorder: environment.DSH_SPEECH_IME_RECORDER?.trim(),
    }
  }
  return {
    'pw-record': findOnPath('pw-record', environment),
    parecord: findOnPath('parecord', environment),
    arecord: findOnPath('arecord', environment),
  }
}

async function readImeProviderOptions(environment: NodeJS.ProcessEnv): Promise<readonly { readonly id: string; readonly name: string }[]> {
  const dataRoot = dataRootFor(environment)
  const shared = await readSharedConfig(dataRoot)
  const visible = resolveVisibleProviders(sharedToConfig(shared), {
    platform: process.platform,
    logger: { info: () => {}, warn: () => {} },
  })
  return visible.all.map(provider => ({
    id: provider.descriptor.id,
    name: provider.descriptor.displayName,
  }))
}

async function commandProviders(environment: NodeJS.ProcessEnv): Promise<void> {
  const dataRoot = dataRootFor(environment)
  const settings = await readImeSettings(environment)
  const shared = await readSharedConfig(dataRoot)
  const config = sharedToConfig(shared)
  const visible = resolveVisibleProviders(config, { platform: process.platform, logger: { info: () => {}, warn: () => {} } })
  const selected = settings.providerId !== null && visible.byId.has(settings.providerId)
    ? settings.providerId
    : visible.defaultImeProviderId
  printJson({
    dataRoot,
    sharedConfig: sharedConfigPath(dataRoot),
    sharedConfigExists: existsSync(sharedConfigPath(dataRoot)),
    defaultProviderId: visible.defaultImeProviderId,
    selectedProviderId: selected,
    settings,
    settingsPath: imeConfigPath(environment),
    providers: visible.all.map((provider) => ({
      id: provider.descriptor.id,
      name: provider.descriptor.displayName,
      device: provider.descriptor.device,
      runtime: provider.descriptor.runtime,
      hidden: provider.descriptor.hidden,
    })),
  })
}

async function commandConfig(environment: NodeJS.ProcessEnv, args: string[]): Promise<void> {
  if (args[0] === 'set' && args[1] !== undefined) {
    const [key, ...rest] = args[1].split('=')
    if (key === undefined || key.length === 0) throw new Error('usage: ime-helper config set key=value')
    const raw = rest.join('=')
    const current = await readImeSettings(environment)
    let settings: ImeSettings = current
    if (key === 'providerId') settings = { ...current, providerId: raw.length === 0 ? null : raw }
    else if (key === 'language') settings = { ...current, language: raw }
    else if (key === 'triggerMode') {
      if (raw !== 'hold' && raw !== 'toggle') throw new Error('triggerMode must be hold or toggle')
      settings = { ...current, triggerMode: raw as ImeSettings['triggerMode'] }
    } else if (key === 'hotkey') settings = { ...current, hotkey: raw }
    else if (key === 'autoCommit') settings = { ...current, autoCommit: raw === 'true' || raw === '1' }
    else if (key === 'hotwordsEnabled') settings = { ...current, hotwordsEnabled: raw === 'true' || raw === '1' }
    else if (key === 'vadAutoStop') settings = { ...current, vadAutoStop: raw === 'true' || raw === '1' }
    else if (key === 'hotwords') settings = { ...current, hotwords: raw.split(',').map((term) => term.trim()).filter((term) => term.length > 0) }
    else if (key === 'hotwordsModels') settings = { ...current, hotwordsModels: raw.split(',').map((term) => term.trim()).filter((term) => term.length > 0) }
    else if (key === 'microphone') settings = { ...current, microphone: raw.length === 0 ? null : raw }
    else if (key === 'maxRecordingSeconds') settings = { ...current, maxRecordingSeconds: raw.length === 0 ? null : Number(raw) }
    else throw new Error(`unknown IME setting: ${key}`)
    await writeImeSettings(settings, environment)
    return
  }
  const settings = await readImeSettings(environment)
  printJson({ path: imeConfigPath(environment), settings })
}

async function commandLocks(environment: NodeJS.ProcessEnv, args: string[]): Promise<void> {
  const dataRoot = dataRootFor(environment)
  if (args[0] === 'clear' && args[1] !== undefined) {
    const name = args[1]
    const locks = await listPrepareLocks(dataRoot)
    const lock = locks.find((entry) => entry.name === name)
    if (lock === undefined) {
      process.stdout.write(`no preparation lock named ${name}\n`)
      return
    }
    const readline = createInterface({ input: process.stdin, output: process.stdout })
    try {
      process.stdout.write(`准备锁 ${name}：${lock.stale ? '已判定为僵死' : '持有者进程仍存活'}（pid ${lock.owner?.pid ?? '未知'}，${lock.purpose ?? '无说明'}）。\n`)
      process.stdout.write('如果另一个进程仍在准备，清除锁可能导致重复下载或编译。\n')
      const first = await readline.question('确认清除？（输入 yes 继续）: ')
      if (first.trim().toLowerCase() !== 'yes') {
        process.stdout.write('已取消。\n')
        return
      }
      const second = await readline.question('再次确认：确定删除这个准备锁？（输入 yes 删除）: ')
      if (second.trim().toLowerCase() !== 'yes') {
        process.stdout.write('已取消。\n')
        return
      }
    } finally {
      readline.close()
    }
    const removed = await clearPrepareLock(dataRoot, name)
    process.stdout.write(removed ? `已清除准备锁 ${name}\n` : `准备锁 ${name} 已不存在\n`)
    return
  }
  printJson(await listPrepareLocks(dataRoot))
}

async function commandServe(environment: NodeJS.ProcessEnv, args: string[]): Promise<void> {
  let socketPath: string | undefined
  for (let i = 0; i < args.length; i += 1) {
    if (args[i] === '--socket' && args[i + 1] !== undefined) {
      socketPath = args[i + 1]
      i += 1
    }
  }
  let server: ImeServer | undefined
  let remote: RemoteController | undefined
  let settingsWeb: SettingsWebServer | undefined
  let settingsWebUrl: string | undefined
  const notifier = new ImeStatusNotifier({ environment })
  const session = new ImeSession({
    environment,
    onEvent: (event: ImeSessionEvent) => {
      notifier.handle(event)
      server?.broadcast(event)
    },
  })
  await session.init()
  const hub = new TriggerHub()
  const keyboard = new IpcTriggerSource('keyboard')
  hub.add(keyboard)
  const detach = session.attach(hub)
  server = new ImeServer({ session, onTrigger: (action) => keyboard.feed(action), ...socketPath === undefined ? {} : { socketPath }, environment })
  await server.listen()
  remote = new RemoteController({
    environment,
    live: true,
    ime: {
      toggleDictation: async () => { await session.toggleLocalDictation() },
      cancelDictation: async () => { await session.cancel() },
      confirmDictation: async () => { await session.confirm() },
      prepareProvider: async () => { await session.prepare() },
      openSettings: async () => {
        if (settingsWebUrl !== undefined) await openInBrowser(settingsWebUrl, environment)
        else await commandSettingsWeb(environment)
      },
    },
    remoteVoice: {
      start: id => session.startRemoteUtterance(id),
      finish: async (id, audio) => { await session.finishRemoteUtterance(id, audio) },
      cancel: id => session.cancelRemoteUtterance(id),
      cancelActive: () => session.cancelRemoteCapture(),
    },
    reportError: message => session.reportError(message, 'remote-action'),
  })
  try {
    await remote.init()
  } catch (error) {
    process.stderr.write(`remote settings unavailable: ${error instanceof Error ? error.message : String(error)}\n`)
  }
  try {
    settingsWeb = await startSettingsWebServer({
      environment,
      controller: remote,
      imeSettings: {
        path: imeConfigPath(environment),
        read: () => readImeSettings(environment),
        providers: () => session.providerOptions,
        save: async (next) => {
          await writeImeSettings(next, environment)
          await session.reloadSettings()
          return await readImeSettings(environment)
        },
      },
    })
    settingsWebUrl = settingsWeb.url
  } catch (error) {
    process.stderr.write(`remote settings page unavailable: ${error instanceof Error ? error.message : String(error)}\n`)
  }
  process.stdout.write(`${JSON.stringify({ ready: true, socket: server.socketPath, providerId: session.provider.id, ...(settingsWebUrl === undefined ? {} : { settingsWeb: settingsWebUrl }) })}\n`)
  const shutdown = async (): Promise<void> => {
    detach()
    hub.dispose()
    await remote?.dispose().catch(() => undefined)
    await settingsWeb?.close().catch(() => undefined)
    await notifier.dispose().catch(() => undefined)
    await server?.close().catch(() => undefined)
    await session.dispose().catch(() => undefined)
    process.exit(0)
  }
  process.on('SIGTERM', () => { void shutdown() })
  process.on('SIGINT', () => { void shutdown() })
  process.on('beforeExit', () => { void shutdown() })
}

async function commandSettingsServe(environment: NodeJS.ProcessEnv): Promise<void> {
  const providers = await readImeProviderOptions(environment)
  const controller = new RemoteController({
    environment,
    live: false,
    ime: NO_IME_ACTIONS,
  })
  await controller.init()
  const server = await startSettingsWebServer({
    environment,
    controller,
    idleMs: 30 * 60_000,
    imeSettings: {
      path: imeConfigPath(environment),
      read: () => readImeSettings(environment),
      providers: () => providers,
      save: async (next) => {
        await writeImeSettings(next, environment)
        return await readImeSettings(environment)
      },
    },
  })
  process.stdout.write(`${JSON.stringify({ ready: true, url: server.url })}\n`)
  const stop = async (): Promise<void> => {
    await server.close().catch(() => undefined)
    await controller.dispose().catch(() => undefined)
    process.exit(0)
  }
  process.on('SIGTERM', () => { void stop() })
  process.on('SIGINT', () => { void stop() })
  await server.closed
  await controller.dispose().catch(() => undefined)
  process.exit(0)
}

async function commandSettingsWeb(environment: NodeJS.ProcessEnv): Promise<void> {
  const existing = await readSettingsWebRuntime(environment)
  if (existing !== undefined && await pingSettingsWeb(existing)) {
    await openInBrowser(existing.url, environment)
    return
  }
  const entry = process.argv[1]
  if (entry === undefined) throw new Error('cannot locate the IME helper entry for the settings page')
  const child = spawn(process.execPath, [entry, 'settings-serve'], {
    detached: true,
    stdio: 'ignore',
    windowsHide: true,
    env: environment,
  })
  child.unref()
  const deadline = Date.now() + 8_000
  let runtime = await readSettingsWebRuntime(environment)
  while (Date.now() < deadline) {
    await new Promise(resolve => setTimeout(resolve, 100))
    runtime = await readSettingsWebRuntime(environment)
    if (runtime !== undefined && await pingSettingsWeb(runtime)) break
    runtime = undefined
  }
  if (runtime === undefined) throw new Error('the IME settings page did not start')
  await openInBrowser(runtime.url, environment)
}

async function commandPrepare(environment: NodeJS.ProcessEnv, args: string[]): Promise<void> {
  const session = new ImeSession({
    environment,
    onEvent: (event) => {
      if (event.type === 'error' || event.type === 'state' || event.type === 'prepare') {
        process.stderr.write(`${JSON.stringify(event)}\n`)
      }
    },
  })
  await session.init()
  try {
    const providerId = args[0] !== undefined && !args[0].startsWith('-') ? args[0] : undefined
    await session.prepare(providerId)
    if (args.includes('--wait')) {
      const deadline = Date.now() + 15 * 60_000
      for (;;) {
        const status = await session.status() as { preparation?: { phase?: string } }
        const phase = status.preparation?.phase
        if (phase === 'ready' || phase === 'standby') break
        if (phase === 'failed' || phase === 'unprepared') throw new Error(`speech-multi preparation ended as ${phase}`)
        if (Date.now() > deadline) throw new Error('speech-multi preparation timed out')
        await new Promise((resolve) => setTimeout(resolve, 500))
      }
    }
    printJson(await session.localStatus())
  } finally {
    await session.dispose()
  }
}

async function commandProbe(environment: NodeJS.ProcessEnv): Promise<void> {
  const dataRoot = dataRootFor(environment)
  const shared = await readSharedConfig(dataRoot)
  const visible = resolveVisibleProviders(sharedToConfig(shared), { platform: process.platform, logger: { info: () => {}, warn: () => {} } })
  const settings = await readImeSettings(environment)
  printJson({
    platform: process.platform,
    dataRoot,
    sharedConfig: sharedConfigPath(dataRoot),
    sharedConfigExists: existsSync(sharedConfigPath(dataRoot)),
    settingsPath: imeConfigPath(environment),
    settings,
    defaultProviderId: visible.defaultImeProviderId,
    providers: visible.all.map((provider) => provider.descriptor.id),
    recorders: readRecorderAvailability(environment),
    audioDevices: await readAudioDevices(environment),
    helperNode: process.execPath,
    helperEntry: process.argv[1],
    fcitx5DataDirs: (environment.XDG_DATA_DIRS ?? '').split(':').filter((entry) => entry.length > 0),
  })
}

async function readAudioDevices(environment: NodeJS.ProcessEnv): Promise<string[]> {
  const arecord = findOnPath('arecord', environment)
  if (arecord === undefined) return []
  const { execFile } = await import('node:child_process')
  return await new Promise<string[]>((resolve) => {
    execFile(arecord, ['-l'], { timeout: 2_000 }, (error, stdout) => {
      if (error !== null) resolve([])
      else resolve(stdout.split('\n').filter((line) => line.startsWith('card ')))
    })
  })
}

/** Run the IME helper CLI. */
export async function runCli(argv: readonly string[] = process.argv.slice(2), environment: NodeJS.ProcessEnv = process.env): Promise<void> {
  const [command, ...args] = argv
  switch (command) {
    case 'serve':
      await commandServe(environment, args)
      return
    case 'providers':
      await commandProviders(environment)
      return
    case 'config':
      await commandConfig(environment, args)
      return
    case 'locks':
      await commandLocks(environment, args)
      return
    case 'prepare':
      await commandPrepare(environment, args)
      return
    case 'probe':
      await commandProbe(environment)
      return
    case 'settings-ui':
      await runSettingsUi(environment)
      return
    case 'settings-web':
      await commandSettingsWeb(environment)
      return
    case 'settings-serve':
      await commandSettingsServe(environment)
      return
    case undefined:
    case 'help':
    case '--help':
      process.stdout.write('usage: ime-helper <serve|providers|config|locks|prepare|probe|settings-ui|settings-web|settings-serve> [args]\n')
      return
    default:
      throw new Error(`unknown IME helper command: ${command}`)
  }
}
