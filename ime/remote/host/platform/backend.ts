import type { KeyPath } from '../../shared/protocol.ts'

/**
 * The contract every platform implements.
 *
 * A platform is one directory under `platform/`, exporting a single `create()`
 * that returns this interface. Nothing outside that directory knows which OS it
 * is: the host asks for a backend, gets either one or null, and calls three
 * methods. Adding a platform means adding a directory — no existing file is
 * edited, which is the whole point of the shape.
 *
 * The type is not decoration. It is what makes the shape hold: an implementation
 * that drifts from it fails to compile, which is how a transport for one OS can
 * be added without anyone having to remember this file exists.
 */

/**
 * What the user must do to make the remote reachable.
 *
 * The three platforms disagree about this in a way no shared code can paper
 * over: Linux grants a udev rule, macOS grants Input Monitoring in System
 * Settings, Windows usually grants nothing. So a platform states the answer and
 * the settings page renders it verbatim.
 */
export interface AccessStep {
  /** Sentence describing the step, shown above whatever it offers. */
  readonly label: string
  /**
   * Shell command to run, when the fix is one.
   *
   * Absent when the fix is a switch in a settings window: inventing a command
   * for a GUI toggle would send the user looking for something that does not
   * exist.
   */
  readonly command?: string
  /**
   * A file the user must install themselves, when that is the fix.
   *
   * Some fixes are a file the system has to accept through its own interface:
   * macOS no longer installs a configuration profile from the command line, and
   * a profile that lowers a privacy setting should be the user's own deliberate
   * act anyway. Offering the file is the whole of the step — there is no command
   * to copy, and offering one sends people to a `sudo` invocation the system
   * rejects.
   */
  readonly file?: AccessFile
}

/** A file the settings page offers for download. */
export interface AccessFile {
  /** Where the host serves it. */
  readonly href: string
  /** What to save it as. */
  readonly name: string
  /** How the user installs it, in the platform's own words. */
  readonly hint: string
}

/** What the settings page is told about this platform. */
export interface AccessState {
  /** `ready` when nothing stands in the way. */
  readonly state: 'ready' | 'needs' | 'unsupported' | 'unknown'
  /** Why it is not ready, in the platform's own terms. */
  readonly detail?: string
  /** The steps that make it ready, in order. */
  readonly steps?: readonly AccessStep[]
}

/** Whether the system still hands media keys to a player. */
export type MediaKeyState = 'on' | 'off'

/**
 * A switch that lives in the system rather than in the remote.
 *
 * The action is a command, not a call this process makes: a command is the one
 * form a terminal, an SSH session and a script all understand, and one that
 * needs a password asks for it in the user's own shell instead of through the
 * host. The platform decides whether the switch exists at all — its effect is
 * not scoped to the remote, so a machine whose device and system profile was
 * never measured must not offer it.
 */
export interface MediaKeySwitch {
  /**
   * Read the current state and the single command that changes it.
   * @returns the state and its command, or null when this machine has no
   *   measured switch to offer.
   */
  describe(): Promise<{ readonly state: MediaKeyState; readonly command: string } | null>
}

/**
 * How a key report reached the host.
 *
 * One definition, in the shared contract: the page and the host both speak it,
 * and a shape defined twice is a shape that drifts.
 */
export type { KeyPath }

/** One remote that the host has seen. */
export interface Remote {
  /** Bluetooth address, upper-case with colons. */
  readonly address: string
  /** The name the device reports, for a person to recognise. */
  readonly name: string
  /** The device node carrying its reports. */
  readonly path: string
}

/**
 * Which remote actually delivered one frame or report.
 *
 * Transports supply this provenance so the shared session can enforce device
 * assignment on every platform: data attributed to a remote other than the
 * session's selected address is ignored before it reaches a voice episode or
 * key edge. A transport that cannot attribute data (a test double) omits it.
 */
export interface RemoteFrameSource {
  /** Bluetooth address of the device that produced this data. */
  readonly address: string
  /** Platform-local handle (BlueZ characteristic path, GATT UUID, HID node). */
  readonly channel?: string
}

/**
 * One open ATVV conversation.
 *
 * `ended` is here for the same reason it is on {@link KeyTransport}, and its
 * absence was a real defect: the remote sleeps, CoreBluetooth drops the link,
 * and a session that cannot hear that keeps believing it is connected. The two
 * transports of one platform must not disagree about how they report the end —
 * when only one of them had the signal, only one of them recovered.
 */
export interface VoiceTransport {
  /** Send one command frame to the remote. */
  write(data: Uint8Array): boolean
  /**
   * Resolves when the conversation is over, for any reason.
   *
   * A sleeping remote is the ordinary cause, so this is a signal rather than an
   * exception: the caller reconnects instead of treating it as a failure.
   */
  readonly ended: Promise<void>
  /** Release the connection. */
  close(): void
}

