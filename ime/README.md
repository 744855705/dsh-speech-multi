# System IME (fcitx5 / Windows / macOS) — structure, build, and remote control

This directory contains the **IME-native shells and packing scripts** of the repository. It ships
separately from the DSH speech plugin and is intentionally not listed in the root `package.json`
`files` array. The IME shells talk to the shared Rust workspace under `rust/`
(`dsh-speech-ime-helper` + `dsh-speech-engine`), so engine or helper changes are built once and
consumed by both the plugin and the IME.

## Layout

| Path | Responsibility |
|---|---|
| `src/` | Thin DSH plugin TypeScript shell (config, IPC client, selection sync). **Not** part of the IME. |
| `rust/crates/speech-engine`, `rust/bins/dsh-speech-engine` | Shared native speech engine (plugin and IME use the same binary). |
| `rust/crates/ime-helper`, `rust/bins/dsh-speech-ime-helper` | Native IME helper: session, recording, triggers, settings, embedded Web settings center and remote controller. |
| `rust/crates/ime-remote` | G9N9N protocol, voice/key sessions and platform transports ported to Rust (Linux zbus BlueZ, Windows/macOS native helper bridges). |
| `ime/remote/host/platform/{win32,darwin}/helper/` + darwin `profiles/` | Native remote helper sources and the Bluetooth logging profile consumed by the Rust helper. |
| `ime/settings-web/` | Local browser settings page (SVG remote diagram, device picker, key editor), embedded at compile time. |
| `ime/linux/` | fcitx5 C++ addon, Qt6/LayerShellQt floating microphone overlay and tray, config schema, IBus skeleton and desktop entries. |
| `ime/windows/` | Windows tray/TSF code, microphone icon, version resources, installer, and the native remote helper. |
| `ime/macos/` | macOS InputMethodKit input method (Swift): IMK controller, native runtime/UI, global hotkey tap, local recording, CGEvent bridge, Info.plist. |

The DSH plugin package contains `lib/` and `src/` only; IME sources and compiled IME artifacts
live under `ime/` and are excluded from the package. `package.json` `files` has no `ime` entry and
the old `lib/ime-helper/` output was removed.

## Build

```bash
pnpm typecheck        # DSH plugin TypeScript shell
pnpm build            # DSH plugin only → lib/
pnpm test
node ime/build-linux-package.mjs           # staged Linux payload; does not install
```

`ime/build-linux-package.mjs` runs `cargo build --release` for `dsh-speech-ime-helper` and
`dsh-speech-engine` (built from `rust/`), builds the fcitx5 addon and the
`dsh-speech-ime-overlay` Qt6/LayerShellQt executable with CMake, and writes a staged tree under
`ime/dist/linux/`. It installs the Rust helper, engine and the `sherpa-onnx`/`onnxruntime`
libraries under `/usr/lib/dsh-speech-ime` with a `/usr/bin/dsh-speech-ime-helper` symlink,
copies the shared settings assets, and embeds no Node runtime or `node_modules`. The Linux build
needs Qt 6 Widgets/Network/DBus and LayerShellQt development files (`qt6-base`,
`layer-shell-qt` on Arch). The Windows package builder (`ime/build-windows-package.mjs`, run on
Windows with `--lib-dir` pointing at the sherpa-onnx/onnxruntime DLLs) builds the same Rust
binaries, compiles the native tray/TSF/remote targets with CMake, and copies the remote helper to
`app/native/`. On macOS the full IME bundle builder is `node ime/build-macos-package.mjs` (Xcode
command line tools required); it builds the Rust binaries for the requested architectures,
compiles the Swift IME, builds the remote helper with `node ime/scripts/build-darwin-helper.mjs`,
verifies the payload and signs the app. See `ime/macos/README.md`.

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

### Utterance queue

- Capture and transcription are decoupled: while one utterance is still being transcribed, the
  next local hotkey or remote microphone press starts recording immediately.
- A finished utterance enters the IME-local FIFO queue (one in flight plus up to two waiting).
  A single worker sends `Transcribe` requests to the engine in order, so the backend never sees
  more than one concurrent IME transcription, and results commit in the order they were spoken.
- While a preview is shown (`autoCommit=false`), pressing the local or remote speech key commits
  the preview first and then starts a new recording.
- Cancel stops the active recording, aborts the in-flight backend request, clears queued
  utterances and clears any preview; no late commit is emitted after cancel.
- If the queue is full (one in flight plus two waiting), an additional finished utterance is
  dropped and the HUD reports `转写排队已满` with code `ime-queue-full`; no backend request is
  sent for it.
- `queueUtterances` (default `true`) in the IME `config.json` and the Web settings page toggles
  the queue. When set to `false`, the IME restores the previous busy-reject behavior: a press or
  remote start while the pipeline is busy is rejected, and a rejected local press now shows an
  explicit HUD hint instead of being silent.

### Device assignment

