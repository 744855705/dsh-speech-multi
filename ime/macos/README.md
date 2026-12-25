# macOS IME (InputMethodKit)

`ime/macos/` is the macOS system input method for DSH Speech Multi. It is an
InputMethodKit app bundle (`LSUIElement` accessory) that owns no speech engine of
its own: it launches the same native Rust IME helper (`dsh-speech-ime-helper`) as the Linux
fcitx5 addon and Windows tray helper, and the shared speech engine, voice and remote-control
work live in `rust/crates/` (`speech-engine`, `ime-helper`, `ime-remote`).

The input-method process also carries the native desktop surfaces: the menu-bar
item, the floating microphone button, the caret-following HUD, the global hotkey
tap and the helper supervisor. There is no companion agent process and no
self-built instance lock. macOS owns the input-method process; the helper's
single instance is decided by the operating system's socket ownership (binding
the Unix domain socket), not by a lock file.

## Layout

| Path | Responsibility |
|---|---|
| `Info.plist` | Bundle identity, InputMethodKit connection/controller keys, TIS input-source/mode declarations, icon and microphone/input-monitoring/Bluetooth usage strings. |
| `Resources/DSH.tiff` and `Resources/*.lproj/InfoPlist.strings` | Template input-source icon (22×16 @72 dpi + 44×32 @144 dpi 8-bit LZW multi-page TIFF: transparent background with opaque “语音” glyphs, 22×16 pt) and localized display names for the method and its single mode. |
| `Sources/main.swift` | Entry point: chooses the IMK server or one native mode (`--record`, `--inject-key`, `--inject-media`, `--inject-text`, `--access`). |
| `Sources/DSHRuntime.swift` | Owns the helper process, reader/writer control connections, helper watchdog (1 s, 2/4/8/15 s backoff, 15 s healthy reset), session state, settings application and menu actions. |
| `Sources/DSHMacInputController.swift` | `IMKInputController` subclass: active-state mark/commit and the fallback hotkey/preview path while the global tap is unavailable; detects modifier release by polling and a second press as a stop fallback because IMK delivers only keyDown/mouse events. |
| `Sources/DSHHotKeyTap.swift` | `CGEventTap` for the configured hotkey and preview Enter/Escape in every application. |
| `Sources/DSHStatusBar.swift` | `NSStatusItem` state and the shared action menu. |
| `Sources/DSHFloatingMic.swift` | Non-activating floating microphone button: drag, click, right-click menu, state icons and live size changes. |
| `Sources/DSHHud.swift` | Click-through HUD anchored below the focused caret line: multi-strategy Accessibility caret lookup (enhanced app AX tree, zero-length/single-character bounds), the active IMK client's caret rectangle, then the focused element frame, with a pointer fallback; shows state, preview and the target application. |
| `Sources/DSHControlClient.swift` | Newline-delimited JSON client for the helper's Unix socket; the runtime uses one reader connection and one write-only (`writer`) connection. |
| `Sources/DSHRecorder.swift` | Local microphone recording via AVAudioEngine + AVAudioConverter to 16 kHz mono PCM16 WAV, streamed to disk with the header finalized on stop; `--list-devices` prints the CoreAudio input devices as JSON and `--device <uid>` binds a chosen microphone. |
| `Sources/DSHInjector.swift` | CGEvent hotkey/media-key and Unicode text injection and the Accessibility (`AXIsProcessTrusted`) probe. |
| `Sources/DSHHotKey.swift` | Hotkey expression used by the IMK fallback path plus CGEvent modifier matching. |

`ime/remote/host/platform/darwin/helper/main.swift` (copied from the authorized
`dsh-g9n9n-remote` sources) is a separate Swift helper for Bluetooth remote
voice/key capture. It is compiled to `build/darwin/g9n9n-helper` and copied into
the app bundle under `Contents/Resources/app/build/darwin/`.

## Build (on macOS)

Requirements: macOS 11+, Xcode command line tools (`xcrun`, `swiftc`), Rust stable with the
requested targets (`rustup target add x86_64-apple-darwin aarch64-apple-darwin` for universal),
Node.js and pnpm for the staging scripts, the workspace dependencies installed (`pnpm install`),
and per-slice sherpa-onnx/ONNX Runtime dylibs from the `sherpa-onnx-darwin-x64` /
`sherpa-onnx-darwin-arm64` packages.

