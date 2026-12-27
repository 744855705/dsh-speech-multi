# Windows IME

The Windows input method is a TSF text service plus a tray helper, both talking to the
shared native Rust IME helper (`dsh-speech-ime-helper.exe`) over the named pipe `\\.\pipe\dsh-speech-ime-control`:

1. `dsh-speech-ime-windows.exe` is the tray helper. It owns the global hotkey (low-level
   keyboard hook), starts the shared native IME helper, shows the tray tooltip, and offers the
   unified status/preview HUD for every input-method mode. It reads the parsed `hotkeySpec` from the
   helper's `hello` / `settings` events, so a configured hotkey takes effect without a
   restart. One instance per session; its microphone icon comes from `app.rc`, and its
   **打开设置…** menu opens the unified local Web settings center in the browser.
   Single-instance is enforced by the Windows named mutex `Local\DshSpeechImeTray`. The tray
   monitors its own helper process handle and restarts it with 2/4/8/15 s backoff when it
   exits or fails to start, so one failed launch cannot permanently disable the floating
   button, hotkey and remote triggers.
2. `dsh-speech-ime-tsf.dll` is the COM in-proc TSF text service (zh-CN keyboard profile
   “DSH 语音输入”). It does not consume keys and draws no status or preview text. While a
   session is active it keeps an invisible zero-length `ITfComposition` target and commits
   the final transcript through that composition (with an `ITfInsertAtSelection` fallback).
   When its thread has the
   focused document it sends `tsf-focus:true` to the native helper; the helper marks events
   for that socket only, and the tray skips its SendInput fallback. With no focused TSF
   context the tray inserts with SendInput Unicode.
   On Windows the control helper has no temp-file lock: the exclusive named pipe
   `\.pipedsh-speech-ime-control` is the single-instance mechanism (the OS rejects a
   second listener and releases the pipe on process exit or reboot). Any legacy
   `%TEMP%\dsh-speech-ime-control.lock` is ignored and left untouched.
3. `dsh-speech-ime-helper.exe` also records locally with the in-process Rust WASAPI backend
   (16 kHz mono PCM16 WAV) and enumerates capture endpoints for the settings center's microphone
   picker, honoring `--device <id>` through the helper's recorder configuration. There is no
   separate recorder executable and no subprocess is spawned for audio capture.
