# Windows IME (route C)

Route C has two layers: SendInput (first) and the TSF text service (second):

1. `dsh-speech-ime-windows.exe` is the tray helper. It registers the global hotkey with a
   low-level keyboard hook, starts the shared Node IME helper, and speaks the same JSON-line
   protocol as the Linux fcitx5 addon. Committed text is injected with `SendInput` Unicode.
2. `wasapi-recorder.exe` records the default capture endpoint to 16 kHz mono PCM16 WAV. The Node
   helper starts it and stops it by writing `stop\n` to stdin.
3. `ime/build-windows-package.mjs` (run on a Windows build machine) assembles the payload:
   `node.exe`, `wasapi-recorder.exe`, `dsh-speech-ime-windows.exe`, `dsh-speech-ime-tsf.dll`, the
   compiled `app/` tree, the remote helper (when produced) and the production `node_modules`
   closure. `installer.iss` is the Inno Setup recipe and registers the TSF DLL with `regsvr32`.
4. `ime/windows/tsf/tsf-service.cpp` is the TSF text service: a COM in-proc TIP with trigger key
   forwarding and commit via `ITfInsertAtSelection`. Preview composition is still missing; see
   `ime/windows/tsf/README.md`.
5. The tray menu's `设置...` launches `app/settings.ps1`, a PowerShell WinForms dialog for the
   provider/language/hotkey/mode/auto-commit/hotwords/VAD fields. It writes only
   `%APPDATA%\dsh-speech-ime\config.json`. Its **遥控器设置…** button opens the local web settings
   page served by the Node helper (or a standalone settings server) for the optional G9N9N remote.
   Remote settings live separately in `%APPDATA%\dsh-speech-ime\remote.json`.
6. `dsh-speech-ime-remote-helper.exe` is the first version of the Windows remote backend. It uses
   C++/WinRT for Bluetooth LE GATT (ATVV voice) and raw HID keys, and Win32 `SendInput` for mapped
   shortcut/media actions. It lives at `app/native/dsh-speech-ime-remote-helper.exe`. The tray
   helper's Node helper starts it; it is not required for local system-microphone dictation.

No Windows machine was available during this rework. These native sources are written and
reviewed against the Win32/WASAPI APIs. On the Linux dev host `ime/windows/compile-check.sh`
compiles and links the original helper/TSF sources with `wineg++` against Wine's Win32 headers;
that is a compile check, not a Windows PE build, and nothing was run on Windows. The new remote
helper needs the Windows SDK/C++/WinRT headers and is **not** covered by that Wine compile check;
it must be built with the CMake target `dsh-speech-ime-remote-helper` in a Windows environment and
tested there. Both the SendInput tray helper and the TSF service use the same Node helper protocol,
so the engine and provider selection do not change. Elevated applications and some raw-input
applications remain outside SendInput's reach until the TSF DLL is validated and installed on
Windows.

Settings stay in `%APPDATA%\dsh-speech-ime\config.json`; the shared machine settings remain
`<dataRoot>\config.json` written by the plugin.
