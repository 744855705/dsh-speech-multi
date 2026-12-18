# Windows TSF text service

`tsf-service.cpp` is the COM in-proc text service (`dsh-speech-ime-tsf.dll`). It registers the
zh-CN keyboard profile “DSH 语音输入”, implements `ITfTextInputProcessor`,
`ITfThreadMgrEventSink`, `ITfCompositionSink`, and polls the shared Node IME helper's named pipe
from a hidden window timer on the TSF UI thread.

The service no longer captures a hotkey (the tray helper's low-level hook is the single hotkey
source). It mirrors helper state into an `ITfComposition` via `ITfContextComposition::
StartComposition`: recording/transcribing/preparing status text, then the preview text when
`autoCommit` is off. On commit it replaces the composition range with the final transcript,
collapses and ends the composition; Esc/idle cancels the composition. An
`ITfInsertAtSelection` text insert is the fallback when no composition is active.

When the thread has a focused document the service sends `{"type":"tsf-focus","focused":true}`
to the Node helper (and false on focus loss/deactivate). The helper then routes text-bearing
events to this connection with `tsfOwner:true`; all other sockets see `owner:"tsf"`. This is
how the tray avoids SendInput inserting the same transcript twice.

`tsf.def` exports DllGetClassObject, DllCanUnloadNow, DllRegisterServer and DllUnregisterServer.
`DllRegisterServer` writes the COM class, registers the profile through both
`ITfInputProcessorProfiles` and `ITfInputProcessorProfileMgr`, and adds the keyboard TIP
category; `DllUnregisterServer` reverses it. Registration needs a logoff/restart of the
target application (or Windows Explorer) for the TIP list to refresh.

The source is built by CMake with the Windows SDK and C++/WinRT headers (MSVC, /utf-8,
UNICODE). It has not been installed into a live Windows desktop in this task; TSF composition
in Notepad/Edge/VS Code/Windows Terminal remains the user's install test.
