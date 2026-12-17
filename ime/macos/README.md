# macOS IME (InputMethodKit) — first version

`ime/macos/` is the macOS system input method for DSH Speech Multi. It is an
InputMethodKit app bundle (`LSUIElement` accessory) that owns no speech engine
of its own: it starts the same Node IME helper as the
Linux fcitx5 addon and Windows tray helper, and talks to it over the helper's
control socket. The shared speech engine remains under `src/engine/` and the
voice/remote-control work remains in `ime/helper/` and `ime/remote/`.

This first version was written on Linux and **has not been compiled or run on
macOS**. Expect to adjust Swift signatures, Info.plist keys and TCC permission
behaviour on the target Mac. Intel x86_64 is the priority architecture; an
Apple Silicon build is supported by the same script when a matching Node
runtime is supplied.

## Layout

| Path | Responsibility |
|---|---|
| `Info.plist` | Bundle identity, InputMethodKit connection/controller keys, input mode list, microphone and input-monitoring usage strings. |
| `Sources/main.swift` | Entry point: chooses the IMK server or one native mode (`--record`, `--inject-key`, `--inject-media`, `--access`). |
| `Sources/DSHRuntime.swift` | Spawns/attaches to the Node helper, owns the control client, hotkey, state, preview, error and settings-menu actions. |
| `Sources/DSHMacInputController.swift` | `IMKInputController` subclass: active-state mark/commit, configured hotkey handling, preview Enter/Esc, context menu. |
| `Sources/DSHControlClient.swift` | Newline-delimited JSON client for the Node helper's Unix socket (`control.sock`). |
| `Sources/DSHRecorder.swift` | Local microphone recording via AVAudioEngine + AVAudioConverter to 16 kHz mono PCM16 WAV. |
| `Sources/DSHInjector.swift` | CGEvent hotkey/media-key injection and Accessibility (`AXIsProcessTrusted`) probe. |
| `Sources/DSHHotKey.swift` | Parses the IME hotkey string (`Ctrl+Alt+Space`) and matches it against IMK key events. |

`ime/remote/host/platform/darwin/helper/main.swift` (copied from the
authorized `dsh-g9n9n-remote` sources) is a separate Swift helper for Bluetooth
remote voice/key capture. It is compiled to `build/darwin/g9n9n-helper` and
copied into the app bundle under `Contents/Resources/app/build/darwin/`.

## Build (on macOS)

Requirements: macOS 11+, Xcode command line tools (`xcrun`, `swiftc`), Node.js
and pnpm, and the workspace dependencies installed (`pnpm install`).

```bash
# Host architecture: x86_64 on an Intel Mac, arm64 on Apple Silicon.
node ime/build-macos-package.mjs

# Explicit slices (a non-host slice needs DSH_SPEECH_IME_NODE_BIN pointing at
# a matching Node executable).
node ime/build-macos-package.mjs --arch x64
node ime/build-macos-package.mjs --arch arm64

# Universal Swift slices. Both architectures' Node runtimes must be supplied:
DSH_SPEECH_IME_NODE_X64=/path/to/x64/node \
DSH_SPEECH_IME_NODE_ARM64=/path/to/arm64/node \
node ime/build-macos-package.mjs --universal
```

Universal mode also needs the optional native runtime packages for both
architectures (for example `sherpa-onnx-darwin-x64` and
`sherpa-onnx-darwin-arm64`) installed on the build host; `manifest.json`
records the packages it copied and any optional ones it could not find.

The builder writes a staged tree to `ime/dist/macos/`:

```text
ime/dist/macos/
├── DSH Speech IME.app/
│   └── Contents/
│       ├── Info.plist
│       ├── MacOS/DSH Speech IME
│       └── Resources/app/
│           ├── node              (or node-x64 + node-arm64 in universal mode)
│           ├── lib/ime/...       (tsc output: helper + remote + shared engine)
│           ├── ime/settings-web/ (local settings page)
│           ├── runtime/          (runtime/assets.json)
│           ├── build/darwin/g9n9n-helper
│           └── node_modules/     (runtime package closure)
└── manifest.json
```

It runs `pnpm build:ime`, compiles the Swift sources with
`swiftc -swift-version 5`, builds `g9n9n-helper` via
`ime/scripts/build-darwin-helper.mjs`, copies the settings page and runtime
assets, and signs the app. `DSH_SPEECH_MACOS_SIGN_IDENTITY` selects a Developer
ID identity when present; otherwise it applies an ad-hoc signature
(`codesign --sign -`), which is enough for local use and gives the bundle a
stable identity for TCC. Nothing is installed automatically.

## Install (manual)

