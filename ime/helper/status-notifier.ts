/**
 * Desktop notification for the IME's transient status.
 *
 * The fcitx5 inline preedit is not visible in every application, so recording/transcribing
 * state is mirrored through the desktop notification service. The notification is owned by
 * one helper process and replaced/closed as the session moves between states.
 */
import { spawn } from 'node:child_process'
import type { ImeSessionEvent, TriggerSourceKind } from './session.ts'

/** Options for the status notifier. */
export interface ImeStatusNotifierOptions {
  readonly environment?: NodeJS.ProcessEnv | undefined
  readonly notifySendCommand?: string | undefined
  readonly closeCommand?: string | undefined
  readonly platform?: NodeJS.Platform | undefined
}

interface StatusPresentation {
  readonly body: string
  readonly urgency: 'low' | 'normal'
  readonly timeout: number
}

/** Mirror IME state changes to a transient desktop notification. */
export class ImeStatusNotifier {
  private readonly environment: NodeJS.ProcessEnv
  private readonly notifySendCommand: string
  private readonly closeCommand: string
  private readonly enabled: boolean
  private notificationId: string | undefined
  private errorVisibleUntil = 0
  private queue: Promise<void> = Promise.resolve()

  constructor(options: ImeStatusNotifierOptions = {}) {
    this.environment = options.environment ?? process.env
    this.notifySendCommand = options.notifySendCommand ?? 'notify-send'
    this.closeCommand = options.closeCommand ?? 'busctl'
    // macOS mirrors states into the client's marked text; Windows shows them in
    // the tray tooltip and in TSF composition. Neither has notify-send/busctl.
    const platform = options.platform ?? process.platform
    this.enabled = platform !== 'darwin' && platform !== 'win32'
  }

  /** Consume one session event. Other event types are ignored. */
  handle(event: ImeSessionEvent): void {
    if (!this.enabled) return
    if (event.type === 'state') {
      if (event.state === 'idle') {
        if (event.preserveError === true || Date.now() < this.errorVisibleUntil) return
        this.errorVisibleUntil = 0
        this.enqueue(() => this.close())
        return
      }
      this.errorVisibleUntil = 0
      const presentation = this.presentationFor(event.state, event.triggerSource)
      if (presentation !== undefined) this.enqueue(() => this.show(presentation))
      return
    }
    if (event.type === 'error') {
      const timeout = event.expiresMs ?? 5000
      this.errorVisibleUntil = Date.now() + timeout
      this.enqueue(() => this.show({
        body: `语音输入失败：${event.message}`,
        urgency: 'normal',
        timeout,
      }))
    }
  }

  /** Close any outstanding notification when the helper exits. */
  dispose(): Promise<void> {
    if (!this.enabled) return Promise.resolve()
    this.errorVisibleUntil = 0
    this.enqueue(() => this.close())
    return this.queue
  }

  private presentationFor(state: string, triggerSource?: TriggerSourceKind): StatusPresentation | undefined {
    switch (state) {
      case 'recording':
        return {
          body: triggerSource === undefined || triggerSource === 'hold-key'
            ? '● 录音中… 松开结束'
            : '● 录音中… 再次点击或按键结束',
          urgency: 'normal',
          timeout: 0,
        }
      case 'transcribing':
        return { body: '… 识别中', urgency: 'low', timeout: 0 }
      case 'preparing':
      case 'loading':
        return { body: '… 准备中', urgency: 'low', timeout: 0 }
      case 'preview':
        return { body: '识别完成，请选择上屏或取消', urgency: 'normal', timeout: 0 }
      default:
        return undefined
    }
  }

  private enqueue(task: () => Promise<void>): void {
    this.queue = this.queue.then(task).catch(() => undefined)
  }

  private async show(presentation: StatusPresentation): Promise<void> {
    const args = [
      '--app-name=DSH 语音输入',
      '--icon=audio-input-microphone',
      `--urgency=${presentation.urgency}`,
      `--expire-time=${presentation.timeout}`,
      '--print-id',
      '--transient',
      ...(this.notificationId === undefined ? [] : [`--replace-id=${this.notificationId}`]),
      '语音输入',
      presentation.body,
    ]
    const output = await this.run(this.notifySendCommand, args)
    const id = output?.trim().split(/\s+/).pop()
    if (id !== undefined && /^\d+$/.test(id)) this.notificationId = id
  }

  private async close(): Promise<void> {
    const id = this.notificationId
    this.notificationId = undefined
    if (id === undefined) return
    await this.run(this.closeCommand, [
      '--user',
      'call',
      'org.freedesktop.Notifications',
      '/org/freedesktop/Notifications',
      'org.freedesktop.Notifications',
      'CloseNotification',
      'u',
      id,
    ])
  }

  private run(command: string, args: readonly string[]): Promise<string | undefined> {
    return new Promise((resolve) => {
      let stdout = ''
      const child = spawn(command, args, {
        env: this.environment,
        stdio: ['ignore', 'pipe', 'ignore'],
      })
      child.stdout?.setEncoding('utf8')
      child.stdout?.on('data', (chunk: string) => { stdout += chunk })
      child.on('error', () => resolve(undefined))
      child.on('close', (code) => resolve(code === 0 ? stdout : undefined))
    })
  }
}