```bash
# Host architecture: x86_64 on an Intel Mac, arm64 on Apple Silicon.
node ime/build-macos-package.mjs --lib-dir /path/to/darwin-<arch>/package

# Explicit slices; each needs the matching Rust target and dylibs.
node ime/build-macos-package.mjs --arch x64 --lib-dir-x64 /path/to/darwin-x64/package
node ime/build-macos-package.mjs --arch arm64 --lib-dir-arm64 /path/to/darwin-arm64/package

# Universal: both Swift and Rust slices are compiled with an explicit -target and merged
# with `xcrun lipo -create`; the dylibs for both slices are merged the same way.
node ime/build-macos-package.mjs --universal \
  --lib-dir-x64 /path/to/darwin-x64/package \
  --lib-dir-arm64 /path/to/darwin-arm64/package
```

`DSH_SHERPA_LIB_DIR` (single slice) and `DSH_SHERPA_LIB_DIR_X64` /
`DSH_SHERPA_LIB_DIR_ARM64` (universal/slice) are accepted instead of the flags.

In a sandbox that denies the default compiler module cache, point the cache at a
writable directory, for example
`CLANG_MODULE_CACHE_PATH=.dsh/.tmp/clang-module-cache` and
`SWIFT_MODULECACHE_PATH=.dsh/.tmp/swift-module-cache`.

`manifest.json` records the architecture, Rust slices, libraries and signing identity.

The builder writes a staged tree to `ime/dist/macos/`:

```text
ime/dist/macos/
├── DSH Speech IME.app/
│   └── Contents/
│       ├── Info.plist
│       ├── MacOS/DSH Speech IME
│       ├── Resources/DSH.tiff
│       ├── Resources/*.lproj/InfoPlist.strings
│       └── Resources/app/
│           ├── dsh-speech-ime-helper      (Rust helper, universal in universal mode)
│           ├── dsh-speech-engine          (Rust engine, universal in universal mode)
│           ├── libsherpa-onnx-c-api.dylib (universal in universal mode)
│           ├── libonnxruntime.dylib       (universal in universal mode)
│           ├── profiles/bluetooth-logging.mobileconfig
│           ├── ime/settings-web/ (local settings page)
│           ├── runtime/          (runtime/assets.json)
│           └── build/darwin/g9n9n-helper
└── manifest.json
```

It builds the Rust helper and engine for the requested architectures (universal mode merges the
slices with `xcrun lipo -create`), compiles the Swift sources with
`swiftc -swift-version 5` (universal mode compiles both `-target` slices and merges them with
`xcrun lipo -create`), builds `g9n9n-helper` via `ime/scripts/build-darwin-helper.mjs`, stages
the shared settings assets and the Bluetooth profile, verifies the native payload, and signs
every nested binary and the bundle.
`DSH_SPEECH_MACOS_SIGN_IDENTITY` selects a Developer ID identity when present;
otherwise it applies an ad-hoc signature (`codesign --sign -`), which is enough
for local use and gives the bundle a stable identity for TCC. Nothing is
installed automatically.

## Install (manual)

```bash
mkdir -p "$HOME/Library/Input Methods"
rm -rf "$HOME/Library/Input Methods/DSH Speech IME.app"
ditto "ime/dist/macos/DSH Speech IME.app" "$HOME/Library/Input Methods/DSH Speech IME.app"
codesign --verify --deep --strict "$HOME/Library/Input Methods/DSH Speech IME.app"
# Log out and back in (or restart the login session) so macOS registers the input source.
```

Then add **DSH 语音输入法** in System Settings → Keyboard → Input Sources (or
Text Input → Edit), select it as the current input source, and grant the
requested permissions under System Settings → Privacy & Security.

The default ad-hoc signature embeds the stable designated requirement
`designated => identifier "io.github.inputmethod.dshspeechime.macos"` instead
of an ad-hoc cdhash. TCC records that requirement, so a permission granted to
one build stays valid for later local rebuilds. Builds signed with
`DSH_SPEECH_MACOS_SIGN_IDENTITY` keep their identity's normal certificate-based
requirement. After replacing a pre-0.1.6 ad-hoc build, whose Accessibility
grant was pinned to the old cdhash, remove the old **DSH 语音输入法** entry in
System Settings → Privacy & Security → Accessibility and add it again once;
subsequent updates no longer require re-granting.

## Runtime behaviour

- The app creates an `IMKServer` with connection name
  `io.github.inputmethod.dshspeechime.macos_Connection` and `DSHSpeechInputController` as its controller
  class. The controller consumes the configured hotkey only while the input
  method is active; with Accessibility granted, the global `CGEventTap` consumes
  the chord in every application so the tray-like surfaces work without selecting
  the DSH input source.