```bash
mkdir -p ~/Library/Input\ Methods
cp -R "ime/dist/macos/DSH Speech IME.app" ~/Library/Input\ Methods/
# Log out and back in (or restart the login session) so macOS registers the input source.
```

Then add **DSH 语音输入法** in System Settings → Keyboard → Input Sources (or
Text Input → Edit), select it as the current input source, and grant the
requested permissions under System Settings → Privacy & Security.

## Runtime behaviour

- The app creates an `IMKServer` with connection name
  `DSHSpeechIME_1_Connection` and `DSHSpeechInputController` as its controller
  class. The controller consumes the configured hotkey only while the input
  method is active; all other keys pass through to the client application.
- `activateServer` shows the current helper state (or a pending preview) with
  marked text; `deactivateServer` clears it. Local/remote states are rendered
  as `● 录音中… 松开结束`, `… 识别中`, `… 准备中`, and a preview is shown as
  marked text. Enter confirms a preview, Esc cancels it. Committed text goes
  through `insertText` with an `NSNotFound` replacement range.
- The helper is started (`node lib/ime/helper/entry.js serve`) with
  `DSH_SPEECH_IME_SOCKET` pointing at
  `~/Library/Application Support/dsh-speech-ime/control.sock` (override with
  `DSH_SPEECH_IME_SOCKET` or `DSH_SPEECH_IME_APP_SUPPORT`). If a helper is
  already listening, the app attaches without starting another. Disconnects
  are retried every 0.75 s. Helper stdout/stderr go to
  `~/Library/Application Support/dsh-speech-ime/helper.log`.
- The input method context menu has items for opening the local settings page
  (`node lib/ime/helper/entry.js settings-web`, same page as Linux/Windows),
  prompting Accessibility, and opening Input Monitoring / Microphone system
  settings.
- IME settings live in
  `~/Library/Application Support/dsh-speech-ime/config.json` (`providerId`,
  `language`, `hotkey`, `triggerMode`, `autoCommit`, `hotwords`,
  `hotwordsModels`, `vadAutoStop`, …). The local Web settings page reads and
  writes this file and the remote config. `remote.json` sits beside it.

## Node helper platform modes used on macOS

The Node helper has no native audio/injection libraries. On macOS it uses the
app executable itself:

- **Recorder**: `DSH_SPEECH_IME_RECORDER` is set to the app executable and
  `DSH_SPEECH_IME_RECORDER_KIND=macos`; `startRecording` spawns
  `<app> --record <wav>`. The app records through AVAudioEngine (after
  requesting/checking Microphone permission), converts to 16 kHz mono PCM16
  and writes the WAV when Node sends `stop` on stdin.
- **Actions** (`ime/remote/actions/darwin.ts`): `inject` spawns
  `<app> --inject-key <keyCode> <flags>` or `--inject-media <name>`; `access`
  spawns `<app> --access`, which prints an `AccessState` JSON object based on
  `AXIsProcessTrusted()`.
- Launcher uses `/usr/bin/open`. Remote device transports, the G9N9N
  permissions panel and the macOS Bluetooth logging profile are the copied
  platform layer under `ime/remote/host/platform/darwin/`.

## Permissions

| Permission | Used for | Where to grant |
|---|---|---|
| Microphone | Local dictation recording (`--record`) | System Settings → Privacy & Security → Microphone |
| Accessibility | CGEvent shortcut/media key injection (`--inject-*`) | System Settings → Privacy & Security → Accessibility |
| Input Monitoring | Reading G9N9N remote key reports (copied Swift helper) | System Settings → Privacy & Security → Input Monitoring |
| Bluetooth | Remote voice/key link | Automatic system prompt for the helper/app |

Depending on how macOS attributes TCC to helper processes, you may need to add
the app bundle (and/or the helper executable shown in the settings page's
permission panel) to the corresponding list. The settings page shows each
platform's reported access state; it never changes system privacy settings
itself.

## Known limitations / to verify on the Mac

- Swift code is not compiled in this environment (no `swiftc`/SDK); method
  signatures, Info.plist keys (`ComponentInputModeDict`) and app bundle
  registration may need adjustment on the target OS.
- InputMethodKit only delivers key events while this input method is active.
  A hotkey while another input source is selected is intentionally not globally
  captured by this first version.
- The input method menu is provided through IMK; the app does not add a
  separate status-bar item.
- `NSAlert` is used for error visibility; if the input method is not the
  foreground app, the alert may appear behind or steal focus. This needs
  device testing.
- The macOS remote helper (`g9n9n-helper`) and the copied Bluetooth logging
  profile have not been built or validated on a Mac. The settings page does
  not yet serve the `.mobileconfig` as a download; the profile file is
  shipped next to the compiled module in the payload.
- Installation, permission grants, selecting the input source and real remote
  capture were not performed in this environment.