/**
 * One open raw-report stream.
 *
 * `ended` is part of the contract rather than an implementation detail: a remote
 * that sleeps closes its node, and a host that cannot hear that would read from a
 * dead handle until it is restarted. Ending is normal here, so it is reported
 * rather than thrown.
 */
export interface KeyTransport {
  /** Where the reports come from, for diagnostics. */
  readonly path: string
  /** Resolves when the stream stops, for any reason. */
  readonly ended: Promise<void>
  /** Release the device. */
  close(): void
}

/** How this platform opens the remote's microphone. */
export interface VoiceLinkFactory {
  /**
   * Open the audio transport.
   * @param address - Bluetooth address of the remote.
   * @param handlers - receives every notification, audio and control alike.
   */
  openVoice(
    address: string,
    handlers: { onFrame: (data: Uint8Array, source?: RemoteFrameSource) => void },
  ): Promise<VoiceTransport>
}

/** How this platform opens the remote's keys. */
export interface KeyLinkFactory {
  /**
   * Open the key transport.
   * @param address - Bluetooth address of the same remote.
   * @param handlers - receives each raw report, report id included, and a note
   *   when a platform has to change which path carries them.
   */
  openKeys(
    address: string,
    handlers: {
      onReport: (data: Uint8Array, source?: RemoteFrameSource) => void
      /** Which path is carrying the keys, once one of them starts to. */
      onPath?: (path: KeyPath) => void
      /** No path can produce a key on this machine, and why. */
      onSilent?: (reason: string) => void
    },
  ): Promise<KeyTransport>
}

/** How this platform answers "which remote". */
export interface Discovery {
  /**
   * Every remote currently connected, for the settings page.
   *
   * A platform may answer at once, as Linux does from its sysfs walk, or after
   * asking the system, as macOS does. The host awaits either; the union is what
   * lets a slow source answer without blocking the event loop.
   */
  list(options?: { readonly fresh?: boolean }): Remote[] | Promise<Remote[]>
  /**
   * Which remote to use, given the last choice.
   * @param chosen - the address last selected, if any.
   * @returns the address to use, or null when a choice is needed.
   */
  choose(chosen: string | null | undefined): string | null | Promise<string | null>
}

/** How this platform answers "may this account reach the remote". */
export interface AccessProbe {
  /**
   * Report whether this account may reach the remote.
   * @param address - the chosen remote, when one has been chosen.
   * @param options - `fresh` skips any cached answer, for the settings page's own
   *   "Check again" button.
   */
  access(address?: string | null, options?: { readonly fresh?: boolean }): Promise<AccessState>
}

/**
 * What a platform must provide: four strategies, one per question the host asks.
 *
 * The split is the point. A platform file reads as "this is how THIS system
 * answers these four", the host depends on the whole set, and a capability the
 * host does not need yet cannot force every platform to stub it.
 */
export interface Backend extends VoiceLinkFactory, KeyLinkFactory, Discovery, AccessProbe {
  /** The OS this backend serves, as `process.platform` spells it. */
  readonly platform: string
  /**
   * The system media-key switch, when this machine was measured to have one.
   *
   * Optional on purpose: a platform without it offers nothing to the settings
   * page, so the page cannot show an instruction that belongs to another OS.
   */
  readonly mediaKeys?: MediaKeySwitch
  /**
   * The firmware the remote at this address reports, when the platform can say.
   *
   * Optional on purpose: the voice profile is chosen per connection, and a
   * platform that cannot report a firmware leaves the reference profile in place
   * rather than guessing a batch.
   */
  readonly firmware?: (address: string) => Promise<string | null>
}
// ── Constructors a platform uses, so the vocabulary stays in one place ──────

/** Nothing to do. */
export const READY: AccessState = Object.freeze({ state: 'ready' })

/**
 * Build a state that asks the user to do something.
 * @param detail - why it is not ready.
 * @param steps - what makes it ready.
 * @returns the state.
 */
export function needs(detail: string, steps: readonly AccessStep[]): AccessState {
  return { state: 'needs', detail, steps }
}

/** Names a person recognises, so a platform does not have to spell its own. */
const DISPLAY_NAME: Readonly<Record<string, string>> = Object.freeze({
  darwin: 'macOS',
  win32: 'Windows',
  linux: 'Linux',
})

/**
 * Describe a platform this build has no backend for.
 * @param platform - the running platform.
 * @returns the state the page renders.
 */
export function unsupported(platform: string): AccessState {
  const name = DISPLAY_NAME[platform] ?? platform
  return { state: 'unsupported', detail: `the ${name} backend is not implemented yet` }
}