- The default chord is **Control+Option+Space** on macOS (the shared config stores
  it as `Ctrl+Alt+Space`; Alt is Option on macOS).
- The helper is started (`Contents/Resources/app/dsh-speech-ime-helper serve`) with
  `DSH_SPEECH_IME_SOCKET` pointing at
  `~/Library/Application Support/dsh-speech-ime/control.sock` (override with
  `DSH_SPEECH_IME_SOCKET` or `DSH_SPEECH_IME_APP_SUPPORT`). If a helper is
  already listening, the app attaches without starting another; a helper that
  exits is restarted with a 1 s watchdog and 2/4/8/15 s backoff, reset after 15 s
  of health. Helper stdout/stderr go to
  `~/Library/Application Support/dsh-speech-ime/helper.log`. The app sets
  `DSH_SPEECH_ENGINE_BIN` to the sibling `dsh-speech-engine` and `G9N9N_HELPER_PATH` to the
  bundled remote helper.
- State, preview, commit and error events arrive on the reader connection;
  triggers, `toggle-dictation` and settings commands go on a separate write-only
  connection marked `{"type":"writer"}` so it never receives broadcasts.
- A committed transcript goes through `insertText` while an IMK client is
  active. When DSH is not the active input source it is typed with CGEvent Unicode
  keyboard events, which needs Accessibility.
- `autoCommit=false` previews are shown in the HUD (and in marked text only when
  the global tap is unavailable). Enter confirms and Esc cancels; the floating
  button's click confirms a preview instead of toggling dictation.
- The floating microphone is shown at the lower-right of the primary screen
  24 px inside the work area. It is a CoreGraphics-drawn rounded square (corner radius 28% of its
  side, white microphone glyph, white circular state badge) whose six-state palette comes from
  `ime/shared/ui-spec.json` (`idle` `#1F6FEB`, `recording` `#CF222E`, `busy` `#6E7781`, `preview`
  `#1A7F37`, `error` `#D97706`, `disconnected` `#57606A`); it is borderless, non-activating,
  draggable, clamped to the screen work area and hidden/shown from the status-bar menu. Its size
  is read from `floatingMicSize` in the IME config and applied live.
- The menu-bar item carries the state tooltip and the common menu: 取消录音 / 确认上屏 /
  取消预览 when applicable, 打开设置…, 隐藏麦克风悬浮窗 / 显示麦克风悬浮窗, 打开配置目录 and 退出.
  Switching input sources does not stop the app; 退出 ends it.
- The settings page is the unified local Web settings center served by the helper: model
  preparation and preparation-lock management, the microphone picker, hotkey recording,
  HUD/floating-microphone appearance, position reset, a standalone permission/diagnostics card
  and the optional G9N9N remote. The IMK input-method menu opens it via
  `dsh-speech-ime-helper settings-web` (`打开语音输入设置…`), and the status-bar menu has
  `打开设置…`.
- The HUD paints the unified dark card from `ime/shared/ui-spec.json` (`#1C1C20` at 92%, 10 px
  rounded corners, a 1 px white border, accent-coloured title) and follows the focused caret
  through `AXUIElement`/`AXBoundsForRange`,
  enables Chromium/Electron accessibility when needed, falls back to the active
  IMK client (lazily queried only when Accessibility fails) via
  `attributesForCharacterIndex:0 lineHeightRectangle:` (current selection when
  there is no inline session), `selectedRange()` + `firstRectForCharacterRange`,
  or the focused element frame, and uses the pointer only when none is
  available. Every Accessibility query is bounded by `AXUIElementSetMessagingTimeout` and runs
  off the main thread, so a busy target app cannot stall the event tap.
  Zero-height/zero-origin/off-screen rectangles such as Chromium's
  contenteditable `AXBoundsForRange` result fall through to the next source
  instead of being clamped to the screen corner. The HUD's left edge aligns
  with the caret and its top edge sits on the line below (flips above when there
  is no room); the element-frame fallback uses the whole field frame (below or
  above the field). It shows the foreground application name, refreshes every
  300 ms, and hides on idle or helper disconnect.
- Without Input Monitoring the global `CGEventTap` is not installed and the
  active IMK controller owns the hotkey. InputMethodKit only delivers keyDown
  and mouse events, so the fallback polls the modifier flags while a modifier
  chord is held and sends `release` when they are let go; pressing the hotkey
  again while recording also stops it (and is the only release path for
  modifier-less chords). The helper queues a `release` that arrives while
  `startUtterance()` is still checking the engine/starting the recorder so a
  very short press cannot leave a recording stuck.