The remote selected in the plugin and the one selected in the IME are independent. Every platform
transport reports the remote address that actually produced a frame or report alongside its
data. The shared rule in `ime/remote/host/core/device-assignment.ts` compares that source with the
session's selected address and drops anything attributed to another remote before it can reach the
voice state machine, key folding, notifications or actions. Linux BlueZ supplies the real device
address parsed from the D-Bus characteristic path (`path_keyword`); Linux hidraw and the Windows
helper attach the address they opened. On macOS the selected Bluetooth address is resolved
through the IOHID device's `DeviceAddress`/`PhysicalDeviceUniqueID` to its CoreBluetooth UUID;
the voice helper binds only that UUID and each frame/report carries both the address and UUID,
which the host checks again. The DSH remote plugin carries the same shared rule in its own copy
of this code; both processes keep working without detecting or locking against each other.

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
  Start Menu `DSH 语音输入设置` shortcut (both launch `dsh-speech-ime-helper settings-web`; no PowerShell).
- The same page also carries a **语音输入设置** card (visible on every platform once served by
  the IME helper): provider, recognition language, hotkey, hold/toggle trigger mode, auto-commit,
  queued transcription (`queueUtterances`), VAD auto-stop, hotword list and applicable model
  families. It reads and writes the IME's own
  `config.json` (see `rust/crates/ime-helper/src/settings.rs` for the path; on macOS it is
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
| Linux | Pure Rust `zbus` BlueZ ATVV voice and hidraw keys (no Python) | uinput shortcut/media; `xdg-open` launch; shell/IME actions | Implemented; Rust unit-tested; not installed into the live system or tested with the physical remote in this task. |
| Windows | Copied C++/WinRT helper: BLE GATT voice, firmware-routed raw HID keys, 26.2 BthPort ETW keys bound to the selected voice connection | Tray global-hotkey SendInput fallback; TSF composition/preview; helper `inject`; `cmd /c start` launch; shell/IME actions | Ported from dsh-g9n9n-remote@dbae54a; built and unit-tested on the Windows host; not exercised with a physical remote in this task. |
| macOS | Copied Swift/CoreBluetooth/IOHID helper (`build/darwin/g9n9n-helper`) with address ↔ CoreBluetooth UUID identity binding, per-frame/report source filtering and UUID-filtered log recovery | CGEvent keyboard/media/text bridge in the IMK bundle; `open` launch; shell/IME actions | Implemented and compiled on this Mac; remote identity/switch tests and local UI/hotkey/helper checks pass; installation, TCC grants and a physical remote remain manual. |

Linux notes:

- `ime/linux/` also builds `dsh-speech-ime-overlay` (C++20, Qt6 Widgets/Network/DBus, LayerShellQt).
  On Wayland it creates a wl-layer-shell overlay surface anchored to the primary screen; on X11 it
  uses a frameless always-on-top Tool window. It connects to the shared helper's Unix control
  socket (`$XDG_RUNTIME_DIR/dsh-speech-ime/control.sock`, or `DSH_SPEECH_IME_SOCKET`) with a reader
  connection (`hello`) and a separate writer connection marked `writer`; commands are queued on
  the writer so a busy reader never blocks the click (the same split the Windows tray uses).
- On KDE Wayland it asks the running Plasma shell for the visible panels' geometry (read-only
  `org.kde.PlasmaShell.evaluateScript`) so the default position stays 24 px inside the panel's
  work area; other desktops and X11 use Qt's available geometry.
- The floating microphone mirrors the Windows mechanisms: topmost and no-activate, shown by
  default at the lower-right of the primary work area 24 px from the edges, 30 logical pixels by
  default and scaled by Qt's DPI handling, rounded 41%, draggable with a 4 px threshold (a click
  below the threshold sends `toggle-dictation`; a drag does not). Left click starts/stops local
  dictation independently of the hotkey hold/toggle setting and confirms a pending preview; right
  click opens the state-sensitive menu (取消录音 while recording; 确认上屏 / 取消预览 while
  previewing; 设置..., 隐藏/显示麦克风悬浮窗, 打开配置目录, 退出). On Wayland this popup is a
  dedicated small wl-layer-shell surface (Qt QMenu popups do not attach to the no-focus layer
  surface); X11 and the tray menu use QMenu/QSystemTrayIcon. The tray menu has the common actions
  only, matching the Windows tray helper. The floatingMicSize setting (20–64 px, default 30,
  shared with Windows in the IME config) is published in `hello`/`settings` events and applied live
  while keeping the button's centre fixed.
- State icons follow the session: blue microphone = idle, red with a stop badge = recording, grey =
  preparing/transcribing/loading, green with a check = preview. A `QSystemTrayIcon` tray icon
  offers the common menu actions and a tooltip with the state (plus preview/error text truncated
  to 40 characters); hiding the button leaves the tray to restore it, and visibility resets to
  shown on the next overlay start. The overlay is single-instance per control socket
  (`overlay.lock`, flock-based).
- The overlay supervises the native Rust helper from a 1 s watchdog with 2/4/8/15 s retry backoff and a
  15 s healthy reset, starts it on launch, and terminates only its own helper child on exit. A
  helper disconnect resets the button/tooltip to idle and clears the preview. The fcitx5 addon's
  `activate()` starts the overlay on demand (or launch it from the `DSH 语音输入` desktop entry);
  there is no login autostart, switching away from the input method does not stop it, and only
  the menu's 退出 ends it. 设置... runs `dsh-speech-ime-helper settings-web`; 打开配置目录 opens
  `$XDG_CONFIG_HOME/dsh-speech-ime` with the platform launcher.
