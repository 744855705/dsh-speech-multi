# System IME (fcitx5 / Windows / macOS) — structure, build, and remote control

This directory is the **IME-only** half of the repository. It ships separately from the DSH
speech plugin and is intentionally not listed in the root `package.json` `files` array. The IME
build consumes the shared speech engine from `src/engine/` directly, so changes to the engine do
not have to be copied or maintained twice.

## Layout

| Path | Responsibility |
|---|---|
| `src/engine/` | Shared pure-Node speech engine (plugin and IME use the same source). |
| `src/` (rest) | DSH plugin entry, providers, DSH adapter. **Not** part of the IME. |
| `ime/helper/` | Node IME helper: session, local recorder, trigger hub, settings, local settings web server. |
| `ime/remote/host/core`, `devices`, `platform` | G9N9N protocol, voice/key sessions and platform transports copied from the authorized `dsh-g9n9n-remote` sources. |
| `ime/remote/actions/` | Platform-independent action executor plus Linux (uinput), Windows (helper/SendInput) and macOS (CGEvent bridge) action backends. |
| `ime/remote/config.ts`, `controller.ts` | IME-owned remote settings and the optional device-link controller. |
| `ime/settings-web/` | Local browser settings page (SVG remote diagram, device picker, key editor). |
| `ime/linux/` | fcitx5 C++ addon, config schema, IBus skeleton and desktop entry. |
| `ime/windows/` | Windows tray/TSF code, microphone icon, WASAPI recorder, Web settings entry, and the native remote helper. |
| `ime/macos/` | macOS InputMethodKit input method (Swift): controller/runtime, local recording and CGEvent bridge, Info.plist. |

The DSH plugin package contains `lib/` and `src/` only; IME sources and compiled IME artifacts
live under `ime/` and are excluded from the package. `package.json` `files` has no `ime` entry and
the old `lib/ime-helper/` output was removed.

## Build

```bash
pnpm typecheck        # plugin + IME TypeScript
pnpm build            # DSH plugin only → lib/
pnpm build:ime        # IME TypeScript → ime/dist/imelib/ (shared engine + helper + remote)
pnpm test
node ime/build-linux-package.mjs           # staged Linux payload; does not install
```

`ime/build-linux-package.mjs` runs `pnpm build:ime`, builds the fcitx5 addon, and writes a staged
tree under `ime/dist/linux/`. It copies `ime/settings-web/` into the payload. The Windows package
builder (`ime/build-windows-package.mjs`, run on Windows) uses the same IME build, compiles the
native targets with CMake, and copies the remote helper to `app/native/` when it was produced.
On macOS the helper source can be compiled separately with
`node ime/scripts/build-darwin-helper.mjs` (Xcode command line tools required). The macOS IME
bundle builder is `node ime/build-macos-package.mjs`; see `ime/macos/README.md`.

## Remote control

The remote is a **G9N9N (“Chromecast Remote”)** accessed through the IME helper. It is not merged
into the DSH speech plugin; the DSH remote plugin and this IME remote can bind different physical
remotes. The IME does not try to detect or arbitrate a conflict.

### Defaults and explicit selection

- `enabled` is `false` by default.
- `address` is `null` until the user selects a remote in the settings page.
- The remote link is opened only when `enabled` is true **and** an address is explicitly selected.
  The address is never auto-filled, even if only one remote is present, and the controller never
  calls the platform's `choose()` helper.
- The settings page refuses to save an enabled configuration without an address. The server-side
  schema keeps tolerant reading for hand-edited files; such a file simply opens no device link.
- The IME never enumerates or closes another application's handles. If another process has the same
  remote, the connection may fail or both may receive data; that is the user's responsibility.

### Configuration

The IME owns the remote settings in:

```text
~/.config/dsh-speech-ime/remote.json                 # Linux
%APPDATA%\dsh-speech-ime\remote.json                 # Windows
~/Library/Application Support/dsh-speech-ime/remote.json   # macOS
```