- The settings page's voice hotkey is recorded by clicking **录制快捷键** and
  pressing the chord (Esc cancels, modifier-only keys are ignored). The page
  shows the platform-friendly label (macOS `Control+Option+Space` while the
  config stores `Ctrl+Alt+Space`), warns when the chord matches an enabled
  macOS symbolic shortcut, and the helper validates saved chords with the shared
  chord parser before applying them live.
- No instance lock is created by the macOS frontend. The helper's control socket
  is bound first; an already-listening socket is reused, and only a socket that
  refuses a connection is treated as stale and removed. Linux/Windows branch
  behaviour is unchanged.

### Input-source registration

The bundle identifier must contain `.inputmethod.` as its third
dot-separated component (`a.b.inputmethod.c`); otherwise macOS does not offer
the bundle as an input source. This bundle uses
`io.github.inputmethod.dshspeechime.macos`, declares that identifier as
`TISInputSourceID`, names its one input mode after it, and gives the mode its
own `TISInputSourceID`, `TISIntendedLanguage`, icon keys and localized
`InfoPlist.strings` entries. The connection name follows the
`<bundle-id>_Connection` convention.

When a bundle is first introduced with a new identifier, macOS caches the input
source list for the login session. Replace any older copy in
`~/Library/Input Methods`, log out and back in, and then look under Chinese
(Simplified) / Other in System Settings → Keyboard → Input Sources → Edit.
Changing only files inside an already-registered bundle should not require
another login.

The input-source list and the menu-bar input-source icon use the same
`DSH.tiff`; the mode carries `tsInputModeMenuIconFileKey` (no alternate icon
key) and the top level carries `tsInputMethodIconFileKey`. The icon is a
22×16-point multi-page TIFF (22×16 @72 dpi and 44×32 @144 dpi, 8-bit RGBA,
LZW-compressed) with `TISIconIsTemplate=true`. Its alpha channel is the icon:
opaque “语音” glyphs on a transparent background (the RGB is black; macOS tints
the glyphs). It has no backing tile, and its 22×16-point canvas matches the
compact ABC/Pinyin rows.

macOS draws Apple's own input methods in the switch HUD with built-in
single-glyph assets. Third-party input methods have no such entry in
`KLInputSourceIconManager` (and `TISIconLabels` only feeds the separate
`InputSource.primaryIconLabel` / `floatingIndicatorIcon` API), so the HUD falls
back to the mode's `DSH.tiff`. Keeping that template as opaque “语音” glyphs on
a transparent background makes the HUD tint the two characters white inside its
accent-coloured capsule, with no backing tile; the same template is used by the
menu bar and input-source list.

The floating button renders each SF Symbol into a square template centred by its
actual ink bounds, so the microphone sits at the geometric centre of the
coloured circle.

## Remote control

The remote control is the optional G9N9N device managed by
`ime/remote/controller.ts`. On macOS the platform layer follows the current
`dsh-g9n9n-remote` identity/isolation rules:

- The settings file stores only the canonical Bluetooth address.
- Every voice/key open resolves the selected address to a CoreBluetooth UUID
  through the helper's `identity` mode (`DeviceAddress` ↔
  `PhysicalDeviceUniqueID` from the IOHID device). Missing, ambiguous or offline
  identities fail closed; no fallback to a name or to the only candidate.
- The voice helper binds that exact peripheral UUID and reports `bound`/`ready`
  and every frame with the address and peripheral; the host drops mismatches.
- Native HID reports are filtered by the sender's `DeviceAddress` and the
  peripheral UUID, and are checked again in the host. The Bluetooth-log recovery
  path filters dispatches by the selected peripheral UUID.
- A remembered address that is offline stays offline and is never replaced by
  another online remote. Switching addresses never lets the old connection's
  late frames or events enter the new session.
- Two same-model remotes can be assigned separately to the DSH remote plugin and
  this input method because each process binds only its selected UUID. If both
  select the same remote the duplicate delivery is the user's responsibility;
  the IME does not arbitrate or lock the device.
- The settings page can download the shipped
  `bluetooth-logging.mobileconfig` for firmware batches whose reports macOS drops.

## Permissions

| Permission | Used for | Where to grant |
|---|---|---|
| Microphone | Local dictation recording (`--record`) | System Settings → Privacy & Security → Microphone |
| Accessibility | Global hotkey tap, CGEvent text/shortcut/media injection, caret HUD | System Settings → Privacy & Security → Accessibility |
| Input Monitoring | Global hotkey tap (`CGEventTap`) and G9N9N remote key reports | System Settings → Privacy & Security → Input Monitoring |
| Bluetooth | Remote voice/key link (not needed for local dictation) | System Settings → Privacy & Security → Bluetooth |

