/**
 * Command-line entry for the IME helper.
 *
 * The native shells start `serve`; the other subcommands provide diagnostics, CLI configuration,
 * lock inspection, and the unified local Web settings center (`settings-web` / `settings-serve`).
 */
import { existsSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { connect } from 'node:net'
import { createInterface } from 'node:readline/promises'
import { defaultDataRoot } from '../../src/config.ts'
import { resolveVisibleProviders } from '../../src/engine/catalog.ts'
import { inspectProviderLocal } from '../../src/engine/local-inspect.ts'
import { readSharedConfig, sharedToConfig, sharedConfigPath } from '../../src/engine/shared-config.ts'
import { clearPrepareLock, listPrepareLocks } from '../../src/engine/prepare-lock.ts'
import { withSuppliedRuntime } from '../../src/gpu/host.ts'
import { findOnPath, listAudioInputDevices } from './recorder.ts'
import {
  FLOATING_MIC_SIZE_MAX,
  FLOATING_MIC_SIZE_MIN,
  imeConfigPath,
  readImeSettings,
  writeImeSettings,
  type ImeSettings,
} from './settings.ts'
import { ImeServer, imeServerSocketPath } from './server.ts'
import { ImeSession, type ImeProviderStatus, type ImeSessionEvent } from './session.ts'
import { ImeStatusNotifier } from './status-notifier.ts'
import { IpcTriggerSource, TriggerHub } from './triggers.ts'
import {
  launchUrlForRuntime,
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

async function readImeProviderStatuses(environment: NodeJS.ProcessEnv): Promise<{
  readonly options: readonly { readonly id: string; readonly name: string }[]
  readonly details: readonly ImeProviderStatus[]
  readonly defaultProviderId: string | undefined
}> {
  const dataRoot = dataRootFor(environment)
  const shared = await readSharedConfig(dataRoot)
  const config = withSuppliedRuntime(sharedToConfig(shared), environment)
  const visible = resolveVisibleProviders(config, {
    platform: process.platform,
    logger: { info: () => {}, warn: () => {} },
  })
  const details = await Promise.all(visible.all.map(async (resolved): Promise<ImeProviderStatus> => ({
    id: resolved.descriptor.id,
    name: resolved.descriptor.displayName,
    device: resolved.descriptor.device,
    runtime: resolved.descriptor.runtime,
    expectedMemoryBytes: resolved.descriptor.expectedMemoryBytes,
    requiredBytes: resolved.descriptor.requiredBytes,
    recommendedDiskBytes: resolved.descriptor.recommendedDiskBytes,
    preparation: await inspectProviderLocal(resolved.descriptor, config, resolved),
  })))
  return {
    options: visible.all.map(provider => ({
      id: provider.descriptor.id,
      name: provider.descriptor.displayName,
    })),
    details,
    defaultProviderId: visible.defaultImeProviderId,
  }
}

/**
 * Best-effort control message sent to a running `serve` helper when a standalone
 * `settings-serve` or CLI process edits the IME config or requests preparation.
 */
async function sendControlMessage(environment: NodeJS.ProcessEnv, payload: Record<string, unknown>): Promise<boolean> {
  const socketPath = imeServerSocketPath(environment)
  return await new Promise<boolean>((resolve) => {
    let settled = false
    const finish = (ok: boolean): void => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      socket.destroy()
      resolve(ok)
    }
    const socket = connect(socketPath)
    const timer = setTimeout(() => finish(false), 600)
    timer.unref?.()
    socket.once('error', () => finish(false))
    socket.once('connect', () => {
      socket.write(`{"type":"writer"}\n${JSON.stringify(payload)}\n`, () => {
        setTimeout(() => finish(true), 40).unref?.()
      })
    })
  })
}

async function commandProviders(environment: NodeJS.ProcessEnv): Promise<void> {
  const dataRoot = dataRootFor(environment)
  const settings = await readImeSettings(environment)
  const shared = await readSharedConfig(dataRoot)
  const config = withSuppliedRuntime(sharedToConfig(shared), environment)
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
    else if (key === 'floatingMicSize') {
      const value = Math.round(Number(raw))
      if (!Number.isFinite(value) || value < FLOATING_MIC_SIZE_MIN || value > FLOATING_MIC_SIZE_MAX) {
        throw new Error(`floatingMicSize must be between ${FLOATING_MIC_SIZE_MIN} and ${FLOATING_MIC_SIZE_MAX}`)
      }
      settings = { ...current, floatingMicSize: value }
    } else if (key === 'hudEnabled') settings = { ...current, hudEnabled: raw === 'true' || raw === '1' }
    else if (key === 'hotwordsEnabled') settings = { ...current, hotwordsEnabled: raw === 'true' || raw === '1' }
    else if (key === 'vadAutoStop') settings = { ...current, vadAutoStop: raw === 'true' || raw === '1' }
    else if (key === 'hotwords') settings = { ...current, hotwords: raw.split(',').map((term) => term.trim()).filter((term) => term.length > 0) }
    else if (key === 'hotwordsModels') settings = { ...current, hotwordsModels: raw.split(',').map((term) => term.trim()).filter((term) => term.length > 0) }
    else if (key === 'microphone') settings = { ...current, microphone: raw.length === 0 ? null : raw }
    else if (key === 'maxRecordingSeconds') settings = { ...current, maxRecordingSeconds: raw.length === 0 ? null : Number(raw) }
    else throw new Error(`unknown IME setting: ${key}`)
    await writeImeSettings(settings, environment)
    await sendControlMessage(environment, { type: 'reload' })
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
  let shuttingDown = false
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
  const shutdown = async (): Promise<void> => {
    if (shuttingDown) return
    shuttingDown = true
    detach()
    hub.dispose()
    await remote?.dispose().catch(() => undefined)
    await settingsWeb?.close().catch(() => undefined)
    await notifier.dispose().catch(() => undefined)
    await server?.close().catch(() => undefined)
    await session.dispose().catch(() => undefined)
    process.exit(0)
  }
  server = new ImeServer({
    session,
    onTrigger: (action) => keyboard.feed(action),
    onShutdown: shutdown,
    ...socketPath === undefined ? {} : { socketPath },
    environment,
  })
  await server.listen()
  remote = new RemoteController({
    environment,
    live: true,
    ime: {
      toggleDictation: async () => { await session.toggleLocalDictation('remote') },
      cancelDictation: async () => { await session.cancel() },
      confirmDictation: async () => { await session.confirm() },
      prepareProvider: async () => { await session.prepare() },
      openSettings: async () => {
        if (settingsWeb !== undefined) await openInBrowser(settingsWeb.createLaunchUrl(), environment)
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
        dataRoot: session.root,
        read: () => readImeSettings(environment),
        providers: () => session.providerOptions,
        providerStatuses: () => session.providerStatuses(),
        selectedProviderId: () => session.provider.id,
        unavailableError: () => session.unavailableError,
        prepare: (providerId) => session.prepare(providerId),
        cancelPrepare: () => session.cancelPrepare(),
        resetMicPosition: async () => {
          await session.setFloatingMicPosition(null)
          return session.currentSettings
        },
        microphones: () => listAudioInputDevices(environment),
        diagnostics: async () => ({
          platform: process.platform,
          dataRoot: session.root,
          sharedConfig: sharedConfigPath(session.root),
          sharedConfigExists: existsSync(sharedConfigPath(session.root)),
          recorders: readRecorderAvailability(environment),
          helperConnected: true,
        }),
        save: async (next) => {
          await writeImeSettings(next, environment)
          await session.reloadSettings()
          return await readImeSettings(environment)
        },
      },
    })
  } catch (error) {
    process.stderr.write(`remote settings page unavailable: ${error instanceof Error ? error.message : String(error)}\n`)
  }
  process.stdout.write(`${JSON.stringify({
    ready: true,
    socket: server.socketPath,
    providerId: session.provider.id,
    ...(settingsWeb === undefined ? {} : { settingsWeb: settingsWeb.url }),
  })}\n`)
  process.on('SIGTERM', () => { void shutdown() })
  process.on('SIGINT', () => { void shutdown() })
  process.on('beforeExit', () => { void shutdown() })
}

async function commandSettingsServe(environment: NodeJS.ProcessEnv): Promise<void> {
  const dataRoot = dataRootFor(environment)
  const initialProviders = await readImeProviderStatuses(environment)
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
      dataRoot,
      read: () => readImeSettings(environment),
      providers: () => initialProviders.options,
      providerStatuses: async () => (await readImeProviderStatuses(environment)).details,
      selectedProviderId: () => initialProviders.defaultProviderId,
      prepare: async (providerId) => {
        if (await sendControlMessage(environment, { type: 'prepare', ...(providerId === undefined ? {} : { providerId }) })) {
          return
        }
        const entry = process.argv[1]
        if (entry === undefined) throw new Error('cannot locate IME helper entry to prepare model')
        const childArgs = [entry, 'prepare', ...(providerId === undefined ? [] : [providerId])]
        const child = spawn(process.execPath, childArgs, { detached: true, stdio: 'ignore', windowsHide: true, env: environment })
        child.unref()
      },
      cancelPrepare: async () => {
        await sendControlMessage(environment, { type: 'cancel-prepare' })
      },
      resetMicPosition: async () => {
        const current = await readImeSettings(environment)
        const next: ImeSettings = { ...current, floatingMicPosition: null }
        await writeImeSettings(next, environment)
        await sendControlMessage(environment, { type: 'reset-mic-position' })
        return next
      },
      microphones: () => listAudioInputDevices(environment),
      diagnostics: async () => ({
        platform: process.platform,
        dataRoot,
        sharedConfig: sharedConfigPath(dataRoot),
        sharedConfigExists: existsSync(sharedConfigPath(dataRoot)),
        recorders: readRecorderAvailability(environment),
        helperConnected: false,
      }),
      save: async (next) => {
        await writeImeSettings(next, environment)
        await sendControlMessage(environment, { type: 'reload' })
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
    const launchUrl = await launchUrlForRuntime(existing)
    await openInBrowser(launchUrl, environment)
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
  const launchUrl = await launchUrlForRuntime(runtime)
  await openInBrowser(launchUrl, environment)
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
  const config = withSuppliedRuntime(sharedToConfig(shared), environment)
  const visible = resolveVisibleProviders(config, { platform: process.platform, logger: { info: () => {}, warn: () => {} } })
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
    audioDevices: await listAudioInputDevices(environment),
    helperNode: process.execPath,
    helperEntry: process.argv[1],
    fcitx5DataDirs: (environment.XDG_DATA_DIRS ?? '').split(':').filter((entry) => entry.length > 0),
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
    case 'settings-web':
      await commandSettingsWeb(environment)
      return
    case 'settings-serve':
      await commandSettingsServe(environment)
      return
    case undefined:
    case 'help':
    case '--help':
      process.stdout.write('usage: ime-helper <serve|providers|config|locks|prepare|probe|settings-web|settings-serve> [args]\n')
      return
    default:
      throw new Error(`unknown IME helper command: ${command}`)
  }
}