`DSH_SPEECH_IME_REMOTE_CONFIG` overrides the path. Nothing is stored in the DSH profile or browser
`localStorage`.

```json
{
  "schemaVersion": 1,
  "enabled": false,
  "address": null,
  "keys": {
    "ok": {
      "takeover": true,
      "action": { "kind": "shortcut", "chord": "Ctrl+Shift+Space" }
    }
  }
}
```

- All 14 HID keys (`power, up, down, left, right, ok, back, home, mute, volume_up, volume_down,
  youtube, netflix, input`) default to **not taken over**.
- The microphone key is not in `keys`; it is **always** taken over and always uses the remote
  microphone. There is no `micMode` switch.
- Every other trigger — the fcitx5 hotkey, keyboard shortcut, or an IME action mapped to a remote
  key — records through the local recorder, i.e. the system default microphone.
- A taken-over key must have an action. Action kinds:
  - `shortcut`: a chord such as `Ctrl+Shift+Space`, `Shift+Enter`, `ArrowUp`, `MediaPlayPause`.
  - `launch`: an application/URL/file target opened by the platform launcher.
  - `ime`: `toggle-dictation`, `cancel-dictation`, `confirm-dictation`, `prepare-provider`,
    `open-settings`.
  - `command`: a user-configured shell command. Only the saved local string is executed; remote
    input is never interpolated into it.
  - `media`: play/pause, next/previous, volume up/down, mute.
- Shortcut and media actions repeat while the key is held (500 ms delay, then 80 ms); launch, IME
  and command actions run once per press.
- Unknown keys and malformed actions are rejected when saving. Tolerant file reading ignores bad
  entries so a hand-edited file cannot prevent the IME from starting.

Configuration changes made through the settings page are applied live. Hand-editing the file while
the helper is running takes effect on the next helper restart or page save.

### Voice pipeline

`ime/remote/controller.ts` runs the copied `VoiceSession` (ATVV over the selected platform's GATT
transport) with the remote microphone mode. An episode is accepted only when its audio is at least
0.3 s; shorter clicks are cancelled without invoking the engine. The finished WAV is passed to the
existing `ImeSession` transcription path, so the engine selection, preparation, hotwords, preview
and commit behavior are unchanged. The addon/Windows tray receives the same state, preedit,
notification and commit events as for local recordings.

### Device assignment

The remote selected in the plugin and the one selected in the IME are independent. Every platform
transport reports the remote address that actually produced a frame or report alongside its
data. The shared rule in `ime/remote/host/core/device-assignment.ts` compares that source with the
session's selected address and drops anything attributed to another remote before it can reach the
voice state machine, key folding, notifications or actions. Linux BlueZ supplies the real device
address parsed from the D-Bus characteristic path (`path_keyword`); Linux hidraw, the macOS
voice/keys wrappers and the Windows helper attach the address they opened. The DSH remote plugin
carries the same shared rule in its own copy of this code; both processes keep working without
detecting or locking against each other.

### Settings page

`dsh-speech-ime-helper settings-web` opens a loopback-only page in the default browser. The page
has a per-run token and can be served by the running helper or by a standalone `settings-serve`
process when the helper is not running. The standalone process never opens remote links and exits
after 30 minutes without requests.

- The enable switch is off by default. The rest of the page is hidden until it is switched on.
- Device selection is manual; multiple remotes are listed by name and Bluetooth address. A saved
  address that is not currently present is shown as “not found” and is never replaced with another
  remote.
- The page draws the G9N9N with its ring, four arrow directions, OK, back/voice/home/mute, YouTube,
  Netflix, power, input-source and volume rocker, and lets each key open its inspector. The
  microphone key is shown as always handled; the ring explains that its four directions are the
  bindable keys.
- Permission panels show the platform's access state and exact commands to copy. Linux currently
  needs the hidraw rule for the remote (shown by the copied access probe) and, for shortcut/media
  injection, `/dev/uinput` access.
