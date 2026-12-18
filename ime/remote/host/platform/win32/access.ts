/**
 * What Windows needs before its keys can be read.
 *
 * Voice and discovery need nothing beyond the helper. The key path uses the
 * BthPort ETW stream, which Windows only fills with HID payloads after the
 * documented `EtwLogSensitiveData` settings are present. The settings page shows
 * a copyable command instead of this process ever asking for elevation.
 */
import { execFile } from 'node:child_process'
import { needs, READY, type AccessState } from '../backend.ts'
import { presenceOf } from '../../core/access-flow.ts'
import { discover } from './devices.ts'
import { readWindowsFirmware, windowsRemoteHelperProblem } from './helper-process.ts'

const ETW_PARAMETERS = 'HKLM\\SYSTEM\\CurrentControlSet\\Services\\BthPort\\Parameters'

/** The one-time elevated command the settings page offers for copying. */
export const ETW_COMMAND = [
  "$ErrorActionPreference = 'Stop'",
  "$p = 'HKLM:\\SYSTEM\\CurrentControlSet\\Services\\BthPort\\Parameters'",
  'Set-ItemProperty -Path $p -Name EtwLogSensitiveData -Value 1 -Type DWord',
  'Set-ItemProperty -Path $p -Name MaxEtwBytes -Value 1024 -Type DWord',
  'Set-ItemProperty -Path $p -Name EtwDropLargeEvents -Value 0 -Type DWord',
  'Get-PnpDevice -Class Bluetooth -PresentOnly | Where-Object { $_.InstanceId -match \'^(USB|PCI)\' } | ForEach-Object { pnputil.exe /restart-device "$($_.InstanceId)" }',
].join('\n')

/**
 * Read one DWORD value from `reg query` output.
 * @param text - the command's stdout.
 * @param name - the value name.
 * @returns its numeric value, or null when absent.
 */
export function dwordFromRegQuery(text: string, name: string): number | null {
  const match = new RegExp(`^\\s*${name}\\s+REG_DWORD\\s+0x([0-9a-f]+)\\s*$`, 'imu').exec(text)
  if (match === null) return null
  const value = Number.parseInt(match[1] ?? '', 16)
  return Number.isFinite(value) ? value : null
}

/**
 * The ETW settings are complete only when all three measured values are present:
 * sensitive payloads enabled, enough captured bytes for an 8-byte report, and
 * large events not dropped.
 * @param text - the registry query's output.
 * @returns whether the three required values hold.
 */
export function etwSettingsOk(text: string): boolean {
  return (
    dwordFromRegQuery(text, 'EtwLogSensitiveData') === 1 &&
    (dwordFromRegQuery(text, 'MaxEtwBytes') ?? 0) >= 1024 &&
    dwordFromRegQuery(text, 'EtwDropLargeEvents') === 0
  )
}

/** Ask the registry whether BthPort will include the HID payload in ETW. */
export async function etwConfigured(): Promise<boolean> {
  const text = await new Promise<string>((resolve, reject) => {
    execFile(
      'reg.exe',
      ['query', ETW_PARAMETERS],
      { encoding: 'utf8', timeout: 5_000 },
      (error, stdout) => {
        if (error !== null) reject(error)
        else resolve(String(stdout))
      },
    )
  }).catch(() => '')
  return etwSettingsOk(text)
}

/**
 * Report the permission state the settings page renders.
 * @param address - remembered remote, when there is one.
 * @returns ready, needs with the exact copyable command, or a presence problem.
 */
export async function probeAccess(address?: string | null): Promise<AccessState> {
  const problem = windowsRemoteHelperProblem()
  if (problem !== null) {
    return needs(problem, [{ label: 'Run the Windows package build (or set DSH_SPEECH_REMOTE_HELPER), then press “Check again”.' }])
  }
  const presence = presenceOf(await discover(), address)
  if (presence.kind !== 'chosen') return presence.state
  // Only the 26.2/A0 batch needs ETW for its keys; ordinary batches read their
  // HID node directly and the microphone always uses GATT, so they need no
  // system setting at all.
  const firmware = await readWindowsFirmware(presence.remote.address).catch(() => null)
  if (firmware !== null && !firmware.startsWith('26.2')) return READY
  if (!(await etwConfigured())) {
    return needs(
      'Windows withholds the 26.2/A0 remote’s key reports from HID user mode. Enable BthPort ETW once to read them.',
      [
        {
          label:
            'Run this once in an elevated PowerShell (it enables the BthPort ETW payload and restarts the Bluetooth adapter; restart Windows if asked), then press “Check again”.',
          command: ETW_COMMAND,
        },
      ],
    )
  }
  return READY
}