4. `app/native/g9n9n-helper.exe` is the Windows remote backend, ported from
   `dsh-g9n9n-remote` commit `dbae54a` (0.3.0-rc.4.0.1): WinRT BLE GATT ATVV voice,
   firmware-based key routing (26.2/A0 via BthPort ETW with the handle bound from the
   selected remote's voice connection; other batches via its own HID node), per-device
   address attribution, and an IME-only `inject <vk>...` mode for shortcut/media actions.
   It lives under `app/native/` in the packaged payload.
5. The tray menu’s **打开设置…** starts `dsh-speech-ime-helper.exe settings-web`
   with `CREATE_NO_WINDOW`; the tray’s `--open-settings` branch does the same without a console
   flash, and the installer points the Start Menu shortcut **DSH 语音输入设置** at
   `dsh-speech-ime-windows.exe --open-settings`, so it launches neither a PowerShell dialog nor a
   second tray instance. The helper reuses its local Web settings server and opens the browser.
   This is the unified settings center shared with Linux and macOS: model preparation and
   preparation-lock management, the microphone picker, hotkey recording, HUD/floating-microphone
   appearance, position reset, a standalone permission/diagnostics card and the optional G9N9N
   remote. Saving applies to a live helper immediately; one footer **保存设置** button saves both
   the remote and the voice-input settings, and validation/partial-save errors keep the failed
   section dirty for retry without discarding a successful one.
6. `ime/windows/resources/dsh-speech-ime.ico` is the microphone icon (multiple sizes). It is
   embedded in the tray exe through `app.rc`, passed as the TSF language-profile icon
   (installed as `dsh-speech-ime.ico`), and used by the installer and Start Menu shortcuts.
   The `.ico` files are the only build source: `rc.exe`, Inno Setup and the TSF profile icon
   all reject PNG. Every frame inside them is already a full PNG stream, so each state icon
   also ships a `.png` copy carrying its 256px frame byte-for-byte, purely so tools that
   cannot read `.ico` still get the artwork. `node ime/windows/resources/sync-icon-pngs.mjs`
   regenerates those copies (`--check` reports drift); never hand-edit them.
7. `ime/build-windows-package.mjs` (run on Windows after `pnpm install`) builds the Rust
   `dsh-speech-ime-helper.exe` / `dsh-speech-engine.exe` with `cargo build --release`, runs
   CMake (MSVC x64: tray, TSF DLL, remote helper), stages the TSF DLL in `bin/` under a
   content-derived name `dsh-speech-ime-tsf-<sha256 first 16>.dll`, writes
   `dist/windows/tsf-artifact.iss`, copies the Rust binaries and the sherpa-onnx/ONNX Runtime
   DLLs (from `--lib-dir` or `DSH_SHERPA_LIB_DIR`) into the payload, and then `installer.iss`
   is compiled with Inno Setup (ISCC) into `ime/windows/dist/dsh-speech-ime-setup.exe`. Nothing
   in the payload embeds a Node runtime or `node_modules`.

The shared native Rust helper (`dsh-speech-ime-helper.exe`) owns provider selection, recording
start/stop, transcription, hotwords/VAD and the selection hold, and starts the sibling
`dsh-speech-engine.exe` (the tray sets `DSH_SPEECH_ENGINE_BIN`). No engine or model logic is
Windows-specific.

## Ownership and preview

- The tray’s global hook is the only hotkey source. The TSF service never eats ordinary
  keys; while a preview is pending the tray hook swallows Enter (confirm) and Esc (cancel).
- Event delivery is single-owner: the last TSF connection reporting a focused document
  becomes `tsfOwner` and receives text-bearing events directly with `tsfOwner:true`; the
  tray receives the same events with `owner:"tsf"` and does not SendInput them. If that
  connection closes, or the service reports focus false, events are plain broadcasts again.
 - In every input-method mode the topmost click-through no-activate HUD paints the same
   semi-transparent dark card with GDI+ (`#1C1C20` at 92%, 10 px rounded corners, a 1 px white
   14% border) and shows the same `● 录音中…` (with the trigger-mode ending hint and Esc),
   `… 识别中` or `… 准备中`, plus
  `输入到：<foreground window title>` so the insertion target is visible. It anchors to the
  foreground caret through the classic Win32 caret (`GetGUIThreadInfo`), and for Chromium/
  Electron-style windows without a Win32 caret through UI Automation's focused TextPattern
  selection rectangle. The HUD's left edge aligns with the caret's left edge and its top edge
  sits on the line below the caret (the caret line's bottom); if there is no room below it
  flips above. The mouse pointer is only the final fallback when neither caret API yields a
  valid rectangle. It is clamped to the monitor work area and follows the caret/target on a
   300 ms timer. With `autoCommit` off the same HUD carries the preview text and Enter/Esc
   hints; the TSF service never draws in-field status or preview composition text. It keeps
   only an invisible zero-length composition target until commit/cancel so the final transcript
   still enters through the composition path. A helper-pipe disconnect resets the tray state
   and hides the HUD. Windows uses no notify-send/busctl.

## Installer independence

- The installer sets `CloseApplications=no` and `RestartApplications=no`: Inno Setup never
  uses Windows Restart Manager to scan, prompt about, or close applications. It does not
  touch DeepSeek Harness, its backend processes, or other apps. `SetupLogging=yes` writes a
  Setup log under `%TEMP%` for verification.
- `PrepareToInstall` and `[UninstallRun]` call `{app}\dsh-speech-ime-helper.exe stop-self
  --app-dir "{app}"` only when the installed helper exists (a first-time install has no
  `{app}` yet and skips it). `stop-self` terminates only processes whose full executable path
  is under `{app}` (the tray, the helper/engine, the DLL host and the bundled
  `g9n9n-helper.exe`). It never matches by image name, and no cleanup executable is extracted
  to `%TEMP%`.
- The in-proc TSF DLL uses a per-build content-hashed filename
  (`dsh-speech-ime-tsf-<sha256 first 16>.dll`). It lives in `ime/dist/windows/bin` rather than
  the `root\*` wildcard and is copied separately with `onlyifdoesntexist ignoreversion`:
  a new build gets a new filename, so it never overwrites a DLL that other running apps may
  still have loaded; reinstalling the same build skips the already-present identical file
  instead of attempting `DeleteFile`. `regsvr32` points the COM/TSF registration at the new
  hashed DLL. Existing apps keep their old in-memory copy until they restart on their own.
  Previously installed `dsh-speech-ime-tsf.dll` / `dsh-speech-ime-tsf-v2.dll` files are left
  untouched during an upgrade.
- The standalone payload ships the native Rust helper/engine, the tray/TSF binaries, the
  sherpa-onnx/ONNX Runtime DLLs and the shared settings assets; it has no interpreter runtime,
  no `node_modules`, and no DeepSeek Harness executable, asar, or peer-host libraries. The
  installer writes its own files under `{app}` and its own COM/TSF/uninstall entries only.
- The installer supports optional Authenticode signing: pass `ISCC /DDSH_SIGN_TOOL_NAME=<name>`
  together with `/S<name>=<command>` to sign the installer and uninstaller; an unsigned local
  build simply omits the define. `SolidCompression=no` keeps the payload inspectable by
  endpoint scanners.

## Floating microphone button

The tray helper also owns a small topmost no-activate microphone button (30 px logical by
default at 96 DPI, scaled with the system DPI; no taskbar entry). It is a GDI+ vector rounded
square (corner radius 28% of the side, white microphone glyph, white circular state badge)
painted into a 32-bit premultiplied ARGB layered window and presented with
`UpdateLayeredWindow`; the executable declares Per-Monitor DPI v2 awareness in `app.manifest`
and scales its geometry on `WM_DPICHANGED`, so the button stays crisp on mixed-DPI desktops.
It is shown by default at the lower-right of the work area and can be dragged. The size is configurable from the Web
settings page's **语音输入设置** card as **悬浮球大小（Windows / Linux）** (slider 20–64 px, default 30):
the value is stored as `floatingMicSize` in the IME's own `config.json`, published in the
`hello`/`settings` events, and applied live by the tray (center-anchored, rounded region
rebuilt, current icon repainted). Left click sends
`{"type":"toggle-dictation"}` on the helper pipe: idle starts local recording, recording stops
and transcribes. This uses `ImeSession.toggleLocalDictation()` and is independent of the
hotkey’s hold/toggle setting. While a preview is pending, left click confirms it. Right click
opens a popup menu with state-sensitive items at the top (取消录音 while recording; 确认上屏 /
取消预览 while previewing), followed by 打开设置…, 隐藏/显示麦克风悬浮窗, 打开配置目录 and 退出. The
menu does not call `SetForegroundWindow` for the floating button, so it never takes focus and the
previously focused app (and the TSF owner decision) stays intact. Click commands are queued to
a dedicated writer thread and a separate write-only helper connection: the tray never performs
synchronous `WriteFile` on the handle that its reader thread has blocked in `ReadFile` (Windows
serializes non-overlapped named-pipe I/O per handle, which previously froze the tray on click).
The writer connection is marked `{"type":"writer"}` so the helper does not broadcast events to it.

State is shown by the six-state palette and badge from `ime/shared/ui-spec.json`: `#1F6FEB` =
idle, `#CF222E` with a stop badge = recording, `#6E7781` with an ellipsis = preparing/transcribing,
`#1A7F37` with a check = preview, `#D97706` with `!` = the 5 s error state, and `#57606A` with a
slash = helper disconnected. The tray menu has a **显示/隐藏麦克风悬浮窗** item (the visibility
resets to shown on the next tray start). The tray icon variants live in `ime/windows/resources/`
and are embedded through `app.rc`.

## Startup and lifecycle

The installer no longer creates a login Startup shortcut, removes a legacy
`{userstartup}\dsh-speech-ime.lnk` on upgrade, and leaves the finish-page tray launch checkbox
unchecked. The tray/helper therefore does not run after login until the user starts
`dsh-speech-ime-windows.exe` manually (Start Menu shortcut) or switches to the **DSH 语音输入**
TSF input method. The TSF service calls `ensureTrayRunning()` only from
`ITfTextInputProcessor::Activate`: it skips when the `Local\DshSpeechImeTray` mutex exists and
otherwise starts the tray next to the TSF DLL. Module loading/`DllMain` never starts it.
`Deactivate` and switching back to another input method deliberately do not close or stop the
tray/helper; it keeps running until the user chooses **退出**. The global hotkey/floating
button/SendInput path remains available without switching input methods, and Microsoft Pinyin
or other input methods are left untouched.
 The helper watchdog runs on a 1 s tray timer, never starts a second helper concurrently,
 and resets its retry backoff after a helper has been healthy for at least 15 s.

## Build and verification

Requirements on the Windows build host: Node + pnpm, Rust stable (`cargo`), Visual Studio Build
Tools with the C++ workload, Windows SDK (C++/WinRT headers, `rc.exe`), CMake, and Inno Setup 6
for the installer. The sherpa-onnx and ONNX Runtime DLLs come from an unpacked
`sherpa-onnx-win-x64` package (`--lib-dir <dir>` or `DSH_SHERPA_LIB_DIR`).

```powershell
pnpm install
node ime/build-windows-package.mjs --lib-dir C:\path\to\sherpa-win-x64   # staging payload: ime/dist/windows/root
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" ime/windows/installer.iss
```

The builder builds the Rust `dsh-speech-ime-helper.exe` / `dsh-speech-engine.exe` and the C++
tray, TSF DLL and remote helper, and verifies the native payload before packaging. The Rust
helper embeds the Web settings center and UI spec; the shell sources carry PE `VERSIONINFO`
resources. Installer upgrade/login behavior and real Windows input-method switching and real-app
TSF composition/remote validation remain on the user's host.

Known limits: TSF composition support varies by host application; 26.2 ETW requires the
one-time administrator registry settings and a Bluetooth adapter restart (the settings page
shows the exact copied command); only x64 is packaged.