- The page is opened from the new **遥控器设置…** button on the fcitx5 addon config page, the
  installed `DSH 语音输入法设置` desktop entry, or the Windows tray **设置...** menu and the
  Start Menu `DSH 语音输入设置` shortcut (both use `entry.js settings-web`; no PowerShell).
- The same page also carries a **语音输入设置** card (visible on every platform once served by
  the IME helper): provider, recognition language, hotkey, hold/toggle trigger mode, auto-commit,
  VAD auto-stop, hotword list and applicable model families. It reads and writes the IME's own
  `config.json` (see `ime/helper/settings.ts` for the path; on macOS it is
  `~/Library/Application Support/dsh-speech-ime/config.json` unless `XDG_CONFIG_HOME` is set).
  Saving applies to a live helper immediately and returns the effective values to the page.
- On macOS the menu item **打开语音输入设置…** in the input method menu launches the same page.

### Linux permissions

The remote key device needs the copied hidraw udev rule; the settings page displays it. Shortcut
and media injection additionally need uinput access. The page prints and copies this rule; it
never writes it:

```sh
sudo tee /etc/udev/rules.d/99-dsh-speech-ime-remote.rules >/dev/null <<'RULE'
SUBSYSTEM=="misc", KERNEL=="uinput", TAG+="uaccess"
RULE
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=misc
```

Without uinput permission, the page shows the keyboard injection panel as needing access; IME
actions and launching applications still work. The settings page is the source of truth for the
current state.

## Platform status

| Platform | Device transports | Actions | Status |
|---|---|---|---|
| Linux | Copied BlueZ/Python ATVV voice and hidraw keys | uinput shortcut/media; `xdg-open` launch; shell/IME actions | Implemented; unit-tested; not installed into the live system or tested with the physical remote in this task. |
| Windows | Copied C++/WinRT helper: BLE GATT voice, firmware-routed raw HID keys, 26.2 BthPort ETW keys bound to the selected voice connection | Tray global-hotkey SendInput fallback; TSF composition/preview; helper `inject`; `cmd /c start` launch; shell/IME actions | Ported from dsh-g9n9n-remote@dbae54a; built and unit-tested on the Windows host; not exercised with a physical remote in this task. |
| macOS | Copied Swift/CoreBluetooth/IOHID helper (`build/darwin/g9n9n-helper`) | CGEvent keyboard/media bridge in the IMK bundle; `open` launch; shell/IME actions | First version written, including an InputMethodKit input method; Swift is not compiled or run in this Linux environment. |

Windows notes:

- `ime/windows/CMakeLists.txt` builds the copied WinRT remote helper as `g9n9n-helper.exe`, along
  with the tray helper, WASAPI recorder and TSF DLL. The Windows package builder copies the
  remote helper to `app/native/g9n9n-helper.exe` and the Node resolver finds it there.
- The Windows remote backend is the current dsh-g9n9n-remote implementation (firmware-based key
  routing, 26.2 ETW connection-handle binding, address attribution). An IME-only `inject <vk>...`
  mode was added to that helper for remote-bound shortcuts and media keys.