- The Linux overlay does not draw a caret-following HUD: Wayland has no global API for another
  application's caret or foreground-window title. Status, preview text and confirm/cancel stay in
  the fcitx5 preedit/candidate panel and the helper's desktop notifications; the floating button
  and tray tooltip mirror the helper state instead.

Windows notes:

- `ime/windows/CMakeLists.txt` builds the copied WinRT remote helper as `g9n9n-helper.exe`, along
  with the tray helper and TSF DLL; Windows WASAPI recording lives in-process in the Rust
  `dsh-speech-ime-helper.exe`. The Windows package builder copies the remote helper to
  `app/native/g9n9n-helper.exe` and the tray sets `G9N9N_HELPER_PATH` for the native helper.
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

macOS notes:

- The macOS frontend is one IMK app process that also owns the menu-bar item, floating microphone,
  HUD, global hotkey tap, CGEvent text injection and helper supervision. It adds no instance lock;
  the system owns the input-method process and the helper's Unix socket ownership decides
  single-instance start/attach. Only the engine's model selection/preparation lock remains.
- The default macOS chord is Control+Option+Space (the shared config stores it as
  `Ctrl+Alt+Space`; Alt is Option on macOS). With Accessibility and Input Monitoring
  granted, the global tap consumes it and preview Enter/Escape in every application.
  Without them, the IMK controller keeps a hotkey/preview fallback while the DSH input
  source is active and entered text is marked in the client. Because IMK delivers only
  keyDown/mouse events, the fallback releases on modifier-flag polling or a second
  hotkey press, and the helper queues a release that arrives during `startUtterance()`.
- macOS reserves Control+Option+Space for its own “Select the next source in the Input
  menu” shortcut. The native app detects an enabled symbolic-shortcut conflict from
  `com.apple.symbolichotkeys`, warns in its menus, and opens Keyboard settings; the user
  must disable that system shortcut for the IME hotkey to work. The app never changes
  system shortcuts automatically.
- Every launch checks the real Microphone, Accessibility and Input Monitoring grant
  state and requests what is missing, so the app appears in those Privacy & Security
  lists; Bluetooth is requested from **权限与授权…** (remote control only). The
  Accessibility prompt is only sent when `AXIsProcessTrusted()` is false and is
  deduplicated per launch; the explicit menu request can ask again. The ad-hoc macOS
  build pins its designated requirement to `identifier "io.github.inputmethod.dshspeechime.macos"`
  instead of a per-build cdhash, so TCC grants survive later rebuilds. After replacing
  a pre-0.1.6 build, remove and re-add the old Accessibility entry once.
- The voice hotkey in the settings page is recorded by clicking **录制快捷键** and
  pressing the chord; the helper validates saved chords and warns about macOS system
  shortcut conflicts.
- The settings page serves the shipped Bluetooth-logging profile for download on macOS.
- Still manual: installing the bundle, registering the input source after login, TCC attribution
  between the app/native helper/remote helper, live microphone dictation and a physical remote.

## Verification

- `pnpm typecheck` covers the thin DSH plugin TypeScript shell.
- `cargo test --manifest-path rust/Cargo.toml --workspace` covers the Rust engine, audio/VAD,
  remote controller and IME helper; `pnpm test` covers the plugin/engine black-box contracts plus
  the three-platform alignment and packaging checks.
- The final gate `verify_final_closure.mjs` (task directory under `.tasks/`) runs Rust
  fmt/clippy/test, the Windows target check, `pnpm typecheck && pnpm build && pnpm test`, the
  Linux staging payload with zero embedded Node, and the workflow/manifest checks.
- The Windows native targets and Inno Setup installer are produced by
  `ime/build-windows-package.mjs` + `ime/windows/installer.iss`; the macOS app is produced and
  signed by `ime/build-macos-package.mjs`; the CI workflow builds Linux (x64/arm64), Windows x64
  and macOS Universal artifacts.
- Not verified automatically in this task: installation to the system, registering/selecting the input source
  in a real login session, TCC permission grants, live microphone dictation, a real physical
  remote press/voice capture, uinput injection into a live window, or TSF composition in a real
  Windows application.

## Source provenance

The Rust remote stack under `rust/crates/ime-remote/` is adapted from `dsh-g9n9n-remote`
(version `0.3.0-rc.4.0.1`, commit `dbae54a`, plus macOS remote identity isolation synced from
commit `4e41526`; Apache-2.0, Copyright 2026 744855705) with the DSH page/routes/DOM layers and
its official-speech transcriber removed. The preserved native helper sources live under
`ime/remote/host/platform/{win32,darwin}/helper/` and the macOS Bluetooth profile under
`ime/remote/host/platform/darwin/profiles/`. See `ime/remote/NOTICE.md` and
`THIRD_PARTY_NOTICES.md`.