Every launch checks the real grant state and asks for Microphone, Accessibility
and Input Monitoring when they are still missing (the old “prompted” flags are
no longer treated as grants). macOS only adds an app to a privacy list after it
makes the request, so these prompts are what make “DSH 语音输入法” appear under
System Settings → Privacy & Security → Microphone / Accessibility / Input
Monitoring. Accessibility and Input Monitoring are the two permissions the
global hotkey needs; once they are granted the watchdog installs the
`CGEventTap` without another launch. Microphone access is also requested by the
`--record` child when the first utterance starts. If a grant does not appear,
open **权限与授权…** from the menu-bar, floating-button or input-method menu,
which shows the live status and opens each pane. The Accessibility prompt is
sent only when `AXIsProcessTrusted()` is false and at most once per launch
(the menu's explicit **请求权限…** can ask again); with the stable signature a
granted app no longer prompts on restart.

macOS reserves system shortcuts before event taps see them. The default IME
chord `Control+Option+Space` is also the macOS **Select the next source in the
Input menu** shortcut, and `Control+Space` selects the previous source. The app
detects any enabled `com.apple.symbolichotkeys` entry matching the configured
chord, shows a warning in the status-bar menu, input-method menu and settings
page, and offers an **打开键盘快捷键设置…** action. Disable the matching shortcut
in System Settings → Keyboard → Keyboard Shortcuts → Input Sources to let the
IME hotkey work. The app never edits system shortcuts automatically.

Bluetooth is only used by the optional remote control, so it is requested from
the status-bar / floating-button menu **权限与授权… → 请求蓝牙权限…** (or when a
remote is actually opened); it is not part of the local-dictation path.
Depending on how macOS attributes TCC to helper processes, grant the permission
to `DSH 语音输入法` and, when it appears, `g9n9n-helper`. The same menu shows the
live permission status and opens each Privacy & Security pane. The settings page
shows each platform's reported access state; it never changes system privacy
settings itself.

## Known limitations / to verify on the Mac

- Installing into `~/Library/Input Methods`, registering the input source after
  login and granting the live TCC prompts are user steps. The staged app was
  verified with workspace paths (menu-bar item, floating button, HUD, hotkey
  tap, preview keys, settings reload, socket lifecycle and helper restart); see
  the verification section of `ime/README.md`.
- The first-run microphone / Accessibility / Input Monitoring prompts and the
  permission menu compile and are wired to the TCC APIs, but a real grant and
  live dictation with those grants remain a manual check on the target Mac.
- The default `Control+Option+Space` chord collides with the enabled macOS
  “Select the next source in the Input menu” symbolic shortcut; disable that
  shortcut manually as described above. The app detects the conflict, but
  cannot override macOS symbolic shortcuts.
- Global hotkey and Unicode fallback injection depend on Accessibility. Without
  it the hotkey/preview path falls back to the IMK controller only while the DSH
  input source is active, and text cannot be injected outside an IMK client.
  The IMK fallback sends `release` after the modifier chord is released or on a
  second press; modifier-less hold chords rely on the second press unless
  Input Monitoring enables the global event tap.
- Secure input fields and some terminals/apps may ignore synthetic Unicode
  keyboard events; the IMK `insertText` path remains the preferred path.
- The caret HUD tries Accessibility (enhanced app tree, selected range bounds),
  then the active IMK client's `attributesForCharacterIndex:0` line rectangle
  and selection-aware `firstRect`, then the focused element frame; Chromium
  contenteditable web fields return a zero `AXBoundsForRange` rectangle and rely
  on the IMK fallback. Applications that expose none of these and are not the
  active IMK client still fall back to the pointer position.
- The app is ad-hoc signed by default and is not notarized with a Developer ID;
  its default designated requirement is pinned to the bundle identifier so TCC
  grants survive rebuilds once the pre-0.1.6 cdhash-pinned entry is replaced.
  There is no login-item autostart and no DMG/PKG installer. TCC attribution
  between the app, the native helper and `g9n9n-helper` must be checked on the
  target Mac.
- Real remote microphone/key validation with a physical G9N9N and simultaneous
  use by the DSH remote plugin are hardware-dependent and remain a manual check.
- The remote's Bluetooth-log compatibility profile is offered as a download in
  the settings page; the current macOS version's real log output and the
  hardware batch still need live validation.