- Windows also has a topmost, no-activate floating microphone button (30 px logical, scaled with
  system DPI). Left click toggles local recording through the `toggle-dictation` helper message
  (independent of the hotkey toggle mode); it confirms a preview and can be dragged. Its size is
  adjustable in the Web settings page (floatingMicSize, 20–64 px, default 30, applied live).
  Right click opens a menu (取消录音 / 确认上屏 / 取消预览 when applicable, plus 设置..., 隐藏/显示悬浮窗,
  打开配置目录, 退出). Green/red/grey/blue icons show
  preview/recording/busy/idle. The installer uses `CloseApplications=no`, stops only the input
  method's own processes under `{app}`, and registers a per-build content-hashed TSF DLL
  filename (`onlyifdoesntexist`) so upgrading never asks the user to close DeepSeek Harness or
  other apps.
  In every input-method mode (SendInput fallback and active DSH TSF), a topmost click-through
  no-activate HUD is placed below the caret line (left edge aligned with the caret's left edge and
  top edge at the caret line bottom). It uses the Win32 caret first and the UI Automation
  focused TextPattern selection rectangle for Chromium/Electron windows, with the mouse only
  as a final fallback, clamped to the monitor work area. It shows `● 录音中…` (with the
  trigger-mode ending hint/Esc), `… 识别中`, `… 准备中` and `输入到：<foreground window title>`;
  it also carries the `autoCommit=false` preview text and Enter/Esc hints, refreshes every
  300 ms, and hides on idle or helper disconnect. TSF never draws status or preview text in
  the field; it keeps only an invisible zero-length composition target for final transcript
  insertion (with an `ITfInsertAtSelection` fallback). The installer no
  longer writes a login Startup shortcut, deletes a legacy one during upgrade, and leaves the
  finish-page launch checkbox unchecked; the tray/helper starts when the user launches it
  manually or when the TSF text service is activated by selecting **DSH 语音输入**. Switching
  away from the input method does not stop the tray/helper; it remains running until **退出**.
  Global hotkey/SendInput use without switching input methods and Microsoft Pinyin behavior are
  unchanged.
- The 26.2/A0 batch needs the three BthPort ETW registry values (the settings page shows the
  copyable administrator command and requires a Bluetooth adapter restart). Windows 10 was not
  validated for this ETW path.
 - The tray's global low-level hook is the single hotkey source. The TSF text service owns
  final transcript commits (with an invisible zero-length composition target) while the tray
  owns the unified status/preview HUD in every input-method mode; SendInput remains the
  fallback when no TSF context owns the focused document. `autoCommit=false` shows preview
  text in the same HUD and confirms/cancels through the same Enter/Esc path.

Known IME remote limitation:

- If the remote microphone key is pressed while the IME is already transcribing or showing a
  preview, that press is currently skipped (the settings status records the busy press) instead of
  being queued. Local hotkey recording and transcription look like the previous IME behavior.

Known macOS first-version caveats (to resolve on a Mac):

- The Swift sources in `ime/macos/Sources/` and the copied remote helper have not been
  compiled or run here; `swiftc`/InputMethodKit/CoreGraphics assumptions need device validation.
- Permission attribution (Microphone, Accessibility, Input Monitoring) between the IMK app and
  the Node/remote helpers it spawns must be checked in System Settings on the Mac. The source
  states the intended permissions and the settings page shows each platform's reported state.
- The remote's some-batch key compatibility profile is shipped next to the compiled profile
  module, but the settings page does not yet serve it as a download; install it manually if the
  page reports dropped key reports on a specific firmware batch.

## Verification

- `pnpm typecheck` covers both the DSH plugin and the IME TypeScript.
- `pnpm test` includes the existing plugin/engine/IME tests plus remote tests for defaults,
  validation, chord mapping, action execution, controller gating, the local settings server, the
  ATVV voice capture path, shared device-assignment tests and the ported Windows remote backend
  tests (candidate parsing, ETW report normalization/registry gate, address-bound handles, helper
  voice/key wrappers, TSF owner routing and the Windows hotkey spec).
- The Windows native targets and the Inno Setup installer were built on this host; the Windows
  tests pass apart from the pre-existing 23 Windows-hostile baseline failures.
- Not verified in this task: installation to the system, a real physical remote press/voice
  capture, uinput injection into a live window, TSF composition in a real Windows application,
  or the macOS Swift build/run and IMK bundle on a real desktop session.

## Source provenance

The files under `ime/remote/host/` and `ime/remote/shared/` are adapted from
`dsh-g9n9n-remote` (version `0.3.0-rc.4.0.1`, commit `dbae54a`, Apache-2.0, Copyright 2026 744855705) with the
DSH page/routes/DOM layers and its official-speech transcriber removed. See `ime/remote/NOTICE.md`
and `THIRD_PARTY_NOTICES.md`.
